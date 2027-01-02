//! Ce que les fenêtres montrent, commun à Windows et macOS : le modèle, les propriétés et les raccourcis recopiés dans les
//! propriétés Slint. Aucune décision ni aucun appel au système ici.

use slint::{ComponentHandle as _, Model as _, ModelRc, SharedString, VecModel};
use utsushi_ipc::{Codec, Container, ProbeInfo, TrackKind};
use utsushi_ui::properties::{
    FileProperties, MAX_TITLE_CHARS, PropertiesChapter, PropertiesTrack, TrackCategory, UNKNOWN_VALUE, file_name_only,
    format_channels, format_codec_label, format_duration_ms, format_file_size, format_language_code, format_resolution,
    format_sample_rate, sanitize_plain_text,
};
use utsushi_ui::shortcuts::{ShortcutEntry, ShortcutGroup};
use utsushi_ui::{
    BarWindow, ChapterRow, Language, MainWindow, Model, PlaylistRow, PropertiesWindow, PropertyChapterRow,
    PropertyTrackRow, Screen, ShortcutRow, ShortcutsWindow, format_time,
};

pub(crate) fn seconds(us: i64) -> f32 {
    (us.max(0) as f64 / 1_000_000.0) as f32
}

/// Évite de reconstruire un `VecModel` Slint (jusqu'à 128 repères) à chaque rafraîchissement pendant la lecture.
fn set_chapter_markers_if_changed(current: &ModelRc<f32>, next: Vec<f32>, apply: impl FnOnce(ModelRc<f32>)) {
    let unchanged = current.row_count() == next.len()
        && next.iter().enumerate().all(|(i, v)| current.row_data(i).is_some_and(|cur| (cur - v).abs() < 1e-6));
    if !unchanged {
        apply(ModelRc::new(VecModel::from(next)));
    }
}

/// Raccourcis affichés dans le pied d'aide du panneau des chapitres, lus dans la table (Windows ou macOS).
pub fn chapters_footer_shortcuts(table: &utsushi_ui::actions::ActionTable, macos: bool) -> (String, String, String) {
    let pick = |action: utsushi_ui::actions::ActionId| -> String {
        if macos {
            utsushi_ui::actions::MacShortcut::of(table, action).map(|s| s.to_string()).unwrap_or_default()
        } else {
            table.inputs_of(action).first().map(ToString::to_string).unwrap_or_default()
        }
    };
    (
        pick(utsushi_ui::actions::ActionId::PreviousChapter),
        pick(utsushi_ui::actions::ActionId::NextChapter),
        pick(utsushi_ui::actions::ActionId::ToggleChapters),
    )
}

/// Synchronise les lignes du panneau des chapitres avec un cache porté par l'application (pas de `thread_local`).
/// Vide `chapter_rows` dès que la liste est fermée afin qu'aucun titre ne reste en mémoire de l'interface.
pub fn sync_chapter_rows(main: &MainWindow, model: &Model, cache: &mut Option<(u64, SharedString)>, macos: bool) {
    let chapters = model.chapters();
    if !model.chapters_open() || !model.has_video() || chapters.is_empty() {
        if main.get_chapter_rows().row_count() > 0 {
            main.set_chapter_rows(ModelRc::new(VecModel::from(Vec::new())));
        }
        *cache = None;
        return;
    }
    let (prev_key, next_key, toggle_key) = chapters_footer_shortcuts(model.table(), macos);
    main.set_chapters_prev_key(prev_key.into());
    main.set_chapters_next_key(next_key.into());
    main.set_chapters_toggle_key(toggle_key.into());
    let current_ch = model.current_chapter_index();
    let focused_ch = model.chapters_focused_index();
    let prefix = main.global::<utsushi_ui::view::Texts>().get_chapter_fallback();
    let current_rows = main.get_chapter_rows();
    let same_shape = current_rows.row_count() == chapters.len()
        && chapters.iter().enumerate().all(|(i, _)| {
            current_rows
                .row_data(i)
                .is_some_and(|r| r.is_current == (current_ch == Some(i)) && r.is_focused == (focused_ch == i))
        });
    let key = (model.chapters_gen(), prefix.clone());
    if !(same_shape && cache.as_ref() == Some(&key)) {
        let rows: Vec<ChapterRow> = chapters
            .iter()
            .enumerate()
            .map(|(i, ch)| ChapterRow {
                index: i32::try_from(i).unwrap_or(i32::MAX),
                number: i32::try_from(i + 1).unwrap_or(i32::MAX),
                title: utsushi_ui::temps::sanitize_chapter_title(&ch.title, i + 1, &prefix).into(),
                time: format_time(ch.start_us).into(),
                is_current: current_ch == Some(i),
                is_focused: focused_ch == i,
            })
            .collect();
        main.set_chapter_rows(ModelRc::new(VecModel::from(rows)));
        *cache = Some(key);
    }
}

