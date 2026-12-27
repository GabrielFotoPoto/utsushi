//! Erreurs lisibles de l'interface (C8 à C11, maquette validée le 2026-12-11) : un genre stable, un titre et une
//! explication. Aucun texte ne contient de chemin, de nom de fichier, de valeur brute ni de code (C29, C10). Les
//! textes sont en français ; la traduction (`@tr`, sous-lot 1.8) s'appuie sur [`ErrorKind`], qui ne change pas.

use std::fmt;

/// Le genre d'erreur, identifiant stable (traductions, tests, journal sans donnée personnelle).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorKind {
    /// Fichier incomplet ou abîmé (C9, C10).
    Corrupt,
    /// GPU qui ne partage pas ses textures, ou autre GPU que celui du décodeur (C12, D2).
    GpuUnsuitable,
    /// Autre conteneur ou codec : WebM, AVI, AV1... (C11).
    Unsupported,
    /// Fichier déplacé, renommé ou supprimé (C11).
    Missing,
    /// Fichier sans droit de lecture (C11).
    Denied,
    /// Le fichier n'a pas pu être ouvert pour une autre raison.
    OpenFailed,
    /// Fichier au-delà des limites prises en charge (dimensions, pistes).
    LimitExceeded,
    /// Le processus de décodage s'est arrêté (C8).
    DecoderStopped,
    /// Aucune image depuis trop longtemps (C13).
    Timeout,
    /// Le processus de décodage ou d'analyse a violé le contrat : arrêté (C15, C16).
    DecoderFault,
    /// Erreur de l'affichage (GPU perdu, surface) : rouvrir le fichier.
    DisplayFault,
    /// Faute interne du lecteur.
    Internal,
    /// Un composant (analyse ou décodage) parle une autre version du protocole : arrêté, sans négociation (2.1, C44).
    Incompatible,
    /// Le dossier du fichier ne peut pas être lu pour trouver le suivant ou le précédent (2.4, C82).
    FolderUnreadable,
    /// L'Explorateur n'a pas pu montrer le fichier (2.4, C83).
    LocationFailed,
    /// Extension système codec absente confirmée (ex. HEVC, AV1, VP9 ; F.1, D-F6, CF4).
    SystemExtensionMissing,
    /// Profil vidéo ou matériel GPU incompatible avec le décodage matériel sans retour CPU (F.1, D2).
    UnsupportedProfile,
    /// Variante vidéo non prise en charge (ex. MPEG-4 Part 2 QPel, GMC ou entrelacé), sans mettre en cause le GPU (F.6b.4).
    UnsupportedVideoVariant,
    /// Échec du décodeur système (Media Foundation), distinct d'une extension absente ou d'un média corrompu (F.1).
    DecoderFailed,
    /// Dossier portable de l'application non lisible par le confinement Windows AppContainer (D10, CD11).
    SandboxFolderUnreadable,
    /// Flux AC-3 ou E-AC-3 brut, hors conteneur (en MKV et MP4 ces formats sont décodés ; jamais de silence, CS5).
    UnsupportedAudioAc3,
    /// Autre format audio non pris en charge (DTS, TrueHD, Opus, ALAC, AAC 7.1, PCE ou HE-AAC multicanal, dispositions à
    /// 3, 4, 5 ou 7 canaux ; CS5).
    UnsupportedAudio,
    /// Vidéo de plus de 8 bits (10 bits) : le décodage système ne sort que du NV12 8 bits.
    UnsupportedBitDepth,
    /// Vidéo dont la chrominance n'est pas du 4:2:0 (4:2:2, 4:4:4) : même cause.
    UnsupportedChroma,
    /// Le processus audio confiné s'est arrêté ou a échoué pendant la lecture : la vidéo continue sans son (S.3).
    AudioStopped,
    /// La piste audio par défaut est illisible : une autre piste du fichier est lue à sa place (R4, avis unique).
    AudioTrackSkipped,
    /// Le fichier audio externe est sur un partage réseau, refusé par sécurité (lot Son 0.5, C18).
    ExternalAudioNetwork,
    /// Le fichier audio externe est introuvable, dossier ou illisible (lot Son 0.5).
    ExternalAudioUnreadable,
    /// Le fichier audio externe est dans un format non pris en charge ou abîmé ; la piste d'origine continue (lot Son 0.5).
    ExternalAudioUnsupported,
    /// Le fichier audio externe n'a pas démarré à temps ou s'est arrêté ; la piste d'origine continue (lot Son 0.5).
    ExternalAudioFailed,
    /// Le dossier ouvert ne contient aucun fichier vidéo lisible par cette version (S.7 vidéo).
    FolderEmpty,
    /// Le dossier ouvert est sur un partage réseau UNC, refusé par sécurité (CS23, C18).
    FolderNetworkRefused,
    /// Le fichier de sous-titres est illisible (lot T.2b, sous-titres externes).
    SubtitlesUnreadable,
    /// Le fichier de sous-titres est sur un partage réseau, refusé par sécurité (lot T.2b, sous-titres externes).
    SubtitlesNetwork,
    /// Le fichier de sous-titres dépasse les bornes (taille, nombre de sous-titres) (lot T.2b, sous-titres externes).
    SubtitlesTooLarge,
    /// Le contenu n'est pas du SRT lisible (lot T.2b, sous-titres externes).
    SubtitlesInvalid,
    /// Le processus d'analyse des sous-titres a échoué ou été arrêté : la lecture continue (lot T.2b, sous-titres externes).
    SubtitlesFailed,
    /// Lecture de la piste trop lente : un nouvel essai est possible.
    SubtitlesTooSlow,
    /// La piste de sous-titres choisie n'est pas lisible par cette version (codec, ou refusée par le fils) : la précédente reste (ST.10).
    SubtitlesUnsupported,
}

