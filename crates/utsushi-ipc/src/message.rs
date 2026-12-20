//! Les messages du contrat et leurs bornes. Aucun message ne porte de chemin (C14) : les seuls textes sont
//! le nom du décodeur (alphabet sans séparateur de chemin) et les titres de pistes et de chapitres (`Title`,
//! sans caractère de contrôle ni de sens d'écriture, jamais écrits dans un journal).

use crate::error::IpcError;
use crate::limits::*;

/// Énumération à valeur sur un octet : refus de toute valeur inconnue au décodage.
macro_rules! wire_enum {
    ($(#[$meta:meta])* $name:ident { $($(#[$vmeta:meta])* $variant:ident = $value:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum $name { $($(#[$vmeta])* $variant = $value),+ }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            pub(crate) fn from_wire(value: u8) -> Option<Self> {
                match value {
                    $($value => Some($name::$variant),)+
                    _ => None,
                }
            }

            pub(crate) fn to_wire(self) -> u8 {
                self as u8
            }
        }
    };
}

wire_enum! {
    /// Famille d'un message, utilisée dans les erreurs et pour l'étiquette de la trame.
    Kind {
        Hello = 1,
        Open = 2,
        Probe = 3,
        PoolInit = 4,
        FrameReady = 5,
        FrameRelease = 6,
        Eos = 7,
        Error = 8,
        Seek = 9,
        Step = 10,
        Rate = 11,
        Stats = 12,
        StatsReply = 13,
        AudioRingInit = 14,
        SelectAudioTrack = 15,
        AudioBlockReady = 16,
        AudioBlockRelease = 17,
        OpenAudio = 18,
        AudioTrackReply = 19,
        SubtitleCues = 20,
    }
}

wire_enum! {
    /// Processus qui parle, annoncé dans la poignée de main.
    Role { Main = 1, Analyze = 2, Decode = 3, Audio = 4 }
}

wire_enum! {
    /// Conteneur identifié par signature d'en-tête dans la sonde (jamais par l'extension seule, CF1).
    Container {
        Unknown = 0,
        Mp4 = 1,
        Mov = 2,
        Mkv = 3,
        WebM = 4,
        Ogg = 5,
        Wav = 6,
        Flac = 7,
        Mp3 = 8,
        Avi = 9,
        MpegTs = 10,
    }
}

wire_enum! {
    /// Codec reconnu par la sonde (vidéo ou audio ; information, pas une promesse de lecture).
    Codec {
        Unknown = 0,
        H264 = 1,
        Hevc = 2,
        Av1 = 3,
        Vp9 = 4,
        Vp8 = 5,
        Mpeg2 = 6,
        Aac = 7,
        Flac = 8,
        Vorbis = 9,
        Opus = 10,
        Mp3 = 11,
        Pcm = 12,
        Alac = 13,
        Ac3 = 14,
        Eac3 = 15,
        Pgs = 16,
    }
}

wire_enum! {
    /// Matrice de couleur lue dans le flux ; `Unknown` laisse le principal appliquer son heuristique (C5).
    ColorMatrix { Unknown = 0, Bt601 = 1, Bt709 = 2 }
}

