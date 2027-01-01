//! Les fichiers de traduction face aux textes de l'interface (C23, D7) : lus sur les sources, sans fenêtre.
//! Un texte ajouté dans `ui/*.slint` sans traduction, une traduction orpheline, un `@tr` sans contexte vide
//! (piège de S3 : Slint prendrait le nom du composant) ou un texte français écrit en dur font échouer ces tests.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use utsushi_ui::{ErrorKind, Language};

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn slint_sources() -> Vec<(String, String)> {
    let mut files: Vec<_> = fs::read_dir(crate_dir().join("ui"))
        .expect("dossier ui")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "slint"))
        .map(|path| {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            (name, fs::read_to_string(&path).expect("lecture"))
        })
        .collect();
    files.sort();
    files
}

/// Lit une chaîne entre guillemets au début de `input` (échappements simples) : le texte et ce qui suit.
fn string_literal(input: &str) -> Option<(String, &str)> {
    let mut chars = input.trim_start().char_indices();
    let (_, quote) = chars.next()?;
    if quote != '"' {
        return None;
    }
    let mut text = String::new();
    while let Some((at, c)) = chars.next() {
        match c {
            '\\' => text.push(chars.next()?.1),
            '"' => return Some((text, &input.trim_start()[at + 1..])),
            other => text.push(other),
        }
    }
    None
}

/// Les textes passés à `@tr` : `(contexte, texte)`. Sans contexte, le contexte lu est `<aucun>`.
fn tr_calls(source: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    let mut rest = source;
    while let Some(at) = rest.find("@tr(") {
        rest = &rest[at + 4..];
        let Some((first, after)) = string_literal(rest) else {
            found.push((String::from("<illisible>"), String::from("<illisible>")));
            continue;
        };
        match after.trim_start().strip_prefix("=>").and_then(string_literal) {
            Some((text, _)) => found.push((first, text)),
            None => found.push((String::from("<aucun>"), first)),
        }
    }
    found
}

/// Lit un fichier `.po` simple (`msgid`, `msgstr`, chaînes continuées) : `msgid -> msgstr`, sans l'en-tête.
fn read_po(path: &Path) -> BTreeMap<String, String> {
    let text = fs::read_to_string(path).expect("lecture du .po");
    let mut entries = BTreeMap::new();
    let (mut id, mut value, mut in_value) = (None::<String>, String::new(), false);
    let unquote = |line: &str| -> String {
        let line = line.trim();
        let inner = &line[line.find('"').expect("guillemet") + 1..line.rfind('"').expect("guillemet")];
        inner.replace("\\n", "\n").replace("\\\"", "\"").replace("\\\\", "\\")
    };
    let mut flush = |id: &mut Option<String>, value: &mut String| {
        if let Some(id) = id.take() {
            assert!(entries.insert(id.clone(), std::mem::take(value)).is_none(), "msgid en double : {id}");
        }
    };
    for line in text.lines() {
        if line.starts_with("msgid ") {
            flush(&mut id, &mut value);
            id = Some(unquote(line));
            in_value = false;
        } else if line.starts_with("msgstr ") {
            value = unquote(line);
            in_value = true;
        } else if line.trim_start().starts_with('"') {
            if in_value {
                value.push_str(&unquote(line));
            } else if let Some(id) = id.as_mut() {
                id.push_str(&unquote(line));
            }
        }
    }
    flush(&mut id, &mut value);
    entries.remove("");
    entries
}

fn po(language: Language) -> BTreeMap<String, String> {
    read_po(&crate_dir().join("translations").join(language.code()).join("LC_MESSAGES/utsushi-ui.po"))
}

fn source_texts() -> Vec<String> {
    let mut all = Vec::new();
    for (name, source) in slint_sources() {
        for (context, text) in tr_calls(&source) {
            assert_eq!(context, "", "{name} : @tr sans contexte vide (écrire @tr(\"\" => ...)) pour « {text} »");
            all.push(text);
        }
    }
    all.sort();
    all.dedup();
    all
}