impl ErrorKind {
    pub const ALL: [ErrorKind; 39] = [
        ErrorKind::Corrupt,
        ErrorKind::GpuUnsuitable,
        ErrorKind::Unsupported,
        ErrorKind::Missing,
        ErrorKind::Denied,
        ErrorKind::OpenFailed,
        ErrorKind::LimitExceeded,
        ErrorKind::DecoderStopped,
        ErrorKind::Timeout,
        ErrorKind::DecoderFault,
        ErrorKind::DisplayFault,
        ErrorKind::Internal,
        ErrorKind::Incompatible,
        ErrorKind::FolderUnreadable,
        ErrorKind::LocationFailed,
        ErrorKind::SystemExtensionMissing,
        ErrorKind::UnsupportedProfile,
        ErrorKind::UnsupportedVideoVariant,
        ErrorKind::DecoderFailed,
        ErrorKind::SandboxFolderUnreadable,
        ErrorKind::UnsupportedAudioAc3,
        ErrorKind::UnsupportedAudio,
        ErrorKind::UnsupportedBitDepth,
        ErrorKind::UnsupportedChroma,
        ErrorKind::AudioStopped,
        ErrorKind::AudioTrackSkipped,
        ErrorKind::ExternalAudioNetwork,
        ErrorKind::ExternalAudioUnreadable,
        ErrorKind::ExternalAudioUnsupported,
        ErrorKind::ExternalAudioFailed,
        ErrorKind::FolderEmpty,
        ErrorKind::FolderNetworkRefused,
        ErrorKind::SubtitlesUnreadable,
        ErrorKind::SubtitlesNetwork,
        ErrorKind::SubtitlesTooLarge,
        ErrorKind::SubtitlesInvalid,
        ErrorKind::SubtitlesFailed,
        ErrorKind::SubtitlesTooSlow,
        ErrorKind::SubtitlesUnsupported,
    ];