wire_enum! {
    /// Cause d'un échec annoncé par un fils : un code, jamais de texte (ni chemin ni nom de fichier).
    ErrorCode {
        OpenFailed = 1,
        UnsupportedFormat = 2,
        CorruptMedia = 3,
        GpuMismatch = 4,
        GpuSharingUnsupported = 5,
        LimitExceeded = 6,
        Internal = 7,
        /// Commande que le fils ne sait pas encore exécuter (`Rate` réservé).
        NotSupported = 8,
        /// Extension système codec absente confirmée (ex. HEVC, AV1, VP9, MPEG-2 ; sans téléchargement auto, D-F6).
        SystemExtensionMissing = 9,
        /// Profil vidéo ou matériel GPU incompatible avec le décodage matériel sans retour CPU (D2).
        UnsupportedProfile = 10,
        /// Échec du décodeur système / MFT, distinct d'une extension absente ou d'un média corrompu.
        DecoderFailed = 11,
        /// Piste ou fichier audio AC-3 ou E-AC-3 (repoussé en S.2b par Q2, jamais de silence, CS5).
        UnsupportedAudioAc3 = 12,
        /// Autre format audio non pris en charge en S.2 (DTS, TrueHD, Opus, ALAC, AAC > 2 canaux ; CS5).
        UnsupportedAudio = 13,
        /// Vidéo H.264 de plus de 8 bits : le décodeur système ne sort que du NV12 (8 bits) et le rendu ne lit que lui.
        UnsupportedBitDepth = 14,
        /// Vidéo H.264 dont la chrominance n'est pas du 4:2:0 (4:2:2, 4:4:4, monochrome) : refusée pour la même raison.
        UnsupportedChroma = 15,
    }
}

wire_enum! {
    /// Précision d'un `Seek` : `Precise` livre d'abord une image au moins égale à la cible ; `Keyframe` livre
    /// l'image clé qui précède la cible, sans décoder jusqu'à elle (plus rapide, moins exact).
    SeekMode { Precise = 1, Keyframe = 2 }
}

wire_enum! {
    /// Format des textures du pool. `Unknown` n'est permis que dans la sonde (le conteneur ne le dit pas toujours) :
    /// le décodeur annonce toujours le format réel. `P010` est déclarable mais le principal le refuse tant qu'il
    /// n'est pas rendu (C49).
    PixelFormat { Unknown = 0, Nv12 = 1, P010 = 2 }
}

wire_enum! {
    /// Rotation d'affichage déclarée par le fichier, dans le sens horaire. Portée par le contrat, pas encore
    /// appliquée à l'affichage (lot 3, #74).
    Rotation { Deg0 = 0, Deg90 = 1, Deg180 = 2, Deg270 = 3 }
}

wire_enum! {
    /// Nature d'une piste décrite par la sonde.
    TrackKind { Video = 1, Audio = 2, Subtitle = 3, Other = 4 }
}

/// Rapport largeur:hauteur d'un pixel (SAR). Les deux composantes sont non nulles et leur rapport est borné
/// (`MAX_SAR_RATIO`) ; « inconnu » s'écrit `None` à côté, jamais 0:0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sar {
    pub num: u16,
    pub den: u16,
}

impl Sar {
    /// `None` si une composante est nulle ou si le rapport sort des bornes du contrat.
    pub fn new(num: u16, den: u16) -> Option<Sar> {
        let sar = Sar { num, den };
        sar.is_valid().then_some(sar)
    }

    /// Un rapport lu dans un fichier ou dans Media Foundation (entiers 32 bits), ramené par son plus grand
    /// diviseur commun à des composantes de 16 bits. `None` s'il est nul, trop grand ou hors des bornes du contrat :
    /// un SAR douteux est ignoré par celui qui le lit, jamais transmis.
    pub fn from_ratio(horizontal: u32, vertical: u32) -> Option<Sar> {
        let (mut a, mut b) = (horizontal, vertical);
        while b != 0 {
            (a, b) = (b, a % b);
        }
        let divisor = a.max(1);
        Sar::new(u16::try_from(horizontal / divisor).ok()?, u16::try_from(vertical / divisor).ok()?)
    }

    pub fn is_valid(&self) -> bool {
        let (num, den) = (u32::from(self.num), u32::from(self.den));
        num != 0 && den != 0 && num <= den * MAX_SAR_RATIO && den <= num * MAX_SAR_RATIO
    }
}

/// Texte venu d'un fichier (titre de piste ou de chapitre) : UTF-8, 64 octets au plus, sans caractère de contrôle,
/// invisible (largeur nulle), de sens d'écriture (BiDi) ni séparateur de ligne. On ne peut pas construire un titre qui enfreint la règle, et
/// `Debug` n'écrit jamais le contenu (jamais dans un journal). Le contenu n'est jamais interprété : seul un
/// affichage en texte brut est permis.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct Title(String);

