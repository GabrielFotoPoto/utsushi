//! Protocole du spike et revalidation, par le principal, de chaque IOSurface recue (CM13). Le principal ne croit
//! jamais l'annonce du fils : il compare l'annonce a la surface reelle, puis la surface a ses propres bornes.

pub const HELLO: i32 = 1;
pub const WELCOME: i32 = 2;
pub const ANNOUNCE: i32 = 3;
pub const RELEASE: i32 = 4;
pub const END: i32 = 5;

/// NV12 plage video, seul format du contrat.
pub const NV12_VIDEO: u32 = u32::from_be_bytes(*b"420v");

/// Ce que le fils annonce d'une image.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Announce {
    pub seq: u32,
    pub number: u32,
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub planes: u32,
    pub bytes_per_row: [u32; 2],
    pub alloc_size: u32,
    /// Nombre de liberations recues par le fils au moment de l'annonce (sert a ordonner les essais de pause ;
    /// declaratif, jamais une garantie de securite).
    pub releases_seen: u32,
}

impl Announce {
    pub fn to_words(self) -> [u32; 10] {
        [
            self.seq,
            self.number,
            self.width,
            self.height,
            self.format,
            self.planes,
            self.bytes_per_row[0],
            self.bytes_per_row[1],
            self.alloc_size,
            self.releases_seen,
        ]
    }

    pub fn from_words(w: &[u32]) -> Announce {
        Announce {
            seq: w[0],
            number: w[1],
            width: w[2],
            height: w[3],
            format: w[4],
            planes: w[5],
            bytes_per_row: [w[6], w[7]],
            alloc_size: w[8],
            releases_seen: w[9],
        }
    }
}

/// Un plan tel que la surface le decrit (valeurs natives, sans reduction).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Plane {
    pub width: usize,
    pub height: usize,
    pub bytes_per_element: usize,
    pub bytes_per_row: usize,
    /// Decalage du plan depuis le debut de la surface (lu sous verrou en lecture seule).
    pub offset: usize,
}

/// Description reelle d'une IOSurface, lue par le principal sur l'objet noyau (jamais sur l'annonce).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Observed {
    pub id: u32,
    pub width: usize,
    pub height: usize,
    pub format: u32,
    pub planes: usize,
    /// Deux premiers plans (les suivants n'existent pas dans le contrat et font refuser la surface).
    pub plane: [Plane; 2],
    pub alloc_size: usize,
}

/// Bornes fixees par le principal (en production, issues de l'analyse, jamais du fils).
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub width: usize,
    pub height: usize,
    /// Marge de pas de ligne accordee au decodeur (alignement materiel).
    pub row_slack: usize,
    /// Marge d'allocation au-dela des deux plans.
    pub alloc_slack: usize,
    pub in_flight: usize,
}

