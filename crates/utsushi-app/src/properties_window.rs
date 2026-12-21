//! Fenetre Proprietes (lot T2) : construction depuis [`ProbeInfo`] existant (sans re-sonder),
//! copie en texte brut via l'API Win32 du presse-papiers, et fenetre Slint **possedee** (`WS_POPUP`)
//! restant au-dessus de la video fille DX12, y compris en plein ecran.
//!
//! Sur le modele de `menu_window.rs` : creee sans activation via [`factory::create`], posee et montree
//! par Win32 (`ShowWindow`, jamais `hide()` de Slint pour la masquer), jetee si sa creation echoue.
#![allow(unsafe_code)]

use std::cell::Cell;
use std::rc::Rc;

use slint::ComponentHandle;
use slint::winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent};
use utsushi_ipc::{Codec, Container, ProbeInfo, TrackKind};
use utsushi_ui::Language;
use utsushi_ui::properties::{
    FileProperties, MAX_TITLE_CHARS, PropertiesChapter, PropertiesTrack, TrackCategory, UNKNOWN_VALUE, file_name_only,
    format_channels, format_codec_label, format_duration_ms, format_file_size, format_language_code, format_resolution,
    format_sample_rate, sanitize_plain_text,
};
use utsushi_ui::theme::Theme;
use utsushi_ui::{PropertiesWindow, PropertyChapterRow, PropertyTrackRow, apply_theme_to_properties};
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::UI::WindowsAndMessaging::{IsWindow, SW_HIDE, SW_SHOWNOACTIVATE, SetForegroundWindow, ShowWindow};

use crate::app::hwnd_of;
use crate::factory::{self, Rect, WindowError, WindowSpec};
use crate::menu_window::{Anchor, place_in, work_area_near};
use crate::osd::fit;

/// Libelle court d'un conteneur pour l'affichage et la copie.
pub fn container_label(container: Container) -> &'static str {
    match container {
        Container::Unknown => UNKNOWN_VALUE,
        Container::Mp4 => "MP4",
        Container::Mov => "MOV",
        Container::Mkv => "MKV",
        Container::WebM => "WebM",
        Container::Ogg => "Ogg",
        Container::Wav => "WAV",
        Container::Flac => "FLAC",
        Container::Mp3 => "MP3",
        Container::Avi => "AVI",
        Container::MpegTs => "MPEG-TS",
    }
}

/// Libelle court d'un codec pour l'affichage et la copie.
pub fn codec_label(codec: Codec) -> &'static str {
    match codec {
        Codec::Unknown => UNKNOWN_VALUE,
        Codec::H264 => "H.264",
        Codec::Hevc => "HEVC",
        Codec::Av1 => "AV1",
        Codec::Vp9 => "VP9",
        Codec::Vp8 => "VP8",
        Codec::Mpeg2 => "MPEG-2",
        Codec::Aac => "AAC",
        Codec::Flac => "FLAC",
        Codec::Vorbis => "Vorbis",
        Codec::Opus => "Opus",
        Codec::Mp3 => "MP3",
        Codec::Pcm => "PCM",
        Codec::Alac => "ALAC",
        Codec::Ac3 => "AC-3",
        Codec::Eac3 => "E-AC-3",
        Codec::Srt => "SRT",
        Codec::Ass => "ASS",
        Codec::WebVtt => "WebVTT",
        Codec::Tx3g => "tx3g",
        Codec::Pgs => "PGS",
        Codec::VobSub => "VobSub",
        Codec::Mpeg4Part2 => "MPEG-4 Part 2",
    }
}

fn track_category(kind: TrackKind) -> TrackCategory {
    match kind {
        TrackKind::Video => TrackCategory::Video,
        TrackKind::Audio => TrackCategory::Audio,
        TrackKind::Subtitle => TrackCategory::Subtitle,
        TrackKind::Other => TrackCategory::Other,
    }
}

/// Construit [`FileProperties`] depuis un [`ProbeInfo`] existant, sans re-sonder le fichier.
/// `raw_path` ne sort jamais de cette fonction : seul le nom du fichier assaini est conserve.
pub fn from_probe(
    raw_path: Option<&str>,
    file_size: Option<u64>,
    info: &ProbeInfo,
    language: Language,
) -> FileProperties {
    let file_name = raw_path.map(file_name_only).unwrap_or_else(|| UNKNOWN_VALUE.to_owned());
    let (video_codec, video_resolution) = match &info.video {
        Some(video) => (format_codec_label(codec_label(video.codec)), format_resolution(video.width, video.height)),
        None => (UNKNOWN_VALUE.to_owned(), UNKNOWN_VALUE.to_owned()),
    };
    let tracks = info
        .tracks
        .iter()
        .map(|track| PropertiesTrack {
            category: track_category(track.kind),
            codec: format_codec_label(codec_label(track.codec)),
            language: format_language_code(track.language),
            title: sanitize_plain_text(track.title.as_str(), MAX_TITLE_CHARS),
            channels: format_channels(track.channels),
            sample_rate: format_sample_rate(track.sample_rate),
            is_default: track.default,
        })
        .collect();
    let chapters = info
        .chapters
        .iter()
        .map(|chapter| PropertiesChapter {
            time: format_duration_ms(chapter.start_ms),
            title: sanitize_plain_text(chapter.title.as_str(), MAX_TITLE_CHARS),
        })
        .collect();
    FileProperties {
        file_name,
        file_size: format_file_size(file_size, language),
        container: container_label(info.container).to_owned(),
        duration: format_duration_ms(info.duration_ms),
        video_codec,
        video_resolution,
        tracks,
        chapters,
    }
}

