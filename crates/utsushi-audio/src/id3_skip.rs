//! Saut sans lecture en memoire des balises ID3v2 en tete de fichier (ex. grandes pochettes).
//!
//! Utilise par la sonde de lecture (`playback_probe`, sans lecteurs de metadonnees) et le repli de mesure,
//! afin d'ouvrir un MP3 a pochette de plusieurs dizaines de Mio sous le plafond de 32 Mio sans jamais charger
//! la pochette ni augmenter `max_probe_depth`.
#![forbid(unsafe_code)]

use std::io::{self, Read, Seek, SeekFrom};

use symphonia::core::io::MediaSource;

/// Nombre maximal de balises ID3v2 consecutives sautees en tete de fichier (borne anti-boucle).
pub(crate) const MAX_CONSECUTIVE_ID3V2_TAGS: usize = 8;

/// Drapeau ID3v2.4 indiquant la presence d'un pied de balise (footer) de 10 octets apres le corps.
const ID3V2_FLAG_FOOTER: u8 = 0x10;

/// Calcule la taille totale (en-tete 10 octets + corps + pied eventuel de 10 octets) d'une balise ID3v2
/// valide a partir de ses 10 octets d'en-tete.
///
/// Retourne `None` si la signature n'est pas `ID3`, si la version est interdite (`0xFF`), si la taille
/// n'est pas synchsafe, si la taille est nulle ou en cas de debordement.
pub(crate) fn parse_id3v2_tag_len(header: &[u8; 10]) -> Option<u64> {
    if &header[0..3] != b"ID3" {
        return None;
    }
    if header[3] == 0xFF || header[4] == 0xFF {
        return None;
    }
    let (s0, s1, s2, s3) = (header[6], header[7], header[8], header[9]);
    if (s0 | s1 | s2 | s3) & 0x80 != 0 {
        return None;
    }
    let body_size = (u64::from(s0) << 21) | (u64::from(s1) << 14) | (u64::from(s2) << 7) | u64::from(s3);
    if body_size == 0 {
        return None;
    }
    let footer = if header[3] == 4 && (header[5] & ID3V2_FLAG_FOOTER) != 0 { 10u64 } else { 0 };
    10u64.checked_add(body_size)?.checked_add(footer)
}

/// Verifie que `head` forme un en-tete de trame MPEG audio valide :
/// synchro 11 bits, version (!= 0b01), couche (!= 0b00), debit (!= 0xF) et frequence (!= 0b11) non reserves.
pub(crate) fn is_mpeg_frame_header(head: [u8; 4]) -> bool {
    head[0] == 0xFF
        && (head[1] & 0xE0) == 0xE0
        && ((head[1] >> 3) & 0x03) != 0x01
        && ((head[1] >> 1) & 0x03) != 0x00
        && (head[2] >> 4) != 0x0F
        && ((head[2] >> 2) & 0x03) != 0x03
}

/// Si `source` est repositionnable, connait sa taille et commence par une ou plusieurs balises ID3v2 valides
/// suivies d'un en-tete de trame MPEG valide, renvoie une vue decalee commencant juste apres ces balises
/// (au plus [`MAX_CONSECUTIVE_ID3V2_TAGS`]), sans lire le contenu des balises. Sinon renvoie `source` intacte
/// repositionnee a 0.
pub(crate) fn skip_leading_id3v2(mut source: Box<dyn MediaSource>) -> io::Result<Box<dyn MediaSource>> {
    if !source.is_seekable() {
        return Ok(source);
    }
    let Some(total_len) = source.byte_len() else {
        return Ok(source);
    };

    let mut offset = 0u64;
    for _ in 0..MAX_CONSECUTIVE_ID3V2_TAGS {
        if total_len.saturating_sub(offset) < 10 {
            break;
        }
        let mut header = [0u8; 10];
        match source.read_exact(&mut header) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(err) => return Err(err),
        }
        let Some(tag_len) = parse_id3v2_tag_len(&header) else {
            break;
        };
        let Some(next) = offset.checked_add(tag_len) else {
            break;
        };
        // Une balise qui depasse ou atteint la fin du fichier ne laisse aucun octet audio : ne pas sauter.
        if next >= total_len {
            break;
        }
        offset = next;
        source.seek(SeekFrom::Start(offset))?;
    }

    if offset == 0 {
        source.seek(SeekFrom::Start(0))?;
        return Ok(source);
    }

    // Ne sauter que si les 4 octets apres la derniere balise forment un en-tete de trame MPEG valide ;
    // sinon, revenir a 0 pour conserver exactement le comportement de `main` sur les balises a taille fausse.
    source.seek(SeekFrom::Start(offset))?;
    let mut frame_head = [0u8; 4];
    let has_mpeg_frame = match source.read_exact(&mut frame_head) {
        Ok(()) => is_mpeg_frame_header(frame_head),
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => false,
        Err(err) => return Err(err),
    };
    if !has_mpeg_frame {
        source.seek(SeekFrom::Start(0))?;
        return Ok(source);
    }

    source.seek(SeekFrom::Start(offset))?;
    Ok(Box::new(OffsetMediaSource::new(source, offset, total_len)))
}

/// Vue en lecture/saut d'une [`MediaSource`] decalee de `offset` octets depuis le debut du fichier.
pub(crate) struct OffsetMediaSource {
    inner: Box<dyn MediaSource>,
    offset: u64,
    len: u64,
    pos: u64,
}