#[test]
fn given_the_slint_sources_when_scanned_then_every_text_has_a_translation_in_both_languages() {
    let texts = source_texts();
    assert!(texts.len() > 30, "le balayage ne trouve pas les textes ({})", texts.len());
    for language in Language::ALL {
        let catalog = po(language);
        for text in &texts {
            match catalog.get(text) {
                None => panic!("{language:?} : « {text} » n'a pas de traduction"),
                Some(translated) => {
                    assert!(!translated.trim().is_empty(), "{language:?} : traduction vide pour « {text} »");
                }
            }
        }
    }
}

#[test]
fn given_the_translation_files_when_compared_to_the_sources_then_none_is_orphan_and_both_hold_the_same_texts() {
    let texts = source_texts();
    let (french, english) = (po(Language::French), po(Language::English));
    assert_eq!(french.keys().collect::<Vec<_>>(), english.keys().collect::<Vec<_>>(), "fr et en diffèrent");
    for id in french.keys() {
        assert!(texts.contains(id), "traduction orpheline (plus dans ui/*.slint) : « {id} »");
    }
}

#[test]
fn given_the_french_file_when_read_then_it_repeats_the_source_text_and_english_really_translates_it() {
    let (french, english) = (po(Language::French), po(Language::English));
    for (id, value) in &french {
        assert_eq!(id, value, "le français est la langue source");
    }
    // Les seuls textes identiques dans les deux langues : des mots communs aux deux (Audio, Pause, Cyan, Opaque, Position, SDH, Semi-transparent), et le symbole « x » d'une vitesse
    // (son nombre est déjà mis en forme selon la langue, voir `Texts.speed-number`).
    let same: Vec<_> = english.iter().filter(|(id, value)| id == value).map(|(id, _)| id.as_str()).collect();
    assert_eq!(
        same,
        ["Audio", "Cyan", "NAVIGATION", "Normal", "Opaque", "Pause", "Position", "SDH", "Semi-transparent", "{}x"],
        "textes non traduits en anglais : {same:?}"
    );
}

#[test]
fn given_a_text_with_placeholders_when_translated_then_both_keep_the_same_number_of_them() {
    for language in Language::ALL {
        for (id, value) in po(language) {
            assert_eq!(id.matches("{}").count(), value.matches("{}").count(), "{language:?} : « {id} »");
            assert!(!value.contains("{0}") && !value.contains("{1}"), "{language:?} : « {id} »");
        }
    }
}

#[test]
fn given_the_error_kinds_when_compared_to_the_catalog_then_their_french_texts_are_the_source_texts() {
    // Rust garde le texte français de chaque erreur (Display, journal) : il doit être celui que Slint traduit.
    let french = po(Language::French);
    for kind in ErrorKind::ALL {
        let (title, detail) = kind.texts();
        assert!(french.contains_key(title), "titre de {kind:?} absent de ui/texts.slint ou du catalogue : « {title} »");
        assert!(french.contains_key(detail), "explication de {kind:?} absente : « {detail} »");
    }
}

#[test]
fn given_the_slint_sources_when_scanned_then_no_visible_text_is_written_in_a_literal() {
    // Un texte visible écrit en dur échapperait à la traduction (C23). Seul le nom du programme est un littéral.
    for (name, source) in slint_sources() {
        for key in ["text", "label", "title", "accessible-label", "accessible-description", "placeholder-text"] {
            let pattern = format!("{key}:");
            let mut from = 0;
            while let Some(at) = source[from..].find(&pattern) {
                let start = from + at;
                from = start + pattern.len();
                let before = source[..start].chars().next_back();
                if before.is_some_and(|c| c.is_alphanumeric() || c == '-') {
                    continue; // `position-text:` est une propriété, pas un texte affiché
                }
                let after = source[from..].trim_start();
                if let Some(quoted) = after.strip_prefix('"') {
                    let literal: String = quoted.chars().take_while(|c| *c != '"').collect();
                    panic!("{name} : texte en dur « {literal} » (utiliser Texts et @tr)");
                }
            }
        }
    }
}