/// Erreur de copie dans le presse-papiers Windows (aucune donnee personnelle ni contenu du texte).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardError {
    OpenFailed,
    EmptyFailed,
    AllocFailed,
    LockFailed,
    SetFailed,
}

/// Format Windows `CF_UNICODETEXT` (texte UTF-16LE termine par NUL).
const CF_UNICODETEXT: u32 = 13;

/// Copie `text` en texte brut UTF-16 dans le presse-papiers Windows, sans nouvelle dependance.
pub fn copy_text_to_clipboard(owner: HWND, text: &str) -> Result<(), ClipboardError> {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0);
    let byte_len = wide.len().saturating_mul(size_of::<u16>());

    // SAFETY : `owner` est une fenetre valide ou nulle (acceptee par Win32).
    if unsafe { OpenClipboard(Some(owner)) }.is_err() {
        return Err(ClipboardError::OpenFailed);
    }
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            // SAFETY : le presse-papiers a ete ouvert avec succes juste avant.
            let _ = unsafe { CloseClipboard() };
        }
    }
    let _guard = Guard;

    // SAFETY : presse-papiers ouvert par ce fil.
    if unsafe { EmptyClipboard() }.is_err() {
        return Err(ClipboardError::EmptyFailed);
    }

    // SAFETY : allocation de `byte_len` octets mobiles pour le presse-papiers.
    let mem: HGLOBAL = unsafe { GlobalAlloc(GMEM_MOVEABLE, byte_len) }.map_err(|_| ClipboardError::AllocFailed)?;
    // SAFETY : verrouillage du bloc memoire tout juste alloue.
    let ptr = unsafe { GlobalLock(mem) };
    if ptr.is_null() {
        // SAFETY : `SetClipboardData` n'a pas pris possession de `mem`.
        let _ = unsafe { GlobalFree(Some(mem)) };
        return Err(ClipboardError::LockFailed);
    }
    // SAFETY : `ptr` est valide pour `byte_len` octets et ne chevauche pas `wide`.
    unsafe {
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr.cast::<u16>(), wide.len());
        let _ = GlobalUnlock(mem);
    }

    // SAFETY : presse-papiers ouvert ; en cas de succes, Windows devient proprietaire de `mem`.
    if unsafe { SetClipboardData(CF_UNICODETEXT, Some(HANDLE(mem.0))) }.is_err() {
        // SAFETY : `SetClipboardData` a echoue, nous liberons donc `mem`.
        let _ = unsafe { GlobalFree(Some(mem)) };
        return Err(ClipboardError::SetFailed);
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Wanted {
    rect: Rect,
    visible: bool,
}

/// Fenetre Slint possedee affichant les proprietes d'un fichier au-dessus de la video DX12.
pub struct PropertiesPopup {
    window: PropertiesWindow,
    wanted: Rc<Cell<Wanted>>,
    applied: Cell<Option<bool>>,
}

impl PropertiesPopup {
    pub fn create(owner: HWND, theme: &Theme) -> Result<PropertiesPopup, WindowError> {
        // SAFETY : `IsWindow` accepte n'importe quelle valeur de poignee.
        if !unsafe { IsWindow(Some(owner)) }.as_bool() {
            return Err(WindowError::Create("fenetre proprietaire introuvable".into()));
        }
        let rect = (0, 0, 16, 16);
        let spec = WindowSpec { owner: Some(owner.0 as isize), rect: Some(rect), transparent: false };
        let window = factory::create(spec, PropertiesWindow::new)?;
        apply_theme_to_properties(&window, theme);
        window.show().map_err(|error| WindowError::Create(error.to_string()))?;
        let wanted = Rc::new(Cell::new(Wanted { rect, visible: false }));
        window.window().on_winit_window_event({
            let wanted = Rc::clone(&wanted);
            move |window, event| {
                if let WindowEvent::Resized(_) = event
                    && let Some(hwnd) = hwnd_of(window)
                {
                    fit(hwnd, wanted.get().rect);
                }
                EventResult::Propagate
            }
        });
        Ok(PropertiesPopup { window, wanted, applied: Cell::new(None) })
    }

    pub fn window(&self) -> &PropertiesWindow {
        &self.window
    }

    pub fn hwnd(&self) -> Option<HWND> {
        hwnd_of(self.window.window())
    }

    pub fn has_failed(&self) -> bool {
        self.hwnd().is_none()
    }

    pub fn set_theme(&self, theme: &Theme) {
        apply_theme_to_properties(&self.window, theme);
    }

    /// Met a jour le contenu affiche (`None` affiche « Aucun fichier ouvert » sans plantage).
    pub fn set_content(&self, props: Option<&FileProperties>) {
        self.window.set_copy_state(0);
        let Some(props) = props else {
            self.window.set_has_file(false);
            self.window.set_file_name("".into());
            self.window.set_file_size("".into());
            self.window.set_container("".into());
            self.window.set_duration("".into());
            self.window.set_video_codec("".into());
            self.window.set_video_resolution("".into());
            self.window.set_tracks(slint::ModelRc::new(slint::VecModel::from(Vec::new())));
            self.window.set_chapters(slint::ModelRc::new(slint::VecModel::from(Vec::new())));
            return;
        };
        self.window.set_has_file(true);
        self.window.set_file_name(props.file_name.as_str().into());
        self.window.set_file_size(props.file_size.as_str().into());
        self.window.set_container(props.container.as_str().into());
        self.window.set_duration(props.duration.as_str().into());
        self.window.set_video_codec(props.video_codec.as_str().into());
        self.window.set_video_resolution(props.video_resolution.as_str().into());

        let tracks: Vec<PropertyTrackRow> = props
            .tracks
            .iter()
            .map(|track| PropertyTrackRow {
                category: track.category.id().into(),
                codec: track.codec.as_str().into(),
                language: track.language.as_str().into(),
                title: track.title.as_str().into(),
                channels: track.channels.as_str().into(),
                sample_rate: track.sample_rate.as_str().into(),
                is_default: track.is_default,
            })
            .collect();
        self.window.set_tracks(slint::ModelRc::new(slint::VecModel::from(tracks)));

        let chapters: Vec<PropertyChapterRow> = props
            .chapters
            .iter()
            .map(|chapter| PropertyChapterRow {
                time: chapter.time.as_str().into(),
                title: chapter.title.as_str().into(),
            })
            .collect();
        self.window.set_chapters(slint::ModelRc::new(slint::VecModel::from(chapters)));
    }

    pub fn set_copy_state(&self, state: i32) {
        self.window.set_copy_state(state);
    }

    pub fn physical_size(&self, scale: f32) -> (u32, u32) {
        let to_physical = |logical: f32| (logical * scale).ceil().max(1.0) as u32;
        (to_physical(self.window.get_content_width()), to_physical(self.window.get_content_height()))
    }

    /// Place et affiche la fenetre centree sur `owner_rect`, bornee a la zone de travail de l'ecran.
    pub fn show_centered(&self, owner_rect: Rect, scale: f32) -> bool {
        let size = self.physical_size(scale);
        let center_x = owner_rect.0.saturating_add(i32::try_from(owner_rect.2 / 2).unwrap_or(0));
        let center_y = owner_rect.1.saturating_add(i32::try_from(owner_rect.3 / 2).unwrap_or(0));
        let work = work_area_near(owner_rect).unwrap_or((
            owner_rect.0,
            owner_rect.1,
            owner_rect.0.saturating_add(i32::try_from(owner_rect.2).unwrap_or(i32::MAX)),
            owner_rect.1.saturating_add(i32::try_from(owner_rect.3).unwrap_or(i32::MAX)),
        ));
        let (x, y) = place_in(work, size, Anchor::Center(center_x, center_y));
        self.wanted.set(Wanted { rect: (x, y, size.0, size.1), visible: true });
        self.settle()
    }

    pub fn settle(&self) -> bool {
        let Some(hwnd) = self.hwnd() else { return false };
        let wanted = self.wanted.get();
        fit(hwnd, wanted.rect);
        if self.applied.get() != Some(wanted.visible) {
            // SAFETY : fenetre possedee vivante de ce processus.
            let _ = unsafe { ShowWindow(hwnd, if wanted.visible { SW_SHOWNOACTIVATE } else { SW_HIDE }) };
        }
        self.applied.set(Some(wanted.visible));
        true
    }

    pub fn take_foreground(&self) {
        if let Some(hwnd) = self.hwnd() {
            // SAFETY : fenetre possedee vivante ; geste explicite de l'utilisateur dans ce processus.
            let _ = unsafe { SetForegroundWindow(hwnd) };
            self.window.invoke_take_focus();
        }
    }

    pub fn hide(&self) {
        let wanted = self.wanted.get();
        self.wanted.set(Wanted { rect: wanted.rect, visible: false });
        self.settle();
    }

    pub fn is_visible_wanted(&self) -> bool {
        self.wanted.get().visible
    }
}

impl Drop for PropertiesPopup {
    fn drop(&mut self) {
        let _ = self.window.hide();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use utsushi_ipc::{ChapterInfo, Rotation, Title, TrackInfo, VideoInfo};

    fn sample_probe(with_video: bool) -> ProbeInfo {
        ProbeInfo {
            container: Container::Mkv,
            duration_ms: 125_000,
            video: with_video.then_some(VideoInfo {
                width: 1920,
                height: 1080,
                codec: Codec::Hevc,
                pixel_format: utsushi_ipc::PixelFormat::Nv12,
                sar: None,
                rotation: Rotation::Deg0,
            }),
            tracks: vec![
                TrackInfo {
                    kind: TrackKind::Audio,
                    language: Some(*b"fra"),
                    title: Title::sanitized("Piste\u{202E}Audio"),
                    codec: Codec::Flac,
                    channels: 2,
                    sample_rate: 48_000,
                    default: true,
                    track_id: 1,
                    forced: false,
                    hearing_impaired: false,
                },
                TrackInfo {
                    kind: TrackKind::Subtitle,
                    language: None,
                    title: Title::sanitized("ST\0Test"),
                    codec: Codec::Unknown,
                    channels: 0,
                    sample_rate: 0,
                    default: false,
                    track_id: 2,
                    forced: false,
                    hearing_impaired: false,
                },
            ],
            chapters: vec![ChapterInfo { start_ms: 30_000, title: Title::sanitized("Chapitre\u{2066}Un") }],
        }
    }

    #[test]
    fn given_a_probe_with_video_and_tracks_when_converted_then_fields_are_sanitized_and_pathless() {
        let info = sample_probe(true);
        let props = from_probe(Some(r"C:\Users\Alice\Videos\demo.mkv"), Some(4_096), &info, Language::French);
        assert_eq!(props.file_name, "demo.mkv");
        assert_eq!(props.file_size, "4,0 Ko");
        assert_eq!(props.container, "MKV");
        assert_eq!(props.duration, "02:05");
        assert_eq!(props.video_codec, "HEVC");
        assert_eq!(props.video_resolution, "1920 x 1080");
        assert_eq!(props.tracks.len(), 2);
        assert_eq!(props.tracks[0].channels, "2");
        assert_eq!(props.tracks[0].sample_rate, "48 kHz");
        assert_eq!(props.tracks[0].language, "fra");
        assert_eq!(props.tracks[0].title, "PisteAudio");
        assert_eq!(props.tracks[1].channels, "-");
        assert_eq!(props.tracks[1].sample_rate, "-");
        assert_eq!(props.tracks[1].language, "-");
        assert_eq!(props.chapters.len(), 1);
        assert_eq!(props.chapters[0].time, "00:30");
        assert_eq!(props.chapters[0].title, "ChapitreUn");
    }

    #[test]
    fn given_an_audio_only_probe_when_converted_then_video_fields_are_dashes_without_panic() {
        let info = sample_probe(false);
        let props = from_probe(None, None, &info, Language::English);
        assert_eq!(props.file_name, "-");
        assert_eq!(props.file_size, "-");
        assert_eq!(props.video_codec, "-");
        assert_eq!(props.video_resolution, "-");
    }

    #[test]
    fn given_hevc_video_and_unknown_subtitle_tracks_when_converted_then_codecs_are_hevc_and_dash() {
        let mut info = sample_probe(true);
        info.tracks.push(TrackInfo {
            kind: TrackKind::Video,
            language: None,
            title: Title::default(),
            codec: Codec::Hevc,
            channels: 0,
            sample_rate: 0,
            default: true,
            track_id: 3,
            forced: false,
            hearing_impaired: false,
        });
        info.tracks.push(TrackInfo {
            kind: TrackKind::Subtitle,
            language: Some(*b"fra"),
            title: Title::default(),
            codec: Codec::Unknown,
            channels: 0,
            sample_rate: 0,
            default: false,
            track_id: 4,
            forced: false,
            hearing_impaired: false,
        });
        let props = from_probe(Some("film.mkv"), Some(1_024), &info, Language::French);
        assert_eq!(props.tracks[0].codec, "FLAC");
        assert_eq!(props.tracks[1].codec, "-");
        assert_eq!(props.tracks[2].codec, "HEVC");
        assert_eq!(props.tracks[3].codec, "-");
        let text = props.format_clipboard_text(Language::French);
        assert!(text.contains("codec=HEVC"));
        assert!(text.contains("codec=-"));
    }
}