/// Texte de la bulle de survol (heure + titre de chapitre nettoyé), partagé entre Windows et macOS.
pub fn chapter_bubble_label(main: &MainWindow, model: &Model, enabled: bool, seconds: f32) -> SharedString {
    let prefix = main.global::<utsushi_ui::view::Texts>().get_chapter_fallback();
    utsushi_ui::temps::seek_hover_label(seconds, model.chapters(), model.duration_us(), enabled, &prefix).into()
}

/// La fenêtre du lecteur d'après le modèle.
pub fn show_model(main: &MainWindow, model: &Model) {
    let (screen, error_kind) = match model.screen() {
        Screen::Empty => (0, ""),
        Screen::Opening => (1, ""),
        // Une erreur de 2.4 (dossier illisible) recouvre la vidéo ouverte sans la fermer.
        Screen::Video => model.error().map_or((2, ""), |error| (3, error.kind.id())),
        Screen::Error(error) => (3, error.kind.id()),
    };
    main.set_screen(screen);
    // Les textes sont traduits par l'interface (`ui/texts.slint`) : le programme ne donne que des identifiants.
    main.set_error_kind(error_kind.into());
    main.set_playing(model.is_playing());
    main.set_fullscreen(model.is_fullscreen());
    main.set_minimal(model.is_minimal());
    let (position, duration) = (model.position_us(), model.duration_us());
    main.set_position_seconds(seconds(position));
    main.set_duration_seconds(seconds(duration));
    main.set_position_text(format_time(position).into());
    // Le temps de droite : la durée, ou le temps restant « -mm:ss » (2.3, C80).
    let right_text = model.right_time_text();
    main.set_duration_text(right_text.as_str().into());
    main.set_remaining(model.remaining());
    main.set_rate(model.rate);
    main.set_requested_rate(model.requested_rate);
    main.set_volume(model.volume());
    main.set_muted(model.is_muted());
    main.set_goto_intro(model.goto_is_intro());
    main.set_goto_prefill(model.goto_prefill().into());
    main.set_goto_open(model.goto_open());
    main.set_goto_duration_text(format_time(duration).into());
    let goto_error = model.goto_error();
    main.set_goto_error_code(goto_error.map_or(0, |error| error.kind.code()));
    main.set_goto_error_input(goto_error.map_or("", |error| error.input.as_str()).into());
    main.set_status(model.status().code());
    // Boucles et action de fin (2.5) : les temps sont formats ici, l'interface les met en phrase.
    main.set_marker_a_seconds(model.marker_a_us().map_or(-1.0, seconds));
    main.set_marker_b_seconds(model.marker_b_us().map_or(-1.0, seconds));
    main.set_marker_a_text(format_time(model.marker_a_us().unwrap_or(0)).into());
    main.set_marker_b_text(format_time(model.marker_b_us().unwrap_or(0)).into());
    let marker_error = model.marker_error();
    main.set_marker_error_code(marker_error.map_or(0, |error| error.kind.code()));
    main.set_marker_error_b_text(format_time(marker_error.map_or(0, |error| error.b_us)).into());
    main.set_marker_error_ref_text(format_time(marker_error.map_or(0, |error| error.ref_us)).into());
    main.set_file_loop(model.file_loop());
    main.set_end_action(model.end_action().code());
    main.set_end_choice_open(model.end_choice_open());
    main.set_end_choice_index(i32::try_from(model.end_choice_index()).unwrap_or(0));
    main.set_prefs_open(model.preferences_open());
    let ratios = utsushi_ui::temps::chapter_marker_ratios(model.chapters(), duration);
    set_chapter_markers_if_changed(&main.get_chapter_markers(), ratios, |m| main.set_chapter_markers(m));
    let chapters = model.chapters();
    let has_chapters = model.has_video() && !chapters.is_empty();
    main.set_has_chapters(has_chapters);
    main.set_chapters_open(model.chapters_open());
    main.set_chapters_total(i32::try_from(chapters.len()).unwrap_or(i32::MAX));
    let focused_ch = model.chapters_focused_index();
    main.set_chapters_focused_number(if chapters.is_empty() {
        0
    } else {
        i32::try_from(focused_ch + 1).unwrap_or(i32::MAX)
    });
    show_playlist(main, model);
}

