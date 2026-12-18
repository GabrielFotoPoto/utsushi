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
}

impl Announce {
    pub fn to_words(self) -> [u32; 9] {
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
        }
    }
}

/// Description reelle d'une IOSurface, lue par le principal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Observed {
    pub id: u32,
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub planes: u32,
    /// (largeur, hauteur, octets par element, octets par ligne) de chaque plan (deux au plus releves).
    pub plane: [(u32, u32, u32, u32); 2],
    pub alloc_size: u64,
}

/// Bornes fixees par le principal (en production, issues de l'analyse, jamais du fils).
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub width: u32,
    pub height: u32,
    /// Marge de pas de ligne accordee au decodeur (alignement materiel).
    pub row_slack: u32,
    /// Marge d'allocation au-dela des deux plans.
    pub alloc_slack: u64,
    pub in_flight: usize,
}

impl Limits {
    pub fn for_stream(width: u32, height: u32, in_flight: usize) -> Limits {
        Limits { width, height, row_slack: 512, alloc_slack: 1 << 20, in_flight }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Rejection {
    /// La surface ne correspond pas a l'annonce, au contrat ou aux bornes.
    TextureMismatch(&'static str),
    /// Le port ou la surface ne sont pas recevables (pas une IOSurface, deja en vol, trop de surfaces).
    HandleRejected(&'static str),
}

/// Revalide une surface : annonce contre surface reelle, puis contrat et bornes du principal.
pub fn validate(announce: &Announce, seen: &Observed, limits: &Limits) -> Result<(), Rejection> {
    use Rejection::TextureMismatch as M;
    if seen.width != announce.width
        || seen.height != announce.height
        || seen.format != announce.format
        || seen.planes != announce.planes
        || seen.plane[0].3 != announce.bytes_per_row[0]
        || seen.plane[1].3 != announce.bytes_per_row[1]
        || seen.alloc_size != announce.alloc_size as u64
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
    let luma = seen.plane[0];
    let chroma = seen.plane[1];
    if luma.0 != w || luma.1 != h || luma.2 != 1 {
        return Err(M("plan de luminance hors contrat"));
    }
    if chroma.0 != w / 2 || chroma.1 != h / 2 || chroma.2 != 2 {
        return Err(M("plan de chrominance hors contrat"));
    }
    for (row, min) in [(luma.3, w), (chroma.3, w)] {
        if row < min || row > min + limits.row_slack {
            return Err(M("pas de ligne hors bornes"));
        }
    }
    let planes_size = luma.3 as u64 * h as u64 + chroma.3 as u64 * (h / 2) as u64;
    if seen.alloc_size < planes_size || seen.alloc_size > planes_size + limits.alloc_slack {
        return Err(M("taille allouee hors bornes"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn good() -> (Announce, Observed, Limits) {
        let (w, h) = (1280, 720);
        let observed = Observed {
            id: 7,
            width: w,
            height: h,
            format: NV12_VIDEO,
            planes: 2,
            plane: [(w, h, 1, 1280), (w / 2, h / 2, 2, 1280)],
            alloc_size: 1280 * 720 + 1280 * 360 + 4096,
        };
        let announce = Announce {
            seq: 1,
            number: 0,
            width: w,
            height: h,
            format: NV12_VIDEO,
            planes: 2,
            bytes_per_row: [1280, 1280],
            alloc_size: observed.alloc_size as u32,
        };
        (announce, observed, Limits::for_stream(w, h, 5))
    }

    #[test]
    fn given_a_conforming_surface_then_it_is_accepted() {
        let (a, o, l) = good();
        assert_eq!(validate(&a, &o, &l), Ok(()));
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
            assert!(matches!(validate(&lie, &o, &l), Err(Rejection::TextureMismatch(_))), "{lie:?}");
        }
    }

    #[test]
    fn given_a_consistent_but_out_of_contract_surface_then_texture_mismatch() {
        let (a, o, l) = good();
        let bgra = u32::from_be_bytes(*b"BGRA");
        let full = u32::from_be_bytes(*b"420f");
        let cases = [
            (Announce { format: bgra, ..a }, Observed { format: bgra, ..o }),
            (Announce { format: full, ..a }, Observed { format: full, ..o }),
            (Announce { planes: 1, ..a }, Observed { planes: 1, ..o }),
            (Announce { width: 7680, height: 4320, ..a }, Observed { width: 7680, height: 4320, ..o }),
            (
                Announce { bytes_per_row: [5120, 1280], alloc_size: 5120 * 720 + 1280 * 360, ..a },
                Observed { plane: [(1280, 720, 1, 5120), o.plane[1]], alloc_size: 5120 * 720 + 1280 * 360, ..o },
            ),
            (Announce { alloc_size: 64 << 20, ..a }, Observed { alloc_size: 64 << 20, ..o }),
            (Announce { alloc_size: 1000, ..a }, Observed { alloc_size: 1000, ..o }),
            (a, Observed { plane: [o.plane[0], (1280, 360, 1, 1280)], ..o }),
        ];
        for (announce, observed) in cases {
            assert!(
                matches!(validate(&announce, &observed, &l), Err(Rejection::TextureMismatch(_))),
                "{announce:?} {observed:?}"
            );
        }
    }
}
