//! MP4/MOV/M4A : `symphonia-format-isomp4` 0.6.1 déplace toutes les pistes avant celle demandée et abandonne le saut
//! si l'une d'elles finit avant la cible. Quand cela arrive, le démultiplexeur est rouvert sur une vue du fichier où
//! les `trak` (et `trex`) des autres pistes sont lus comme `free`. Le fichier n'est jamais modifié.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use symphonia::core::io::MediaSource;

/// En-têtes de boîtes lus au plus : borne le parcours et la mémoire sur un fichier hostile.
const MAX_BOXES: usize = 4096;

/// Positions des 4 octets de type à lire comme `free` pour ne garder que la piste `keep`. `None` si la structure
/// n'est pas celle attendue ou s'il n'y a rien à masquer : le fichier reste alors lu tel quel.
pub(crate) fn other_tracks(file: &mut File, keep: u32) -> Option<Vec<u64>> {
    let len = file.seek(SeekFrom::End(0)).ok()?;
    let mut budget = MAX_BOXES;
    let top = children(file, 0, len, &mut budget, Some(b"moov"))?;
    let moov = top.last().filter(|b| &b.kind == b"moov")?;
    let mut masked = Vec::new();
    let mut kept = false;
    for child in children(file, moov.body, moov.end, &mut budget, None)? {
        if &child.kind == b"trak" {
            let inner = children(file, child.body, child.end, &mut budget, Some(b"tkhd"))?;
            let tkhd = inner.last().filter(|b| &b.kind == b"tkhd")?;
            // Identifiant après version, drapeaux et les deux dates (32 ou 64 bits).
            let version: [u8; 1] = bytes_at(file, tkhd.body, tkhd.end)?;
            let id_at = tkhd.body.checked_add(if version[0] == 1 { 20 } else { 12 })?;
            if u32::from_be_bytes(bytes_at(file, id_at, tkhd.end)?) == keep {
                kept = true;
            } else {
                masked.push(child.kind_at);
            }
        } else if &child.kind == b"mvex" {
            for trex in children(file, child.body, child.end, &mut budget, None)? {
                if &trex.kind == b"trex" && u32::from_be_bytes(bytes_at(file, trex.body + 4, trex.end)?) != keep {
                    masked.push(trex.kind_at);
                }
            }
        }
    }
    (kept && !masked.is_empty()).then_some(masked)
}

struct Atom {
    kind: [u8; 4],
    kind_at: u64,
    body: u64,
    end: u64,
}

fn bytes_at<const N: usize>(file: &mut File, at: u64, end: u64) -> Option<[u8; N]> {
    if at.checked_add(N as u64)? > end {
        return None;
    }
    let mut out = [0u8; N];
    file.seek(SeekFrom::Start(at)).ok()?;
    file.read_exact(&mut out).ok()?;
    Some(out)
}

/// Boîtes de `start..end`, jusqu'à la première de type `until` comprise. Toute taille incohérente abandonne.
fn children(file: &mut File, start: u64, end: u64, budget: &mut usize, until: Option<&[u8; 4]>) -> Option<Vec<Atom>> {
    let mut out = Vec::new();
    let mut at = start;
    while end.saturating_sub(at) >= 8 {
        *budget = budget.checked_sub(1)?;
        let head: [u8; 8] = bytes_at(file, at, end)?;
        let kind = [head[4], head[5], head[6], head[7]];
        let (size, header) = match u32::from_be_bytes([head[0], head[1], head[2], head[3]]) {
            0 => (end - at, 8),
            1 => (u64::from_be_bytes(bytes_at(file, at + 8, end)?), 16),
            n => (u64::from(n), 8),
        };
        if size < header || size > end - at {
            return None;
        }
        out.push(Atom { kind, kind_at: at + 4, body: at + header, end: at + size });
        if until == Some(&kind) {
            break;
        }
        at += size;
    }
    Some(out)
}

/// Vue du fichier où les types aux positions `masked` (croissantes) sont lus comme `free`.
pub(crate) struct MaskedFile {
    file: File,
    at: u64,
    masked: Vec<u64>,
}

impl MaskedFile {
    /// `file` doit être au début.
    pub(crate) fn new(file: File, masked: Vec<u64>) -> Self {
        Self { file, at: 0, masked }
    }
}