/// La barre du plein écran d'après le modèle.
pub fn show_model_in_bar(bar: &BarWindow, model: &Model) {
    bar.set_playing(model.is_playing());
    bar.set_position_seconds(seconds(model.position_us()));
    bar.set_duration_seconds(seconds(model.duration_us()));
    bar.set_position_text(format_time(model.position_us()).into());
    bar.set_duration_text(model.right_time_text().into());
    bar.set_volume(model.volume());
    bar.set_muted(model.is_muted());
    bar.set_marker_a(model.marker_a_us().map_or(-1.0, seconds));
    bar.set_marker_b(model.marker_b_us().map_or(-1.0, seconds));
    let ratios = utsushi_ui::temps::chapter_marker_ratios(model.chapters(), model.duration_us());
    set_chapter_markers_if_changed(&bar.get_chapter_markers(), ratios, |m| bar.set_chapter_markers(m));
    bar.set_has_chapters(model.has_video() && !model.chapters().is_empty());
    bar.set_chapters_open(model.chapters_open());
}

/// Indique si un clic souris sur la barre du plein ecran doit rendre aussitot le premier plan au lecteur :
/// oui si la barre a ete activee par la souris sans focus clavier interne (C37), non sinon.
pub fn should_return_focus_after_bar_click(controls_focused: bool, bar_has_foreground: bool) -> bool {
    !controls_focused && bar_has_foreground
}

fn show_playlist(main: &MainWindow, model: &Model) {
    let pl = model.playlist();
    main.set_playlist_open(pl.is_open());
    main.set_playlist_folder_name(pl.folder_name().into());
    main.set_playlist_total(i32::try_from(pl.len()).unwrap_or(i32::MAX));
    main.set_playlist_current(if pl.is_empty() {
        0
    } else {
        i32::try_from(pl.current_index() + 1).unwrap_or(i32::MAX)
    });
    main.set_playlist_focused_number(if pl.is_empty() {
        0
    } else {
        i32::try_from(pl.focused_index() + 1).unwrap_or(i32::MAX)
    });
    main.set_playlist_ignored(i32::try_from(pl.ignored_count()).unwrap_or(i32::MAX));
    main.set_playlist_truncated(pl.is_truncated());
    main.set_playlist_stopped_failures(pl.stopped_after_failures());
    main.set_playlist_shuffle(pl.is_shuffled());
    main.set_playlist_shuffle_position(
        pl.shuffle_position().map_or(0, |pos| i32::try_from(pos + 1).unwrap_or(i32::MAX)),
    );
    if pl.is_open() {
        let window = pl.window();
        main.set_playlist_hidden_before(i32::try_from(window.hidden_before).unwrap_or(i32::MAX));
        main.set_playlist_hidden_after(i32::try_from(window.hidden_after).unwrap_or(i32::MAX));
        let rows: Vec<PlaylistRow> = window
            .rows
            .into_iter()
            .map(|row| PlaylistRow {
                index: i32::try_from(row.index).unwrap_or(0),
                number: row.number,
                name: row.name.into(),
                is_current: row.is_current,
                is_focused: row.is_focused,
                unreadable: row.unreadable,
            })
            .collect();
        main.set_playlist_rows(ModelRc::new(VecModel::from(rows)));
    } else {
        main.set_playlist_hidden_before(0);
        main.set_playlist_hidden_after(0);
        main.set_playlist_rows(ModelRc::new(VecModel::<PlaylistRow>::default()));
    }
}

