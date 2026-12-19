//! Contrôles des annonces du décodeur qui ne demandent pas de GPU : même adaptateur (C12), emplacement dans le
//! pool, description réelle d'une texture ouverte contre son annonce (C16, menaces 8 et 13). Le décodeur est
//! considéré comme compromettable : ces fonctions sont la frontière.

use crate::error::RenderError;
use utsushi_ipc::PixelFormat;

/// `DXGI_FORMAT_NV12`.
pub const DXGI_FORMAT_NV12: u32 = 103;
/// `DXGI_FORMAT_P010`.
pub const DXGI_FORMAT_P010: u32 = 104;
/// Nombre de plans d'une texture NV12 ou P010 (luminance, puis chrominance entrelacée).
pub const NV12_PLANES: u32 = 2;

/// Description réelle d'une ressource D3D12 ouverte par poignée : ce que le principal lit lui-même, sans
/// croire l'annonce. Lue par [`crate::d3d`], comparée ici.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceDesc {
    /// Vrai si la ressource est une texture 2D (et non un tampon ou une texture 1D ou 3D).
    pub is_texture_2d: bool,
    /// Valeur brute de `DXGI_FORMAT`.
    pub dxgi_format: u32,
    pub width: u64,
    pub height: u32,
    pub array_size: u16,
    pub mip_levels: u16,
    pub sample_count: u32,
    /// Nombre de plans du format (2 pour NV12).
    pub plane_count: u32,
}

impl ResourceDesc {
    /// Nombre de sous-ressources : mips x tableau x plans.
    pub fn subresources(&self) -> u64 {
        u64::from(self.mip_levels) * u64::from(self.array_size) * u64::from(self.plane_count)
    }
}

/// Compare la description réelle à l'annonce : NV12 ou P010 de `width` x `height`, une seule image, un seul niveau,
/// sans multi-échantillonnage, deux sous-ressources. Le premier écart est rapporté.
pub fn check_texture(
    slot: usize,
    width: u32,
    height: u32,
    pixel_format: PixelFormat,
    actual: &ResourceDesc,
) -> Result<(), RenderError> {
    let mismatch = |field: &'static str, announced: String, actual: String| {
        Err(RenderError::TextureMismatch { slot, field, announced, actual })
    };
    if !actual.is_texture_2d {
        return mismatch("type", "texture 2D".into(), "autre ressource".into());
    }
    let (expected_dxgi, expected_name) = match pixel_format {
        PixelFormat::Nv12 => (DXGI_FORMAT_NV12, "NV12"),
        PixelFormat::P010 => (DXGI_FORMAT_P010, "P010"),
        PixelFormat::Unknown => {
            return mismatch("format", "NV12 ou P010".into(), format!("format {}", actual.dxgi_format));
        }
    };
    if actual.dxgi_format != expected_dxgi {
        return mismatch("format", expected_name.into(), format!("format {}", actual.dxgi_format));
    }
    if actual.width != u64::from(width) {
        return mismatch("largeur", width.to_string(), actual.width.to_string());
    }
    if actual.height != height {
        return mismatch("hauteur", height.to_string(), actual.height.to_string());
    }
    if actual.array_size != 1 {
        return mismatch("tableau", "1".into(), actual.array_size.to_string());
    }
    if actual.mip_levels != 1 {
        return mismatch("niveaux", "1".into(), actual.mip_levels.to_string());
    }
    if actual.sample_count != 1 {
        return mismatch("échantillons", "1".into(), actual.sample_count.to_string());
    }
    if actual.subresources() != u64::from(NV12_PLANES) {
        return mismatch("sous-ressources", NV12_PLANES.to_string(), actual.subresources().to_string());
    }
    Ok(())
}

/// Le décodeur doit travailler sur l'adaptateur du principal : sinon refus avant toute ouverture (C12).
pub fn check_luid(announced: u64, own: u64) -> Result<(), RenderError> {
    // 0 n'est jamais un LUID valide : c'est la valeur d'un identifiant absent ou illisible.
    if announced != 0 && announced == own { Ok(()) } else { Err(RenderError::AdapterMismatch { announced, own }) }
}

