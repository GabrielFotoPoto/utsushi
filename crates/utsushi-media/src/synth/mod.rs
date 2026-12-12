//! Vidéos de synthèse pour les tests (feature `synth`) : un motif connu image par image (`pattern`) encodé en MP4
//! par l'encodeur de Media Foundation (`encode`). Aucune source externe, aucun fichier personnel : le même motif
//! sert à produire la vidéo et à contrôler les images décodées (couleurs de référence, numéro d'image).

pub mod encode;
pub mod pattern;

use std::fmt;

pub use encode::generate;
pub use pattern::Matrix;

/// Codec de la vidéo de synthèse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoCodec {
    H264,
    Hevc,
}

/// Ce qu'il faut pour produire une vidéo : la même spécification donne le même fichier de test.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spec {
    pub codec: VideoCodec,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub frames: u32,
    pub matrix: Matrix,
    /// `false` : les types Media Foundation ne déclarent ni matrice ni primaires (cas général du H.264 sans VUI) ;
    /// les pixels sont tout de même calculés avec `matrix`.
    pub tagged: bool,
    /// Rapport d'aspect des pixels déclaré dans le fichier (1:1 : pixels carrés).
    pub sar: (u32, u32),
    /// Rotation d'affichage déclarée dans le fichier, en degrés (0, 90, 180 ou 270).
    pub rotation_degrees: u32,
}

impl Spec {
    pub const fn new(codec: VideoCodec, width: u32, height: u32, fps: u32, frames: u32) -> Spec {
        Spec {
            codec,
            width,
            height,
            fps,
            frames,
            matrix: Matrix::Bt709,
            tagged: true,
            sar: (1, 1),
            rotation_degrees: 0,
        }
    }

    pub const fn with_matrix(self, matrix: Matrix) -> Spec {
        Spec { matrix, ..self }
    }

    /// La même vidéo sans matrice ni primaires déclarées.
    pub const fn untagged(self) -> Spec {
        Spec { tagged: false, ..self }
    }

    /// La même vidéo avec un rapport d'aspect de pixels et une rotation déclarés (2.1, C48).
    pub const fn with_display(self, sar: (u32, u32), rotation_degrees: u32) -> Spec {
        Spec { sar, rotation_degrees, ..self }
    }

    /// Nom de fichier stable de la spécification (le cache des tests s'en sert).
    pub fn file_name(&self) -> String {
        let codec = match self.codec {
            VideoCodec::H264 => "h264",
            VideoCodec::Hevc => "hevc",
        };
        let matrix = match self.matrix {
            Matrix::Bt601 => "601",
            Matrix::Bt709 => "709",
        };
        let tag = if self.tagged { "" } else { "-untagged" };
        let display = if self.sar == (1, 1) && self.rotation_degrees == 0 {
            String::new()
        } else {
            format!("-sar{}x{}-rot{}", self.sar.0, self.sar.1, self.rotation_degrees)
        };
        format!("{codec}-{}x{}-{}fps-{}f-{matrix}{tag}{display}-v1.mp4", self.width, self.height, self.fps, self.frames)
    }

    /// Instant de l'image `n`, en microsecondes.
    pub fn frame_time_us(&self, n: u32) -> i64 {
        // Même arithmétique que l encodeur (durée d image entière en 100 ns), pour retrouver ses horodatages.
        i64::from(n) * (10_000_000 / i64::from(self.fps)) / 10
    }
}

impl fmt::Display for Spec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.file_name())
    }
}