impl Title {
    /// Règle du principal : refuse (`InvalidField("title")`) un texte trop long ou contenant un caractère interdit,
    /// sans rien corriger de ce que dit un fils.
    pub fn new(text: &str) -> Result<Title, IpcError> {
        if text.len() > MAX_TITLE_LEN || text.chars().any(is_forbidden_in_title) {
            return Err(IpcError::InvalidField("title"));
        }
        Ok(Title(text.to_string()))
    }

    /// Règle du producteur (processus d'analyse) : retire les caractères interdits puis coupe à 64 octets sur une
    /// frontière de caractère. Le résultat passe toujours [`Title::new`].
    pub fn sanitized(text: &str) -> Title {
        let mut clean = String::new();
        for c in text.chars().filter(|c| !is_forbidden_in_title(*c)) {
            if clean.len() + c.len_utf8() > MAX_TITLE_LEN {
                break;
            }
            clean.push(c);
        }
        Title(clean)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Title {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Title({} octets)", self.0.len())
    }
}

/// Interdits dans un titre : contrôles C0 et C1, séparateurs de ligne et de paragraphe (U+2028, U+2029), U+061C, et les
/// caractères invisibles ou de direction : U+200B à U+200F (espaces de largeur nulle, liants, marques de direction),
/// U+202A à U+202E (formatage BiDi), U+2060 à U+2064 (liant de mot, opérateurs invisibles), U+2066 à U+2069 (isolats
/// BiDi) et U+FEFF (marque d'ordre des octets). Interdire le liant U+200D coupe les emojis composés en leurs éléments :
/// c'est voulu (un titre n'a pas besoin d'être composé, et un texte invisible ne doit pas passer).
fn is_forbidden_in_title(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{061C}' | '\u{2028}' | '\u{2029}' | '\u{FEFF}')
        || ('\u{200B}'..='\u{200F}').contains(&c)
        || ('\u{202A}'..='\u{202E}').contains(&c)
        || ('\u{2060}'..='\u{2064}').contains(&c)
        || ('\u{2066}'..='\u{2069}').contains(&c)
}

/// Une piste du fichier, telle que la décrit la sonde.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackInfo {
    pub kind: TrackKind,
    /// Code de langue ISO 639-2 en trois lettres minuscules ; `None` si le fichier ne le dit pas.
    pub language: Option<[u8; 3]>,
    pub title: Title,
    /// Codec de la piste (`Codec::Unknown` si non renseigné par la sonde).
    pub codec: Codec,
    /// Nombre de canaux audio (`0` = inconnu ou piste non audio ; sinon `1..=MAX_AUDIO_CHANNELS`).
    pub channels: u8,
    /// Fréquence d'échantillonnage audio en Hz (`0` = inconnu ou piste non audio ; sinon `8000..=384000`).
    pub sample_rate: u32,
    /// Piste marquée par défaut dans le conteneur.
    pub default: bool,
    /// Identifiant de la piste dans le conteneur (`tkhd` en MP4, `TrackNumber` en MKV) ; `0` = inconnu. C'est lui,
    /// et non le rang dans `tracks`, que `OpenAudio` et `SelectAudioTrack` désignent.
    pub track_id: u32,
    /// Piste de sous-titres « forcés » (dialogues étrangers seulement) ; `false` quand le fichier ne le dit pas ou le
    /// dit de travers (drapeau vide, valeur autre que 0 et 1, élément répété). Information : rien ne l'active d'office.
    pub forced: bool,
    /// Piste pour sourds et malentendants (SDH) ; mêmes règles que `forced`.
    pub hearing_impaired: bool,
}