impl Read for MaskedFile {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.file.read(buf)?;
        let start = self.at;
        self.at = start.saturating_add(n as u64);
        let first = self.masked.partition_point(|&p| p.saturating_add(4) <= start);
        for &p in self.masked[first..].iter().take_while(|&&p| p < self.at) {
            for (offset, &byte) in (p..).zip(b"free") {
                if offset >= start && offset < self.at {
                    buf[(offset - start) as usize] = byte;
                }
            }
        }
        Ok(n)
    }
}

impl Seek for MaskedFile {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        self.at = self.file.seek(to)?;
        Ok(self.at)
    }
}

impl MediaSource for MaskedFile {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        self.file.metadata().ok().map(|m| m.len())
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn boite(kind: &[u8; 4], corps: &[u8]) -> Vec<u8> {
        brute(u32::try_from(corps.len() + 8).unwrap(), kind, corps)
    }

    fn brute(taille: u32, kind: &[u8; 4], corps: &[u8]) -> Vec<u8> {
        [&taille.to_be_bytes()[..], kind, corps].concat()
    }

    fn longue(taille: u64, kind: &[u8; 4], corps: &[u8]) -> Vec<u8> {
        [&1u32.to_be_bytes()[..], kind, &taille.to_be_bytes(), corps].concat()
    }

    fn tkhd(version: u8, id: u32) -> Vec<u8> {
        let mut corps = vec![0; if version == 1 { 20 } else { 12 }];
        corps[0] = version;
        corps.extend_from_slice(&id.to_be_bytes());
        boite(b"tkhd", &corps)
    }

    fn trak(id: u32) -> Vec<u8> {
        boite(b"trak", &tkhd(0, id))
    }

    fn trex(id: u32) -> Vec<u8> {
        boite(b"trex", &[&[0; 4][..], &id.to_be_bytes()].concat())
    }

    struct Fichier(std::path::PathBuf);

    impl Fichier {
        fn new(nom: &str, octets: &[u8]) -> Self {
            let chemin = std::env::temp_dir().join(format!("ZZ-TEST-masque-{}-{nom}", std::process::id()));
            File::create(&chemin).unwrap().write_all(octets).unwrap();
            Self(chemin)
        }

        fn ouvrir(&self) -> File {
            File::open(&self.0).unwrap()
        }
    }

    impl Drop for Fichier {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn masque(nom: &str, octets: &[u8], keep: u32) -> Option<Vec<u64>> {
        other_tracks(&mut Fichier::new(nom, octets).ouvrir(), keep)
    }

    fn types_a(octets: &[u8], positions: &[u64]) -> Vec<String> {
        positions.iter().map(|&p| String::from_utf8_lossy(&octets[p as usize..p as usize + 4]).into_owned()).collect()
    }

    #[test]
    fn given_moov_after_the_data_then_only_the_other_tracks_are_masked() {
        let moov = boite(b"moov", &[trak(1), trak(2), boite(b"mvex", &[trex(1), trex(2)].concat())].concat());
        let octets = [boite(b"ftyp", b"isom"), boite(b"mdat", &[0; 64]), moov].concat();
        let positions = masque("fin", &octets, 2).unwrap();
        assert_eq!(types_a(&octets, &positions), ["trak", "trex"]);
        assert!(positions.is_sorted());
    }

    #[test]
    fn given_accepted_size_forms_then_the_walk_succeeds() {
        let contenu = [trak(1), trak(2)].concat();
        let large = longue(contenu.len() as u64 + 16, b"moov", &contenu);
        assert_eq!(masque("64", &large, 1).map(|p| p.len()), Some(1));
        let ouverte = brute(0, b"moov", &contenu);
        assert_eq!(masque("zero", &ouverte, 1).map(|p| p.len()), Some(1));
        let v1 = boite(b"moov", &[boite(b"trak", &tkhd(1, 7)), trak(2)].concat());
        assert_eq!(masque("v1", &v1, 7).map(|p| p.len()), Some(1));
    }