    /// Identifiant stable du genre : l'interface traduit les textes à partir de lui (`ui/texts.slint`), jamais de
    /// leur contenu. Ne change pas d'une version à l'autre.
    pub fn id(self) -> &'static str {
        match self {
            ErrorKind::Corrupt => "corrupt",
            ErrorKind::GpuUnsuitable => "gpu-unsuitable",
            ErrorKind::Unsupported => "unsupported",
            ErrorKind::Missing => "missing",
            ErrorKind::Denied => "denied",
            ErrorKind::OpenFailed => "open-failed",
            ErrorKind::LimitExceeded => "limit-exceeded",
            ErrorKind::DecoderStopped => "decoder-stopped",
            ErrorKind::Timeout => "timeout",
            ErrorKind::DecoderFault => "decoder-fault",
            ErrorKind::DisplayFault => "display-fault",
            ErrorKind::Internal => "internal",
            ErrorKind::Incompatible => "incompatible",
            ErrorKind::FolderUnreadable => "folder-unreadable",
            ErrorKind::LocationFailed => "location-failed",
            ErrorKind::SystemExtensionMissing => "system-extension-missing",
            ErrorKind::UnsupportedProfile => "unsupported-profile",
            ErrorKind::UnsupportedVideoVariant => "unsupported-video-variant",
            ErrorKind::DecoderFailed => "decoder-failed",
            ErrorKind::SandboxFolderUnreadable => "sandbox-folder-unreadable",
            ErrorKind::UnsupportedAudioAc3 => "unsupported-audio-dolby",
            ErrorKind::UnsupportedAudio => "unsupported-audio",
            ErrorKind::UnsupportedBitDepth => "unsupported-bit-depth",
            ErrorKind::UnsupportedChroma => "unsupported-chroma",
            ErrorKind::AudioStopped => "audio-stopped",
            ErrorKind::AudioTrackSkipped => "audio-track-skipped",
            ErrorKind::ExternalAudioNetwork => "external-audio-network",
            ErrorKind::ExternalAudioUnreadable => "external-audio-unreadable",
            ErrorKind::ExternalAudioUnsupported => "external-audio-unsupported",
            ErrorKind::ExternalAudioFailed => "external-audio-failed",
            ErrorKind::SubtitlesUnreadable => "subtitles-unreadable",
            ErrorKind::SubtitlesNetwork => "subtitles-network",
            ErrorKind::SubtitlesTooLarge => "subtitles-too-large",
            ErrorKind::SubtitlesInvalid => "subtitles-invalid",
            ErrorKind::SubtitlesFailed => "subtitles-failed",
            ErrorKind::SubtitlesTooSlow => "subtitles-too-slow",
            ErrorKind::SubtitlesUnsupported => "subtitles-unsupported",
            ErrorKind::FolderEmpty => "folder-empty",
            ErrorKind::FolderNetworkRefused => "folder-network-refused",
        }
    }

    /// Titre court et explication, en français (langue source : la version traduite est dans `ui/texts.slint`).
    pub fn texts(self) -> (&'static str, &'static str) {
        match self {
            ErrorKind::Corrupt => (
                "Ce fichier est abîmé",
                "Il est incomplet ou endommagé, Utsushi ne peut pas le lire. Essayez de le copier ou de le télécharger de nouveau.",
            ),
            ErrorKind::GpuUnsuitable => (
                "Cette carte graphique ne convient pas",
                "Utsushi doit partager les images avec le décodeur vidéo, ce que votre affichage ne permet pas (bureau à distance, pilote d'affichage de base ou deux cartes graphiques différentes). Essayez sur l'ordinateur lui-même, avec le pilote du fabricant.",
            ),
            ErrorKind::Unsupported => (
                "Format non pris en charge",
                "Cette version lit les fichiers MP4 (H.264), AVI (H.264, Xvid, DivX), ainsi que MKV et MOV (H.264, HEVC). Ce fichier est dans un autre format (par exemple WebM, WMV ou AV1).",
            ),
            ErrorKind::Missing => ("Fichier introuvable", "Le fichier a été déplacé, renommé ou supprimé."),
            ErrorKind::Denied => (
                "Accès refusé",
                "Vous n'avez pas le droit de lire ce fichier. Vérifiez ses autorisations ou choisissez un autre fichier.",
            ),
            ErrorKind::OpenFailed => (
                "Ouverture impossible",
                "Le fichier n'a pas pu être ouvert. Il est peut-être utilisé par un autre programme ou sur un disque indisponible.",
            ),
            ErrorKind::LimitExceeded => (
                "Fichier hors limites",
                "Les dimensions ou le contenu de ce fichier dépassent ce que cette version peut lire.",
            ),
            ErrorKind::DecoderStopped => (
                "La lecture s'est arrêtée",
                "Le module qui décode la vidéo s'est arrêté de façon inattendue. Utsushi reste utilisable : rouvrez le fichier ou choisissez-en un autre.",
            ),
            ErrorKind::Timeout => (
                "La vidéo ne démarre pas",
                "Le décodage ne produit aucune image depuis trop longtemps : il a été arrêté. Rouvrez le fichier ou choisissez-en un autre.",
            ),
            ErrorKind::DecoderFault => (
                "La lecture a été arrêtée",
                "Le module de décodage a envoyé des données invalides : il a été arrêté par sécurité. Utsushi reste utilisable : rouvrez le fichier ou choisissez-en un autre.",
            ),
            ErrorKind::DisplayFault => (
                "L'affichage a rencontré une erreur",
                "La carte graphique n'a pas pu afficher l'image. Rouvrez le fichier pour reprendre la lecture.",
            ),
            ErrorKind::Internal => (
                "Erreur interne",
                "Utsushi a rencontré une erreur inattendue. Rouvrez le fichier ou choisissez-en un autre.",
            ),
            ErrorKind::Incompatible => (
                "Composant incompatible",
                "Un composant d'Utsushi n'est pas de la même version que le lecteur : il a été arrêté. Utsushi reste utilisable. Réinstallez ou mettez à jour Utsushi, puis rouvrez le fichier.",
            ),
            ErrorKind::FolderUnreadable => (
                "Dossier illisible",
                "Utsushi ne peut pas lire le dossier de ce fichier pour trouver le suivant ou le précédent. Le fichier reste ouvert.",
            ),
            ErrorKind::LocationFailed => (
                "Emplacement impossible à ouvrir",
                "L'Explorateur n'a pas pu montrer ce fichier. Le fichier reste ouvert.",
            ),
            ErrorKind::SystemExtensionMissing => (
                "Extension système requise",
                "Ce format nécessite une extension vidéo Windows (par exemple HEVC, AV1 ou VP9) qui n'est pas installée sur cet ordinateur. Installez-la vous-même depuis le Microsoft Store, puis rouvrez le fichier.",
            ),
            ErrorKind::UnsupportedProfile => (
                "Profil ou matériel incompatible",
                "La carte graphique de cet ordinateur ne sait pas décoder ce profil vidéo en matériel. Utsushi ne bascule pas sur un décodage logiciel.",
            ),
            ErrorKind::UnsupportedVideoVariant => (
                "Variante vidéo non prise en charge",
                "Cette variante de la vidéo (par exemple QPel, GMC ou entrelacée) n'est pas prise en charge par cette version d'Utsushi. Choisissez un autre fichier.",
            ),
            ErrorKind::DecoderFailed => (
                "Échec du décodeur système",
                "Le décodeur système (Media Foundation) n'a pas pu traiter ce flux. Rouvrez le fichier ou choisissez-en un autre.",
            ),
            ErrorKind::SandboxFolderUnreadable => (
                "Utsushi ne peut pas démarrer depuis ce dossier",
                "Windows empêche les modules isolés d'Utsushi de se lancer depuis ce dossier. Cliquez sur « Autoriser ce dossier » pour ajuster les droits des exécutables d'Utsushi, ou déplacez le dossier dans Program Files.",
            ),
            ErrorKind::UnsupportedAudioAc3 => (
                "Fichier AC-3 ou E-AC-3 brut non pris en charge",
                "Ce fichier contient seulement un flux audio AC-3 ou E-AC-3, hors conteneur : cette version d'Utsushi ne peut pas le lire. Ces formats audio sont lus dans les vidéos MKV et MP4.",
            ),
            ErrorKind::UnsupportedAudio => (
                "Format audio non pris en charge",
                "Cette version d'Utsushi ne décode pas ce format audio (par exemple DTS, TrueHD, Opus ou ALAC). Formats audio pris en charge : PCM, FLAC, Vorbis, MP3, AC-3, E-AC-3 et AAC (mono, stéréo ou 5.1). Dans un fichier AVI, seul le son MP3 est lu.",
            ),
            ErrorKind::UnsupportedBitDepth => (
                "Vidéo 10 bits non prise en charge",
                "Cette version d'Utsushi ne décode que les vidéos H.264 en 8 bits (4:2:0). Ce fichier utilise plus de 8 bits par couleur : il ne peut pas être lu. Convertissez-le en 8 bits ou choisissez-en un autre.",
            ),
            ErrorKind::UnsupportedChroma => (
                "Chrominance vidéo non prise en charge",
                "Cette version d'Utsushi ne décode que les vidéos H.264 en 4:2:0 (8 bits). Ce fichier est en 4:2:2 ou 4:4:4 : il ne peut pas être lu. Convertissez-le en 4:2:0 ou choisissez-en un autre.",
            ),
            ErrorKind::AudioStopped => (
                "Le son s'est arrêté",
                "Le module qui décode le son s'est arrêté de façon inattendue. La vidéo continue sans son.",
            ),
            ErrorKind::AudioTrackSkipped => (
                "Une autre piste audio est lue",
                "La piste audio par défaut de ce fichier ne peut pas être lue par cette version d'Utsushi : une autre piste audio du fichier est lue à sa place.",
            ),
            ErrorKind::ExternalAudioNetwork => (
                "Fichier audio sur le réseau refusé",
                "Utsushi n'ouvre pas les fichiers audio sur le réseau par sécurité. Copiez le fichier sur un disque local. La piste audio d'origine continue.",
            ),
            ErrorKind::ExternalAudioUnreadable => (
                "Fichier audio illisible",
                "Le fichier audio choisi n'a pas pu être ouvert. Vérifiez qu'il existe encore et que vous avez le droit de le lire. La piste audio d'origine continue.",
            ),
            ErrorKind::ExternalAudioUnsupported => (
                "Fichier audio non pris en charge",
                "Cette version d'Utsushi ne peut pas lire ce fichier audio (format non pris en charge ou fichier abîmé). La piste audio d'origine continue.",
            ),
            ErrorKind::ExternalAudioFailed => (
                "Ouverture de la piste audio interrompue",
                "Le fichier audio externe n'a pas démarré à temps ou s'est arrêté. La piste audio d'origine continue.",
            ),
            ErrorKind::FolderEmpty => {
                ("Dossier sans fichier lisible", "Ce dossier ne contient aucun fichier vidéo que le lecteur sait lire.")
            }
            ErrorKind::SubtitlesUnreadable => (
                "Sous-titres illisibles",
                "Le fichier de sous-titres n'a pas pu être lu. Vérifiez qu'il existe encore et que vous avez le droit de le lire.",
            ),
            ErrorKind::SubtitlesNetwork => (
                "Sous-titres sur le réseau refusés",
                "Utsushi n'ouvre pas les fichiers de sous-titres sur le réseau par sécurité. Copiez le fichier sur un disque local.",
            ),
            ErrorKind::SubtitlesTooLarge => (
                "Sous-titres trop volumineux",
                "Ces sous-titres dépassent les limites prises en charge (taille, nombre de répliques ou d'effets). La vidéo continue.",
            ),
            ErrorKind::SubtitlesInvalid => (
                "Fichier de sous-titres invalide",
                "Ce fichier n'est pas un fichier de sous-titres SRT lisible. Les autres formats viendront dans une prochaine version.",
            ),
            ErrorKind::SubtitlesUnsupported => (
                "Piste de sous-titres non prise en charge",
                "Cette version d'Utsushi ne sait pas encore lire cette piste de sous-titres. La vidéo continue, avec la piste de sous-titres précédente s'il y en avait une.",
            ),
            ErrorKind::SubtitlesTooSlow => (
                "Lecture des sous-titres trop longue",
                "Le fichier est trop long à lire depuis ce disque. La vidéo continue ; choisissez de nouveau la piste pour réessayer.",
            ),
            ErrorKind::SubtitlesFailed => (
                "Sous-titres indisponibles",
                "L'analyse du fichier de sous-titres s'est arrêtée de façon inattendue. La vidéo continue sans sous-titres.",
            ),
            ErrorKind::FolderNetworkRefused => (
                "Dossier réseau refusé",
                "Utsushi n'ouvre pas les dossiers sur le réseau par sécurité. Copiez les fichiers sur un disque local.",
            ),
        }
    }
}