impl TrackInfo {
    /// Construit une piste sans métadonnées audio détaillées (utilisé par les pistes vidéo/autres).
    pub fn basic(kind: TrackKind, language: Option<[u8; 3]>, title: Title) -> Self {
        Self {
            kind,
            language,
            title,
            codec: Codec::Unknown,
            channels: 0,
            sample_rate: 0,
            default: false,
            track_id: 0,
            forced: false,
            hearing_impaired: false,
        }
    }
}

/// Fragment de texte d'une ligne de sous-titre, avec ses attributs minimaux. Le texte vient d'un fichier non fiable :
/// `Debug` n'écrit jamais son contenu (C29), et le principal le revalide avant tout usage (`subtitle::revalidate_cues`).
#[derive(Clone, PartialEq, Eq)]
pub struct SubtitleSpan {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
}

impl SubtitleSpan {
    /// Un fragment sans attribut.
    pub fn plain(text: &str) -> SubtitleSpan {
        SubtitleSpan { text: text.to_string(), bold: false, italic: false, underline: false }
    }
}

impl std::fmt::Debug for SubtitleSpan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SubtitleSpan({} octets)", self.text.len())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SubtitleLine {
    pub spans: Vec<SubtitleSpan>,
}

/// Une cue de sous-titre : minutage en millisecondes (signé : une valeur négative est un défaut que le principal
/// écarte à la revalidation, il n'est pas un champ interdit) et lignes de texte brut.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitleCue {
    pub start_ms: i64,
    pub end_ms: i64,
    pub lines: Vec<SubtitleLine>,
}

/// Un chapitre du fichier : un repère nommé, en millisecondes depuis le début.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChapterInfo {
    pub start_ms: u64,
    pub title: Title,
}

/// La piste vidéo que la sonde a retenue. Absente pour un fichier sans image (audio seul).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoInfo {
    pub width: u32,
    pub height: u32,
    pub codec: Codec,
    /// `Unknown` tant que la sonde ne lit pas la configuration du codec : le décodeur annonce le format réel.
    pub pixel_format: PixelFormat,
    pub sar: Option<Sar>,
    pub rotation: Rotation,
}

/// Sonde du processus d'analyse : champs numériques bornés et titres assainis (C19, C47, CF1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeInfo {
    /// Conteneur identifié par signature d'en-tête.
    pub container: Container,
    pub duration_ms: u64,
    /// `None` : aucune piste vidéo (fichier audio seul), ce qui n'est pas une erreur du contrat.
    pub video: Option<VideoInfo>,
    pub tracks: Vec<TrackInfo>,
    pub chapters: Vec<ChapterInfo>,
}

/// Annonce du pool de textures partagées par le processus de décodage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolInit {
    pub epoch: u32,
    /// Identifiant de l'adaptateur graphique (comparé par le principal au sien, C12).
    pub luid: u64,
    pub width: u32,
    pub height: u32,
    pub matrix: ColorMatrix,
    pub full_range: bool,
    /// Format des textures (jamais `Unknown` ici).
    pub pixel_format: PixelFormat,
    pub sar: Option<Sar>,
    pub rotation: Rotation,
    /// Poignées de textures, une par emplacement : valeurs numériques sans usage à ce niveau.
    pub handles: Vec<u64>,
    pub fence: u64,
    /// Nom du décodeur, pour le diagnostic seulement.
    pub decoder: String,
}