/// Met a jour le contenu affiche (`None` affiche « Aucun fichier ouvert » sans plantage).
pub fn show_properties(window: &PropertiesWindow, props: Option<&FileProperties>) {
    window.set_copy_state(0);
    let Some(props) = props else {
        window.set_has_file(false);
        window.set_file_name("".into());
        window.set_file_size("".into());
        window.set_container("".into());
        window.set_duration("".into());
        window.set_video_codec("".into());
        window.set_video_resolution("".into());
        window.set_tracks(ModelRc::new(VecModel::from(Vec::new())));
        window.set_chapters(ModelRc::new(VecModel::from(Vec::new())));
        return;
    };
    window.set_has_file(true);
    window.set_file_name(props.file_name.as_str().into());
    window.set_file_size(props.file_size.as_str().into());
    window.set_container(props.container.as_str().into());
    window.set_duration(props.duration.as_str().into());
    window.set_video_codec(props.video_codec.as_str().into());
    window.set_video_resolution(props.video_resolution.as_str().into());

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
    window.set_tracks(ModelRc::new(VecModel::from(tracks)));

    let chapters: Vec<PropertyChapterRow> = props
        .chapters
        .iter()
        .map(|chapter| PropertyChapterRow { time: chapter.time.as_str().into(), title: chapter.title.as_str().into() })
        .collect();
    window.set_chapters(ModelRc::new(VecModel::from(chapters)));
}

/// Une ligne par raccourci, précédée du titre de son groupe.
pub fn show_shortcuts(window: &ShortcutsWindow, entries: Vec<ShortcutEntry>) {
    let mut rows = Vec::with_capacity(entries.len() + ShortcutGroup::ALL.len());
    let mut last_group: Option<ShortcutGroup> = None;
    for entry in entries {
        if last_group != Some(entry.group) {
            last_group = Some(entry.group);
            rows.push(ShortcutRow {
                is_header: true,
                group: entry.group.id().into(),
                action: SharedString::default(),
                keys: SharedString::default(),
            });
        }
        rows.push(ShortcutRow {
            is_header: false,
            group: entry.group.id().into(),
            action: entry.action.name().into(),
            keys: entry.keys.into(),
        });
    }
    window.set_rows(ModelRc::new(VecModel::from(rows)));
}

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

    #[test]
    fn given_same_chapter_markers_when_refreshed_twice_then_model_is_not_rebuilt() {
        let current = ModelRc::new(VecModel::from(vec![0.0_f32, 0.25, 0.5]));
        let mut calls = 0;
        set_chapter_markers_if_changed(&current, vec![0.0, 0.25, 0.5], |_| calls += 1);
        assert_eq!(calls, 0);

        set_chapter_markers_if_changed(&current, vec![0.0, 0.3], |_| calls += 1);
        assert_eq!(calls, 1);
    }

    #[test]
    fn given_default_and_macos_tables_when_formatting_chapters_footer_then_shortcuts_match_platform() {
        let win = utsushi_ui::actions::ActionTable::standard().expect("standard");
        let (prev_w, next_w, toggle_w) = chapters_footer_shortcuts(&win, false);
        assert!(!prev_w.is_empty() && !next_w.is_empty());
        assert_eq!(toggle_w, "Ctrl+Maj+C");

        let mac = utsushi_ui::actions::ActionTable::new(&utsushi_ui::actions::MACOS_BINDINGS).expect("macOS");
        let (prev_m, next_m, toggle_m) = chapters_footer_shortcuts(&mac, true);
        assert!(!prev_m.is_empty() && !next_m.is_empty());
        assert_eq!(toggle_m, "⇧⌘C");
    }

    #[test]
    fn given_bar_click_states_when_checking_focus_return_then_only_unfocused_foreground_bar_returns_to_main() {
        assert!(
            should_return_focus_after_bar_click(false, true),
            "clic souris sur la barre au premier plan : doit rendre le premier plan au lecteur"
        );
        assert!(
            !should_return_focus_after_bar_click(true, true),
            "barre ouverte au clavier par Tab (C37) : ne doit pas voler le focus clavier de la barre"
        );
        assert!(
            !should_return_focus_after_bar_click(false, false),
            "autre fenetre deja au premier plan (ex. Raccourcis) : aucun vol de focus"
        );
    }
}