    #[test]
    fn given_wrong_sizes_or_missing_headers_then_nothing_is_masked() {
        let deux = [trak(1), trak(2)].concat();
        let tronque = boite(b"trak", &boite(b"tkhd", &[0; 10]));
        let cas: Vec<(&str, Vec<u8>)> = vec![
            ("petite", brute(7, b"moov", &deux)),
            ("au-dela", brute(1_000_000, b"moov", &deux)),
            ("enorme64", longue(u64::MAX, b"moov", &deux)),
            ("petite64", longue(15, b"moov", &deux)),
            ("sans-taille64", brute(1, b"moov", &[0; 3])),
            ("enfant-au-dela", boite(b"moov", &[trak(1), brute(500, b"trak", &[])].concat())),
            ("sans-tkhd", boite(b"moov", &[trak(1), boite(b"trak", &boite(b"mdia", &[]))].concat())),
            ("tkhd-vide", boite(b"moov", &[trak(1), boite(b"trak", &boite(b"tkhd", &[]))].concat())),
            ("tkhd-tronque", boite(b"moov", &[trak(1), tronque].concat())),
            ("trex-tronque", boite(b"moov", &[deux.clone(), boite(b"mvex", &boite(b"trex", &[0; 5]))].concat())),
            ("sans-moov", boite(b"mdat", &deux)),
            ("piste-absente", boite(b"moov", &[trak(2), trak(3)].concat())),
            ("seule-piste", boite(b"moov", &trak(1))),
            ("vide", Vec::new()),
        ];
        for (nom, octets) in cas {
            assert_eq!(masque(nom, &octets, 1), None, "{nom}");
        }
    }

    /// Chaque borne seule : sans elle, la boîte ou les octets seraient rendus.
    #[test]
    fn given_a_box_or_bytes_out_of_bounds_then_they_are_refused() {
        for (nom, octets) in [
            ("sous-entete", brute(7, b"moov", &[0; 8])),
            ("sous-entete64", longue(15, b"moov", &[0; 8])),
            ("hors-parent", brute(17, b"moov", &[0; 8])),
        ] {
            let fichier = Fichier::new(nom, &octets);
            let lu = children(&mut fichier.ouvrir(), 0, octets.len() as u64, &mut 8, Some(b"moov"));
            assert!(lu.is_none(), "{nom}");
        }
        let fichier = Fichier::new("bornes", &[0; 16]);
        assert_eq!(bytes_at::<4>(&mut fichier.ouvrir(), 6, 8), None, "au-delà de la boîte, mais dans le fichier");
    }

    #[test]
    fn given_too_many_boxes_then_the_walk_gives_up() {
        let libres = boite(b"free", &[]).repeat(MAX_BOXES);
        let octets = boite(b"moov", &[libres, trak(1), trak(2)].concat());
        assert_eq!(masque("boites", &octets, 1), None);
    }

    #[test]
    fn given_hundreds_of_tracks_or_a_duplicated_id_then_every_other_track_is_masked() {
        let centaines: Vec<u8> = (1..=500).flat_map(trak).collect();
        assert_eq!(masque("centaines", &boite(b"moov", &centaines), 250).map(|p| p.len()), Some(499));
        let doubles = boite(b"moov", &[trak(1), trak(2), trak(1), trak(2)].concat());
        assert_eq!(masque("doubles", &doubles, 1).map(|p| p.len()), Some(2));
    }

    #[test]
    fn given_reads_that_split_a_type_then_it_still_reads_as_free() {
        let octets: Vec<u8> = (0..32).collect();
        let mut attendu = octets.clone();
        attendu[5..9].copy_from_slice(b"free");
        attendu[20..24].copy_from_slice(b"free");
        let fichier = Fichier::new("lectures", &octets);
        for pas in [1, 3, 7, 32] {
            let mut vue = MaskedFile::new(fichier.ouvrir(), vec![5, 20]);
            let (mut lu, mut tampon) = (Vec::new(), vec![0; pas]);
            while let n @ 1.. = vue.read(&mut tampon).unwrap() {
                lu.extend_from_slice(&tampon[..n]);
            }
            assert_eq!(lu, attendu, "pas de {pas}");
        }
        let mut vue = MaskedFile::new(fichier.ouvrir(), vec![5, 20]);
        for depart in [22, 6, 0, 8, 31, 4] {
            vue.seek(SeekFrom::Start(depart)).unwrap();
            let mut octet = [0];
            vue.read_exact(&mut octet).unwrap();
            assert_eq!(octet[0], attendu[depart as usize], "après un saut à {depart}");
        }
        assert_eq!(std::fs::read(&fichier.0).unwrap(), octets, "le fichier n'est pas modifié");
    }
}