/// Annonce du tampon circulaire PCM f32 anonyme par le processus de décodage audio (lot son S.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioRingInit {
    pub epoch: u32,
    /// Poignée de section mémoire partagée anonyme du fils (importée en lecture seule par le principal).
    pub handle: u64,
    /// Capacité totale du tampon circulaire en octets (`1..=MAX_AUDIO_RING_BYTES`).
    pub capacity_bytes: u32,
    /// Fréquence d'échantillonnage en Hz (`MIN_AUDIO_SAMPLE_RATE..=MAX_AUDIO_SAMPLE_RATE`).
    pub sample_rate: u32,
    /// Nombre de canaux PCM entrelacés (`1..=MAX_AUDIO_CHANNELS`).
    pub channels: u8,
    /// Nom du décodeur audio, pour le diagnostic seulement.
    pub decoder: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    /// Poignée de main. La version est toujours [`crate::PROTOCOL_VERSION`] : un autre numéro n'est
    /// pas représentable et est refusé au décodage.
    Hello {
        role: Role,
    },
    /// Principal vers fils, une seule fois par session. `file_handle` est la valeur de la poignée de fichier, déjà
    /// dupliquée dans le processus du fils (jamais un chemin). Les déplacements suivants passent par `Seek`.
    Open {
        epoch: u32,
        file_handle: u64,
        start_us: i64,
    },
    /// Analyse vers principal : résultat de la sonde.
    Probe(ProbeInfo),
    PoolInit(PoolInit),
    FrameReady {
        epoch: u32,
        slot: u32,
        fence_val: u64,
        pts_us: i64,
    },
    /// Principal vers décodage : rend l'emplacement (`fence_val` est celle du `FrameReady` correspondant).
    FrameRelease {
        epoch: u32,
        slot: u32,
        fence_val: u64,
    },
    Eos {
        epoch: u32,
    },
    /// Fils vers principal : échec, terminal pour la session.
    Error {
        code: ErrorCode,
    },
    /// Principal vers décodage : se déplacer à `target_us` dans le fichier déjà ouvert, sous une époque supérieure
    /// à la courante. Rend tous les emplacements sans `FrameRelease`.
    Seek {
        epoch: u32,
        mode: SeekMode,
        target_us: i64,
    },
    /// Principal vers décodage (2.9, image par image) : décoder au plus une image puis s'arrêter en attendant un
    /// autre `Step` ou un `Seek`. À la fin du flux, reste sans effet ni erreur (C67).
    Step {
        epoch: u32,
    },
    /// Réservé (2.14, vitesse du son) : vitesse en millièmes (1000 = vitesse normale), de 250 à 4000.
    Rate {
        epoch: u32,
        rate_permille: u16,
    },
    /// Principal vers décodage (2.16) : demande de statistiques de décodage, répondue par [`Message::StatsReply`].
    Stats {
        epoch: u32,
    },
    /// Décodage vers principal (2.16, S.1/S.5) : réponse à [`Message::Stats`]. `video_bitrate_bps` et
    /// `audio_bitrate_bps` sont les débits en bits par seconde (`0` pour « inconnu », C75).
    StatsReply {
        epoch: u32,
        video_bitrate_bps: u32,
        audio_bitrate_bps: u32,
    },
    /// Audio vers principal (S.1) : annonce du tampon circulaire PCM f32 anonyme.
    AudioRingInit(AudioRingInit),
    /// Principal vers audio (P.2b) : bascule en cours de lecture vers la piste audio `track_id` du conteneur (jamais
    /// `0`). Le fils répond par `AudioTrackReply` ; un refus laisse la lecture inchangée.
    SelectAudioTrack {
        epoch: u32,
        track_id: u32,
    },
    /// Principal vers audio (P.2b), une seule fois par session, à la place de `Open` : ouvre directement la piste
    /// `track_id` du conteneur (jamais `0` ; `Open` ouvre la piste par défaut). Le fils ne décode donc jamais une
    /// piste par défaut illisible avant de pouvoir en choisir une autre.
    OpenAudio {
        epoch: u32,
        file_handle: u64,
        start_us: i64,
        track_id: u32,
    },
    /// Audio vers principal (P.2b) : issue d'un `SelectAudioTrack`. `code` vide : la piste joue désormais, au format
    /// annoncé (le principal l'adopte) ; sinon refus typé, format à 0, lecture inchangée, fils vivant.
    AudioTrackReply {
        epoch: u32,
        track_id: u32,
        code: Option<ErrorCode>,
        sample_rate: u32,
        channels: u8,
    },
    /// Audio vers principal (S.1) : un bloc PCM f32 est disponible dans le tampon circulaire partagé.
    AudioBlockReady {
        epoch: u32,
        offset_bytes: u32,
        frames: u32,
        pts_us: i64,
    },
    /// Principal vers audio (S.1) : le bloc PCM a été consommé et sa plage peut être réutilisée.
    AudioBlockRelease {
        epoch: u32,
        offset_bytes: u32,
        frames: u32,
    },
    /// Analyse de sous-titres vers principal (T.2a) : un lot de cues déjà assainies par l'analyseur. `last` marque le
    /// dernier lot de la session ; le principal revalide tout (`subtitle::revalidate_cues`).
    SubtitleCues {
        last: bool,
        cues: Vec<SubtitleCue>,
    },
}