/// L'erreur telle que l'interface l'affiche.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserError {
    pub kind: ErrorKind,
}

impl UserError {
    pub fn new(kind: ErrorKind) -> UserError {
        UserError { kind }
    }

    pub fn title(&self) -> &'static str {
        self.kind.texts().0
    }

    pub fn detail(&self) -> &'static str {
        self.kind.texts().1
    }
}

impl From<ErrorKind> for UserError {
    fn from(kind: ErrorKind) -> UserError {
        UserError::new(kind)
    }
}

impl fmt::Display for UserError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} : {}", self.title(), self.detail())
    }
}

impl std::error::Error for UserError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_every_kind_when_displayed_then_title_and_detail_exist_and_are_distinct() {
        let mut titles = Vec::new();
        for kind in ErrorKind::ALL {
            let (title, detail) = kind.texts();
            assert!(!title.is_empty() && detail.ends_with('.'), "{kind:?}");
            titles.push(title);
        }
        titles.sort_unstable();
        titles.dedup();
        assert_eq!(titles.len(), ErrorKind::ALL.len(), "deux genres partagent un titre");
    }

    #[test]
    fn given_every_kind_when_identified_then_the_ids_are_distinct_lowercase_words() {
        let mut ids: Vec<_> = ErrorKind::ALL.iter().map(|kind| kind.id()).collect();
        assert!(ids.iter().all(|id| !id.is_empty() && id.chars().all(|c| c.is_ascii_lowercase() || c == '-')));
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), ErrorKind::ALL.len());
    }

    #[test]
    fn given_every_kind_when_displayed_then_no_path_code_or_raw_value_appears() {
        for kind in ErrorKind::ALL {
            let error = UserError::new(kind);
            let text = format!("{} {}", error.title(), error.detail());
            assert!(!text.contains(['\\', '/']), "{text}");
            assert!(!text.contains("0x") && !text.contains(".mp4") && !text.contains("HRESULT"), "{text}");
            assert!(
                !text
                    .replace("H.264", "")
                    .replace("MP4", "")
                    .replace("AV1", "")
                    .replace("VP9", "")
                    .replace("E-AC-3", "")
                    .replace("AC-3", "")
                    .replace("MP3", "")
                    .replace("5.1", "")
                    .replace("10 bits", "")
                    .replace("8 bits", "")
                    .replace("4:2:0", "")
                    .replace("4:2:2", "")
                    .replace("4:4:4", "")
                    .chars()
                    .any(|c| c.is_ascii_digit()),
                "{text}"
            );
            assert!(!text.contains("http") && !text.contains("ms-windows-store"), "{text}");
        }
    }

    #[test]
    fn given_the_kinds_of_f1_when_compared_then_extension_profile_and_decoder_failed_are_distinct() {
        let ext = UserError::new(ErrorKind::SystemExtensionMissing);
        let prof = UserError::new(ErrorKind::UnsupportedProfile);
        let dec = UserError::new(ErrorKind::DecoderFailed);
        let unsup = UserError::new(ErrorKind::Unsupported);
        let gpu = UserError::new(ErrorKind::GpuUnsuitable);
        let all = [ext, prof, dec, unsup, gpu];
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                assert_ne!(a.title(), b.title());
                assert_ne!(a.detail(), b.detail());
            }
        }
    }

    #[test]
    fn given_the_kinds_of_c11_when_compared_then_missing_denied_and_unsupported_say_different_things() {
        let a = UserError::new(ErrorKind::Missing).detail();
        let b = UserError::new(ErrorKind::Denied).detail();
        let c = UserError::new(ErrorKind::Unsupported).detail();
        assert!(a != b && b != c && a != c);
        assert!(c.contains("MKV") && c.contains("HEVC"));
    }
}