/// Un emplacement hors du pool importé est refusé sans être utilisé (C16, défense en profondeur : l'automate
/// de `utsushi-ipc` le refuse déjà).
pub fn check_slot(slot: u32, pool_len: usize) -> Result<usize, RenderError> {
    match usize::try_from(slot) {
        Ok(s) if s < pool_len => Ok(s),
        _ => Err(RenderError::SlotOutOfPool { slot, pool_len }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nv12(width: u64, height: u32) -> ResourceDesc {
        ResourceDesc {
            is_texture_2d: true,
            dxgi_format: DXGI_FORMAT_NV12,
            width,
            height,
            array_size: 1,
            mip_levels: 1,
            sample_count: 1,
            plane_count: NV12_PLANES,
        }
    }

    fn field_of(r: Result<(), RenderError>) -> &'static str {
        match r {
            Err(RenderError::TextureMismatch { field, .. }) => field,
            other => panic!("écart attendu, obtenu {other:?}"),
        }
    }

    #[test]
    fn une_texture_conforme_est_acceptee() {
        assert!(check_texture(0, 1920, 1080, PixelFormat::Nv12, &nv12(1920, 1080)).is_ok());
        assert_eq!(nv12(2, 2).subresources(), 2);
        let p010 = ResourceDesc { dxgi_format: DXGI_FORMAT_P010, ..nv12(1916, 1080) };
        assert!(check_texture(0, 1916, 1080, PixelFormat::P010, &p010).is_ok());
        // A5 : annonce P010 avec texture reelle NV12 (ou inversement) -> refusee.
        assert_eq!(field_of(check_texture(1, 1916, 1080, PixelFormat::P010, &nv12(1916, 1080))), "format");
        assert_eq!(field_of(check_texture(1, 1916, 1080, PixelFormat::Nv12, &p010)), "format");
    }

    #[test]
    fn chaque_ecart_est_refuse_et_nomme() {
        let ok = nv12(1920, 1080);
        let cases = [
            ("type", ResourceDesc { is_texture_2d: false, ..ok.clone() }),
            // DXGI_FORMAT_B8G8R8A8_UNORM (87) et R8_UNORM (61) annoncés comme du NV12.
            ("format", ResourceDesc { dxgi_format: 87, ..ok.clone() }),
            ("format", ResourceDesc { dxgi_format: 61, ..ok.clone() }),
            ("largeur", nv12(1280, 1080)),
            ("largeur", nv12(u64::from(u32::MAX) + 1920, 1080)),
            ("hauteur", nv12(1920, 720)),
            ("tableau", ResourceDesc { array_size: 2, ..ok.clone() }),
            ("niveaux", ResourceDesc { mip_levels: 4, ..ok.clone() }),
            ("échantillons", ResourceDesc { sample_count: 4, ..ok.clone() }),
            ("sous-ressources", ResourceDesc { plane_count: 1, ..ok.clone() }),
            ("sous-ressources", ResourceDesc { plane_count: 3, ..ok.clone() }),
        ];
        for (field, desc) in cases {
            assert_eq!(field_of(check_texture(3, 1920, 1080, PixelFormat::Nv12, &desc)), field, "{desc:?}");
        }
    }

    #[test]
    fn l_ecart_porte_le_numero_de_l_emplacement_et_les_deux_valeurs() {
        match check_texture(4, 1920, 1080, PixelFormat::Nv12, &nv12(640, 1080)) {
            Err(RenderError::TextureMismatch { slot, announced, actual, .. }) => {
                assert_eq!((slot, announced.as_str(), actual.as_str()), (4, "1920", "640"));
            }
            other => panic!("{other:?}"),
        }
        assert!(
            RenderError::TextureMismatch { slot: 4, field: "largeur", announced: "1920".into(), actual: "640".into() }
                .blames_child()
        );
    }

    #[test]
    fn un_adaptateur_different_est_refuse() {
        assert!(check_luid(0x1_0000_ABCD, 0x1_0000_ABCD).is_ok());
        assert!(matches!(
            check_luid(0x2_0000_ABCD, 0x1_0000_ABCD),
            Err(RenderError::AdapterMismatch { announced: 0x2_0000_ABCD, own: 0x1_0000_ABCD })
        ));
    }

    #[test]
    fn un_emplacement_hors_du_pool_est_refuse() {
        assert_eq!(check_slot(0, 5).unwrap(), 0);
        assert_eq!(check_slot(4, 5).unwrap(), 4);
        for slot in [5, 15, 16, u32::MAX] {
            assert!(matches!(check_slot(slot, 5), Err(RenderError::SlotOutOfPool { pool_len: 5, .. })), "{slot}");
        }
        assert!(check_slot(0, 0).is_err());
    }
}

#[cfg(test)]
mod tests_luid_nul {
    use super::*;

    #[test]
    fn le_luid_zero_est_toujours_refuse() {
        // 0 est la valeur de repli d'un LUID illisible : un décodeur qui l'annonce ne doit jamais passer, même
        // si le LUID du principal est lui aussi 0 par erreur.
        assert!(matches!(check_luid(0, 0), Err(RenderError::AdapterMismatch { announced: 0, .. })));
        assert!(matches!(check_luid(0, 0x1_0000_ABCD), Err(RenderError::AdapterMismatch { .. })));
        assert!(matches!(check_luid(0x1_0000_ABCD, 0), Err(RenderError::AdapterMismatch { .. })));
    }
}