impl Message {
    pub fn kind(&self) -> Kind {
        match self {
            Message::Hello { .. } => Kind::Hello,
            Message::Open { .. } => Kind::Open,
            Message::Probe(_) => Kind::Probe,
            Message::PoolInit(_) => Kind::PoolInit,
            Message::FrameReady { .. } => Kind::FrameReady,
            Message::FrameRelease { .. } => Kind::FrameRelease,
            Message::Eos { .. } => Kind::Eos,
            Message::Error { .. } => Kind::Error,
            Message::Seek { .. } => Kind::Seek,
            Message::Step { .. } => Kind::Step,
            Message::Rate { .. } => Kind::Rate,
            Message::Stats { .. } => Kind::Stats,
            Message::StatsReply { .. } => Kind::StatsReply,
            Message::AudioRingInit(_) => Kind::AudioRingInit,
            Message::SelectAudioTrack { .. } => Kind::SelectAudioTrack,
            Message::OpenAudio { .. } => Kind::OpenAudio,
            Message::AudioTrackReply { .. } => Kind::AudioTrackReply,
            Message::AudioBlockReady { .. } => Kind::AudioBlockReady,
            Message::AudioBlockRelease { .. } => Kind::AudioBlockRelease,
            Message::SubtitleCues { .. } => Kind::SubtitleCues,
        }
    }

    /// Vérifie les bornes de chaque champ. Appelée à l'encodage, au décodage et par l'automate.
    pub fn validate(&self) -> Result<(), IpcError> {
        match self {
            Message::Hello { .. }
            | Message::Eos { .. }
            | Message::Error { .. }
            | Message::Step { .. }
            | Message::Stats { .. }
            | Message::StatsReply { .. } => Ok(()),
            Message::Open { file_handle, start_us, .. } => {
                check(is_handle(*file_handle), "file_handle")?;
                check((0..=MAX_POSITION_US).contains(start_us), "start_us")
            }
            Message::Seek { target_us, .. } => check((0..=MAX_POSITION_US).contains(target_us), "target_us"),
            Message::Rate { rate_permille, .. } => {
                check((MIN_RATE_PERMILLE..=MAX_RATE_PERMILLE).contains(rate_permille), "rate")
            }
            Message::Probe(p) => validate_probe(p),
            Message::SubtitleCues { last, cues } => validate_cues(*last, cues),
            Message::PoolInit(p) => validate_pool(p),
            Message::FrameReady { slot, fence_val, pts_us, .. } => {
                check((*slot as usize) < MAX_POOL_SLOTS, "slot")?;
                check(*fence_val != 0, "fence_val")?;
                check((-MAX_POSITION_US..=MAX_POSITION_US).contains(pts_us), "pts_us")
            }
            Message::FrameRelease { slot, fence_val, .. } => {
                check((*slot as usize) < MAX_POOL_SLOTS, "slot")?;
                check(*fence_val != 0, "fence_val")
            }
            Message::AudioRingInit(r) => validate_audio_ring(r),
            Message::SelectAudioTrack { track_id, .. } => check(*track_id != 0, "track_id"),
            Message::OpenAudio { file_handle, start_us, track_id, .. } => {
                check(is_handle(*file_handle), "file_handle")?;
                check((0..=MAX_POSITION_US).contains(start_us), "start_us")?;
                check(*track_id != 0, "track_id")
            }
            Message::AudioTrackReply { track_id, code, sample_rate, channels, .. } => {
                check(*track_id != 0, "track_id")?;
                match code {
                    None => {
                        check((MIN_AUDIO_SAMPLE_RATE..=MAX_AUDIO_SAMPLE_RATE).contains(sample_rate), "sample_rate")?;
                        check((1..=MAX_AUDIO_CHANNELS).contains(channels), "channels")
                    }
                    Some(_) => check(*sample_rate == 0 && *channels == 0, "format"),
                }
            }
            Message::AudioBlockReady { offset_bytes, frames, pts_us, .. } => {
                check(*offset_bytes < MAX_AUDIO_RING_BYTES && offset_bytes.is_multiple_of(4), "offset_bytes")?;
                check((1..=MAX_AUDIO_BLOCK_FRAMES).contains(frames), "frames")?;
                check((-MAX_POSITION_US..=MAX_POSITION_US).contains(pts_us), "pts_us")
            }
            Message::AudioBlockRelease { offset_bytes, frames, .. } => {
                check(*offset_bytes < MAX_AUDIO_RING_BYTES && offset_bytes.is_multiple_of(4), "offset_bytes")?;
                check((1..=MAX_AUDIO_BLOCK_FRAMES).contains(frames), "frames")
            }
        }
    }
}