#[test]
fn given_the_translation_parser_when_fed_a_continued_string_then_it_joins_the_lines() {
    let dir = std::env::temp_dir().join(format!("utsushi-po-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("essai.po");
    fs::write(
        &file,
        "msgid \"\"\nmsgstr \"\"\n\"Language: en\\n\"\n\nmsgid \"a\"\n\" b\"\nmsgstr \"c\"\n\" \\\"d\\\"\"\n",
    )
    .unwrap();
    let entries = read_po(&file);
    assert_eq!(entries.get("a b").map(String::as_str), Some("c \"d\""));
    assert_eq!(entries.len(), 1);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn given_the_overlay_window_when_the_sources_are_scanned_then_its_file_is_swept_and_its_texts_are_translated() {
    // C104 : la fenêtre de superposition de 2.8 garde ses `.slint` dans `ui/`, que ce balayage lit ; si elle en sortait,
    // ce test échouerait et le balayage serait à étendre, pas à doubler.
    let names: Vec<_> = slint_sources().into_iter().map(|(name, _)| name).collect();
    assert!(names.contains(&"osd.slint".to_owned()), "osd.slint absent du balayage : {names:?}");
    let texts = source_texts();
    for text in ["+{} s", "-{} s"] {
        assert!(texts.iter().any(|t| t == text), "texte de l'OSD absent des sources : « {text} »");
    }
    let english = po(Language::English);
    assert_eq!(english.get("+{} s").map(String::as_str), Some("+{} sec"));
}

#[test]
fn given_the_slint_sources_when_scanned_then_a_speed_is_never_formatted_outside_the_catalog_function() {
    // « 0.25x » écrit avec un nombre brut ne suivrait pas la langue (0,25x en français) : tout passe par
    // `Texts.speed-number`, dans `texts.slint`.
    for (name, source) in slint_sources() {
        if name.ends_with("texts.slint") {
            continue;
        }
        assert!(!source.contains("/ 100.0"), "{name} : une vitesse se met en forme par `Texts.speed-*`");
    }
}

#[test]
fn given_f2d4_formats_enabled_when_checking_fr_and_en_texts_then_mp4_mkv_mov_are_announced() {
    let french = po(Language::French);
    let english = po(Language::English);

    let dialog_fr = "Vidéos (*.mp4;*.mov;*.mkv;*.avi)";
    assert_eq!(french.get(dialog_fr).map(String::as_str), Some(dialog_fr));
    let dialog_en = english.get(dialog_fr).expect("traduction EN du filtre dialogue");
    assert!(dialog_en.contains("*.mp4;*.mov;*.mkv;*.avi"), "filtre dialogue EN inattendu : {dialog_en}");

    let hint_fr = "Glissez un fichier vidéo ici, ou ouvrez-en un. Formats lus : MP4 (H.264), AVI (H.264, Xvid, DivX), MKV et MOV (H.264, HEVC).";
    assert_eq!(french.get(hint_fr).map(String::as_str), Some(hint_fr));
    let hint_en = english.get(hint_fr).expect("traduction EN de empty-hint");
    assert!(
        hint_en.contains("MP4")
            && hint_en.contains("MKV")
            && hint_en.contains("MOV")
            && hint_en.contains("AVI")
            && hint_en.contains("HEVC"),
        "empty-hint EN inattendu : {hint_en}"
    );

    let (_, unsupported_detail) = ErrorKind::Unsupported.texts();
    assert!(
        unsupported_detail.contains("MP4")
            && unsupported_detail.contains("MKV")
            && unsupported_detail.contains("MOV")
            && unsupported_detail.contains("AVI")
            && unsupported_detail.contains("HEVC"),
        "ErrorKind::Unsupported FR inattendu : {unsupported_detail}"
    );
    assert!(
        !unsupported_detail.contains("par exemple MKV"),
        "MKV ne doit plus être cité comme exemple refusé : {unsupported_detail}"
    );
    let unsupported_en = english.get(unsupported_detail).expect("traduction EN de ErrorKind::Unsupported");
    assert!(
        unsupported_en.contains("MP4")
            && unsupported_en.contains("MKV")
            && unsupported_en.contains("MOV")
            && unsupported_en.contains("HEVC"),
        "ErrorKind::Unsupported EN inattendu : {unsupported_en}"
    );
}

#[test]
fn given_unsupported_video_variant_and_profile_when_checked_then_variant_does_not_blame_gpu_and_profile_keeps_gpu_message()
 {
    let french = po(Language::French);
    let english = po(Language::English);

    let (var_title_fr, var_detail_fr) = ErrorKind::UnsupportedVideoVariant.texts();
    let var_title_en = english.get(var_title_fr).expect("traduction EN titre UnsupportedVideoVariant");
    let var_detail_en = english.get(var_detail_fr).expect("traduction EN detail UnsupportedVideoVariant");
    assert_eq!(french.get(var_title_fr).map(String::as_str), Some(var_title_fr));
    assert_eq!(french.get(var_detail_fr).map(String::as_str), Some(var_detail_fr));

    for text in [var_title_fr, var_detail_fr, var_title_en.as_str(), var_detail_en.as_str()] {
        let lower = text.to_lowercase();
        assert!(
            !lower.contains("carte graphique") && !lower.contains("graphics card"),
            "ne doit pas accuser le GPU : {text}"
        );
        assert!(!lower.contains("matériel") && !lower.contains("hardware"), "ne doit pas accuser le materiel : {text}");
    }

    let (_, prof_detail_fr) = ErrorKind::UnsupportedProfile.texts();
    let prof_detail_en = english.get(prof_detail_fr).expect("traduction EN detail UnsupportedProfile");
    assert!(prof_detail_fr.contains("carte graphique"), "UnsupportedProfile FR doit garder le message GPU");
    assert!(prof_detail_en.contains("graphics card"), "UnsupportedProfile EN doit garder le message GPU");
}

#[test]
fn given_a_raw_ac3_stream_when_refused_then_fr_and_en_speak_of_a_stream_outside_any_container() {
    let english = po(Language::English);
    let (title_fr, detail_fr) = ErrorKind::UnsupportedAudioAc3.texts();
    let title_en = english.get(title_fr).expect("traduction EN du titre UnsupportedAudioAc3");
    let detail_en = english.get(detail_fr).expect("traduction EN du detail UnsupportedAudioAc3");

    for (text, expected) in [
        (title_fr, "AC-3 ou E-AC-3 brut"),
        (detail_fr, "AC-3 ou E-AC-3, hors conteneur"),
        (detail_fr, "lus dans les vidéos MKV et MP4"),
        (title_en.as_str(), "raw AC-3 or E-AC-3"),
        (detail_en.as_str(), "AC-3 or E-AC-3 audio stream, outside any container"),
        (detail_en.as_str(), "played in MKV and MP4 videos"),
    ] {
        assert!(text.contains(expected), "« {expected} » attendu : {text}");
    }
    for text in [title_fr, detail_fr, title_en.as_str(), detail_en.as_str()] {
        for outdated in ["décode pas", "pas encore", "not decode", " yet"] {
            assert!(!text.contains(outdated), "l'AC-3 et l'E-AC-3 sont décodés en conteneur : {text}");
        }
    }
}

#[test]
fn given_an_unsupported_audio_format_when_the_notice_shows_then_ac3_eac3_and_aac_up_to_51_are_listed_as_played() {
    let english = po(Language::English);
    let (_, detail_fr) = ErrorKind::UnsupportedAudio.texts();
    let detail_en = english.get(detail_fr).expect("traduction EN du detail UnsupportedAudio");

    for (text, intro, aac, avi) in [
        (
            detail_fr,
            "Formats audio pris en charge : ",
            "AAC (mono, stéréo ou 5.1)",
            "Dans un fichier AVI, seul le son MP3 est lu.",
        ),
        (
            detail_en.as_str(),
            "Supported audio formats: ",
            "AAC (mono, stereo or 5.1)",
            "In an AVI file, only MP3 audio is played.",
        ),
    ] {
        let (refused, rest) = text.split_once(intro).unwrap_or_else(|| panic!("« {intro} » attendu : {text}"));
        let played = rest.split(". ").next().unwrap_or_default();
        for format in ["PCM", "FLAC", "Vorbis", "MP3", " AC-3", " E-AC-3", aac] {
            assert!(played.contains(format), "« {format} » attendu dans les formats lus : {played}");
        }
        for format in ["DTS", "TrueHD", "Opus", "ALAC"] {
            assert!(refused.contains(format) && !played.contains(format), "« {format} » est refusé : {text}");
        }
        assert!(!refused.contains("AAC") && !refused.contains("AC-3"), "formats lus cités comme refusés : {refused}");
        assert!(text.ends_with(avi), "« {avi} » attendu : {text}");
    }
}