impl Limits {
    pub fn for_stream(width: u32, height: u32, in_flight: usize) -> Limits {
        Limits { width: width as usize, height: height as usize, row_slack: 512, alloc_slack: 1 << 20, in_flight }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Rejection {
    /// La surface ne correspond pas a l'annonce, au contrat ou aux bornes.
    TextureMismatch(&'static str),
    /// Le message, le port ou la surface ne sont pas recevables (hors protocole, pas une IOSurface, deja en vol,
    /// trop de surfaces, sequence hors ordre).
    HandleRejected(&'static str),
}

/// Etendue [debut, fin) d'un plan, en arithmetique controlee.
fn extent(p: &Plane) -> Option<(usize, usize)> {
    let len = p.bytes_per_row.checked_mul(p.height)?;
    Some((p.offset, p.offset.checked_add(len)?))
}

/// Premier temps, sans toucher aux pixels : annonce contre surface reelle, puis contrat et bornes du principal
/// (format, plans, dimensions, pas de ligne, taille allouee). Les decalages ne sont pas encore lus.
pub fn validate(announce: &Announce, seen: &Observed, limits: &Limits) -> Result<(), Rejection> {
    use Rejection::TextureMismatch as M;
    let same = |a: u32, b: usize| a as usize == b;
    if !same(announce.width, seen.width)
        || !same(announce.height, seen.height)
        || announce.format != seen.format
        || !same(announce.planes, seen.planes)
        || !same(announce.bytes_per_row[0], seen.plane[0].bytes_per_row)
        || !same(announce.bytes_per_row[1], seen.plane[1].bytes_per_row)
        || !same(announce.alloc_size, seen.alloc_size)
    {
        return Err(M("surface differente de l'annonce"));
    }
    if seen.format != NV12_VIDEO {
        return Err(M("format hors contrat (NV12 420v seulement)"));
    }
    if seen.planes != 2 {
        return Err(M("nombre de plans hors contrat"));
    }
    if seen.width != limits.width || seen.height != limits.height {
        return Err(M("dimensions differentes de celles de l'analyse"));
    }
    let (w, h) = (seen.width, seen.height);
    let [luma, chroma] = seen.plane;
    if (luma.width, luma.height, luma.bytes_per_element) != (w, h, 1) {
        return Err(M("plan de luminance hors contrat"));
    }
    if (chroma.width, chroma.height, chroma.bytes_per_element) != (w / 2, h / 2, 2) {
        return Err(M("plan de chrominance hors contrat"));
    }
    for row in [luma.bytes_per_row, chroma.bytes_per_row] {
        if row < w || row > w + limits.row_slack {
            return Err(M("pas de ligne hors bornes"));
        }
    }
    let planes_size = luma
        .bytes_per_row
        .checked_mul(luma.height)
        .zip(chroma.bytes_per_row.checked_mul(chroma.height))
        .and_then(|(l, c)| l.checked_add(c))
        .ok_or(M("etendue de plan hors bornes"))?;
    if seen.alloc_size < planes_size || seen.alloc_size > planes_size.saturating_add(limits.alloc_slack) {
        return Err(M("taille allouee hors bornes"));
    }
    Ok(())
}

/// Second temps, sur une surface deja conforme a `validate` : decalages des plans (lus sous verrou) dans
/// l'allocation et sans chevauchement.
pub fn validate_extents(seen: &Observed) -> Result<(), Rejection> {
    use Rejection::TextureMismatch as M;
    let [luma, chroma] = seen.plane;
    let (Some(l), Some(c)) = (extent(&luma), extent(&chroma)) else {
        return Err(M("etendue de plan hors bornes"));
    };
    if l.1 > seen.alloc_size || c.1 > seen.alloc_size {
        return Err(M("plan hors de l'allocation"));
    }
    if l.0 < c.1 && c.0 < l.1 {
        return Err(M("plans qui se chevauchent"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plane(width: usize, height: usize, bytes_per_element: usize, bytes_per_row: usize, offset: usize) -> Plane {
        Plane { width, height, bytes_per_element, bytes_per_row, offset }
    }

    fn check(a: &Announce, o: &Observed, l: &Limits) -> Result<(), Rejection> {
        validate(a, o, l).and_then(|()| validate_extents(o))
    }

    fn good() -> (Announce, Observed, Limits) {
        let (w, h) = (1280usize, 720usize);
        let observed = Observed {
            id: 7,
            width: w,
            height: h,
            format: NV12_VIDEO,
            planes: 2,
            plane: [plane(w, h, 1, 1280, 0), plane(w / 2, h / 2, 2, 1280, 1280 * 720)],
            alloc_size: 1280 * 720 + 1280 * 360 + 4096,
        };
        let announce = Announce {
            seq: 1,
            number: 0,
            width: w as u32,
            height: h as u32,
            format: NV12_VIDEO,
            planes: 2,
            bytes_per_row: [1280, 1280],
            alloc_size: observed.alloc_size as u32,
            releases_seen: 0,
        };
        (announce, observed, Limits::for_stream(w as u32, h as u32, 5))
    }

    #[test]
    fn given_a_conforming_surface_then_it_is_accepted() {
        let (a, o, l) = good();
        assert_eq!(check(&a, &o, &l), Ok(()));
    }

    #[test]
    fn given_an_announce_that_lies_about_the_surface_then_texture_mismatch() {
        let (a, o, l) = good();
        for lie in [
            Announce { width: 1296, ..a },
            Announce { height: 736, ..a },
            Announce { planes: 3, ..a },
            Announce { format: u32::from_be_bytes(*b"BGRA"), ..a },
            Announce { bytes_per_row: [1536, 1280], ..a },
            Announce { alloc_size: a.alloc_size + 1, ..a },
        ] {
            assert!(matches!(check(&lie, &o, &l), Err(Rejection::TextureMismatch(_))), "{lie:?}");
        }
    }

    #[test]
    fn given_a_consistent_but_out_of_contract_surface_then_texture_mismatch() {
        let (a, o, l) = good();
        let bgra = u32::from_be_bytes(*b"BGRA");
        let full = u32::from_be_bytes(*b"420f");
        let luma = o.plane[0];
        let chroma = o.plane[1];
        let cases = [
            (Announce { format: bgra, ..a }, Observed { format: bgra, ..o }),
            (Announce { format: full, ..a }, Observed { format: full, ..o }),
            (Announce { planes: 1, ..a }, Observed { planes: 1, ..o }),
            (Announce { planes: 3, ..a }, Observed { planes: 3, ..o }),
            (Announce { width: 7680, height: 4320, ..a }, Observed { width: 7680, height: 4320, ..o }),
            (
                Announce { bytes_per_row: [5120, 1280], ..a },
                Observed { plane: [Plane { bytes_per_row: 5120, ..luma }, chroma], ..o },
            ),
            (Announce { alloc_size: 64 << 20, ..a }, Observed { alloc_size: 64 << 20, ..o }),
            (Announce { alloc_size: 1000, ..a }, Observed { alloc_size: 1000, ..o }),
            (a, Observed { plane: [luma, Plane { bytes_per_element: 1, ..chroma }], ..o }),
            // Plans qui se chevauchent, plan qui deborde de l'allocation, decalage qui deborde l'arithmetique.
            (a, Observed { plane: [luma, Plane { offset: 640, ..chroma }], ..o }),
            (a, Observed { plane: [luma, Plane { offset: o.alloc_size - 100, ..chroma }], ..o }),
            (a, Observed { plane: [luma, Plane { offset: usize::MAX - 10, ..chroma }], ..o }),
        ];
        for (announce, observed) in cases {
            assert!(
                matches!(check(&announce, &observed, &l), Err(Rejection::TextureMismatch(_))),
                "{announce:?} {observed:?}"
            );
        }
    }
}