/// Remet à `0` (inconnu) tout identifiant de piste non nul porté par plusieurs pistes (fichier abîmé ou hostile) : la
/// sonde reste valide, aucune de ces pistes n'est désignable.
pub fn forget_duplicate_track_ids(tracks: &mut [TrackInfo]) {
    let ids: Vec<u32> = tracks.iter().map(|t| t.track_id).collect();
    for track in tracks.iter_mut() {
        if track.track_id != 0 && ids.iter().filter(|&&id| id == track.track_id).count() > 1 {
            track.track_id = 0;
        }
    }
}

/// Bornes de forme d'un lot de cues. Le contenu du texte n'est pas jugé ici (le principal le revalide) : seules les
/// tailles le sont, avant toute réservation par le décodeur.
fn validate_cues(last: bool, cues: &[SubtitleCue]) -> Result<(), IpcError> {
    check(cues.len() <= MAX_CUES_PER_FRAME, "cues")?;
    // Un lot vide n'a de sens que comme fin d'une session sans cue : sinon il ne servirait qu'à faire durer la session.
    check(last || !cues.is_empty(), "cues")?;
    for cue in cues {
        check(cue.lines.len() <= MAX_CUE_LINES, "cue_lines")?;
        check(cue.lines.iter().map(|line| line.spans.len()).sum::<usize>() <= MAX_CUE_SPANS, "cue_spans")?;
        let mut bytes = 0usize;
        for span in cue.lines.iter().flat_map(|line| &line.spans) {
            check(!span.text.is_empty() && span.text.len() <= MAX_CUE_TEXT_BYTES, "cue_text")?;
            bytes += span.text.len();
        }
        check(bytes <= MAX_CUE_TEXT_BYTES, "cue_text")?;
    }
    Ok(())
}