impl OffsetMediaSource {
    /// `inner` doit etre positionne a `offset`, avec `offset <= total_len`.
    fn new(inner: Box<dyn MediaSource>, offset: u64, total_len: u64) -> Self {
        Self { inner, offset, len: total_len.saturating_sub(offset), pos: 0 }
    }
}

impl Read for OffsetMediaSource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.pos = self.pos.saturating_add(n as u64);
        Ok(n)
    }
}

impl Seek for OffsetMediaSource {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let target_rel = match to {
            SeekFrom::Start(rel) => rel,
            SeekFrom::Current(delta) => self
                .pos
                .checked_add_signed(delta)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek before offset"))?,
            SeekFrom::End(delta) => self
                .len
                .checked_add_signed(delta)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek before offset"))?,
        };
        let abs = self
            .offset
            .checked_add(target_rel)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek overflow"))?;
        let actual = self.inner.seek(SeekFrom::Start(abs))?;
        self.pos = actual.saturating_sub(self.offset);
        Ok(self.pos)
    }
}

impl MediaSource for OffsetMediaSource {
    fn is_seekable(&self) -> bool {
        self.inner.is_seekable()
    }

    fn byte_len(&self) -> Option<u64> {
        Some(self.len)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn parse_id3v2_valide_avec_et_sans_footer() {
        assert_eq!(parse_id3v2_tag_len(b"ID3\x03\x00\x00\x00\x00\x01\x00"), Some(10 + 128));
        assert_eq!(parse_id3v2_tag_len(b"ID3\x04\x00\x10\x00\x00\x01\x00"), Some(10 + 128 + 10));
        // Le pied de balise (drapeau 0x10) n'existe qu'en ID3v2.4 : pas de +10 en v2.3.
        assert_eq!(parse_id3v2_tag_len(b"ID3\x03\x00\x10\x00\x00\x01\x00"), Some(10 + 128));
    }

    #[test]
    fn parse_id3v2_refuse_invalides_nulle_et_non_synchsafe() {
        assert_eq!(parse_id3v2_tag_len(b"fLaC\x00\x00\x00\x00\x00\x10"), None);
        assert_eq!(parse_id3v2_tag_len(b"ID3\xFF\x00\x00\x00\x00\x00\x10"), None);
        assert_eq!(parse_id3v2_tag_len(b"ID3\x03\xFF\x00\x00\x00\x00\x10"), None);
        assert_eq!(parse_id3v2_tag_len(b"ID3\x03\x00\x00\x00\x00\x00\x00"), None);
        assert_eq!(parse_id3v2_tag_len(b"ID3\x03\x00\x00\x80\x00\x00\x10"), None);
        assert_eq!(parse_id3v2_tag_len(b"ID3\x03\x00\x00\x00\x80\x00\x10"), None);
    }

    #[test]
    fn offset_source_borne_seek_et_taille() {
        let mut data = vec![0xAAu8; 20];
        data.extend_from_slice(b"0123456789");
        let mut cur = Cursor::new(data);
        cur.seek(SeekFrom::Start(20)).expect("seek 20");
        let mut src = OffsetMediaSource::new(Box::new(cur), 20, 30);

        assert_eq!(src.byte_len(), Some(10));
        let mut buf = [0u8; 4];
        src.read_exact(&mut buf).expect("read");
        assert_eq!(&buf, b"0123");

        assert_eq!(src.seek(SeekFrom::Current(-2)).expect("cur -2"), 2);
        src.read_exact(&mut buf).expect("read 2");
        assert_eq!(&buf, b"2345");

        assert_eq!(src.seek(SeekFrom::End(-3)).expect("end -3"), 7);
        let mut tail = [0u8; 3];
        src.read_exact(&mut tail).expect("read tail");
        assert_eq!(&tail, b"789");

        // Ne peut jamais revenir avant `offset`.
        assert!(src.seek(SeekFrom::Current(-100)).is_err());
        assert!(src.seek(SeekFrom::End(-11)).is_err());
        assert!(src.seek(SeekFrom::Start(u64::MAX)).is_err());
    }

    #[test]
    fn mpeg_frame_header_valide_et_champs_reserves_refuses() {
        assert!(is_mpeg_frame_header([0xFF, 0xFB, 0x90, 0x00])); // MPEG-1 Layer III 128k 44.1k
        assert!(is_mpeg_frame_header([0xFF, 0xE3, 0x14, 0x44])); // MPEG-2.5 Layer III
        assert!(!is_mpeg_frame_header([0xFE, 0xFB, 0x90, 0x00])); // mauvaise synchro
        assert!(!is_mpeg_frame_header([0xFF, 0xDF, 0x90, 0x00])); // synchro 10 bits seulement
        assert!(!is_mpeg_frame_header([0xFF, 0xEB, 0x90, 0x00])); // version reservee (01)
        assert!(!is_mpeg_frame_header([0xFF, 0xF9, 0x90, 0x00])); // couche reservee (00)
        assert!(!is_mpeg_frame_header([0xFF, 0xFB, 0xF0, 0x00])); // debit reserve (1111)
        assert!(!is_mpeg_frame_header([0xFF, 0xFB, 0x9C, 0x00])); // frequence reservee (11)
    }
}