fn validate_probe(p: &ProbeInfo) -> Result<(), IpcError> {
    check(p.duration_ms <= MAX_DURATION_MS, "duration_ms")?;
    if let Some(video) = &p.video {
        check((1..=MAX_DIMENSION).contains(&video.width), "width")?;
        check((1..=MAX_DIMENSION).contains(&video.height), "height")?;
        check(video.sar.is_none_or(|sar| sar.is_valid()), "sar")?;
    }
    check(p.tracks.len() <= usize::from(MAX_TRACKS), "tracks")?;
    // Un identifiant de piste désigne une seule piste : un doublon non nul rendrait la sélection ambiguë.
    for (i, t) in p.tracks.iter().enumerate() {
        check(t.track_id == 0 || p.tracks[..i].iter().all(|other| other.track_id != t.track_id), "track_id")?;
    }
    for t in &p.tracks {
        check(t.language.is_none_or(is_language), "language")?;
        check(t.channels <= MAX_AUDIO_CHANNELS, "channels")?;
        check(
            t.sample_rate == 0 || (MIN_AUDIO_SAMPLE_RATE..=MAX_AUDIO_SAMPLE_RATE).contains(&t.sample_rate),
            "sample_rate",
        )?;
    }
    check(p.chapters.len() <= MAX_CHAPTERS, "chapters")?;
    // Les titres sont valides par construction (`Title`) ; l'ordre et la position des chapitres ne le sont pas.
    check(p.chapters.windows(2).all(|pair| pair[0].start_ms <= pair[1].start_ms), "chapters")?;
    check(p.chapters.iter().all(|c| c.start_ms <= MAX_DURATION_MS), "chapters")
}

/// Trois lettres minuscules ASCII (ISO 639-2).
fn is_language(code: [u8; 3]) -> bool {
    code.iter().all(u8::is_ascii_lowercase)
}

fn validate_pool(p: &PoolInit) -> Result<(), IpcError> {
    check(p.pixel_format != PixelFormat::Unknown, "pixel_format")?;
    check(p.sar.is_none_or(|sar| sar.is_valid()), "sar")?;
    check((1..=MAX_DIMENSION).contains(&p.width), "width")?;
    check((1..=MAX_DIMENSION).contains(&p.height), "height")?;
    check((1..=MAX_POOL_SLOTS).contains(&p.handles.len()), "handles")?;
    check(p.handles.iter().all(|h| is_handle(*h)), "handles")?;
    check(is_handle(p.fence), "fence")?;
    // Toutes les poignées sont distinctes (au plus 17 : comparaison directe, sans allocation).
    for (i, a) in p.handles.iter().enumerate() {
        check(!p.handles[i + 1..].contains(a), "handles")?;
    }
    check(!p.handles.contains(&p.fence), "fence")?;
    check(is_decoder_name(&p.decoder), "decoder")
}

fn validate_audio_ring(r: &AudioRingInit) -> Result<(), IpcError> {
    check(is_handle(r.handle), "handle")?;
    check(
        (1..=MAX_AUDIO_RING_BYTES).contains(&r.capacity_bytes) && r.capacity_bytes.is_multiple_of(4),
        "capacity_bytes",
    )?;
    check((MIN_AUDIO_SAMPLE_RATE..=MAX_AUDIO_SAMPLE_RATE).contains(&r.sample_rate), "sample_rate")?;
    check((1..=MAX_AUDIO_CHANNELS).contains(&r.channels), "channels")?;
    check(is_decoder_name(&r.decoder), "decoder")
}

fn check(ok: bool, field: &'static str) -> Result<(), IpcError> {
    if ok { Ok(()) } else { Err(IpcError::InvalidField(field)) }
}

/// Une poignée Windows tient sur 32 bits significatifs, que le fils étend par zéro (jamais par signe).
/// 0 est invalide, et `u32::MAX` aussi : c'est INVALID_HANDLE_VALUE (-1) tronqué à 32 bits.
fn is_handle(value: u64) -> bool {
    (1..u32::MAX as u64).contains(&value)
}

/// Lettres, chiffres, espace et `. _ - ( ) +` : aucun séparateur de chemin (`\`, `/`, `:`), aucun contrôle.
pub(crate) fn is_decoder_name(name: &str) -> bool {
    (1..=MAX_DECODER_NAME).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'.' | b'_' | b'-' | b'(' | b')' | b'+'))
}
