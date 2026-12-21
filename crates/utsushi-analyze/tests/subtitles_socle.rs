//! Tests ST.1 : socle commun des sous-titres (cue, text, image, transport). Donnees fictives ZZ-TEST-*.

use std::time::{Duration, Instant};

use utsushi_analyze::subtitles::cue::{Alignment, Color, Cue, CueLine, CueSpan};
use utsushi_analyze::subtitles::image::{ImageCue, ImageError, MAX_PALETTE_ENTRIES, PalettedImage, Rgba, SubtitleRect};
use utsushi_analyze::subtitles::text::{MAX_TEXT_BYTES, TextError, decode_text, normalize_newlines, sanitize_segment};
use utsushi_analyze::subtitles::transport::cue_messages;
use utsushi_ipc::{Message, encode_frame};

fn utf16_bytes(text: &str, little_endian: bool) -> Vec<u8> {
    let mut out = if little_endian { vec![0xFF, 0xFE] } else { vec![0xFE, 0xFF] };
    for unit in text.encode_utf16() {
        if little_endian {
            out.extend_from_slice(&unit.to_le_bytes());
        } else {
            out.extend_from_slice(&unit.to_be_bytes());
        }
    }
    out
}

#[test]
fn given_cue_et_span_par_defaut_when_construits_then_couleur_et_alignement_absents() {
    let span = CueSpan::default();
    assert_eq!(span.color, None);
    assert!(!span.bold && !span.italic && !span.underline);
    assert!(span.text.is_empty());

    let cue = Cue::default();
    assert_eq!(cue.alignment, None);
    assert_eq!((cue.start_ms, cue.end_ms), (0, 0));
    assert!(cue.lines.is_empty());
}

#[test]
fn given_alignement_ass_when_converti_then_bornes_1_a_9_et_haut_identifie() {
    for n in 1u8..=9 {
        let align = Alignment::from_ass_an(n).expect("alignement 1..=9 valide");
        assert_eq!(align as u8, n);
        assert_eq!(align.is_top(), n >= 7);
    }
    assert_eq!(Alignment::from_ass_an(0), None);
    assert_eq!(Alignment::from_ass_an(10), None);
    assert_eq!(Alignment::from_ass_an(u8::MAX), None);
}

#[test]
fn given_cues_avec_et_sans_style_etendu_when_transportees_then_transmises_inchangees_avant_st0() {
    let sans = Cue {
        start_ms: 1_000,
        end_ms: 2_500,
        lines: vec![CueLine {
            spans: vec![CueSpan {
                text: "ZZ-TEST-neutre".to_owned(),
                bold: true,
                italic: false,
                underline: false,
                color: None,
            }],
        }],
        alignment: None,
    };
    let avec = Cue {
        start_ms: 3_000,
        end_ms: 4_000,
        lines: vec![CueLine {
            spans: vec![CueSpan {
                text: "ZZ-TEST-style".to_owned(),
                bold: false,
                italic: true,
                underline: true,
                color: Some(Color { r: 255, g: 200, b: 0 }),
            }],
        }],
        alignment: Some(Alignment::TopCenter),
    };
    let messages = cue_messages(&[sans.clone(), avec]);
    let [Message::SubtitleCues { last: true, cues }] = &messages[..] else {
        panic!("un seul lot attendu");
    };
    assert_eq!(cues.len(), 2);
    assert_eq!((cues[0].start_ms, cues[0].end_ms), (1_000, 2_500));
    assert_eq!(cues[0].lines[0].spans[0].text, "ZZ-TEST-neutre");
    assert!(cues[0].lines[0].spans[0].bold);
    assert_eq!((cues[1].start_ms, cues[1].end_ms), (3_000, 4_000));
    assert_eq!(cues[1].lines[0].spans[0].text, "ZZ-TEST-style");
    assert!(cues[1].lines[0].spans[0].italic && cues[1].lines[0].spans[0].underline);

    // M7 : dans ST.1, couleur et alignement ne sont pas encore transmis sur le fil IPC v8 (identite octet a octet).
    let meme_sans_style = sans.clone();
    let mut meme_avec_style = sans;
    meme_avec_style.lines[0].spans[0].color = Some(Color { r: 255, g: 200, b: 0 });
    meme_avec_style.alignment = Some(Alignment::TopCenter);
    let mut fil_sans = Vec::new();
    let mut fil_avec = Vec::new();
    encode_frame(&cue_messages(&[meme_sans_style])[0], &mut fil_sans).expect("encodage sans style");
    encode_frame(&cue_messages(&[meme_avec_style])[0], &mut fil_avec).expect("encodage avec style");
    assert_eq!(fil_sans, fil_avec, "couleur et alignement ne doivent pas changer la trame emise par transport.rs");
    // Prefixe(4) + kind(1) + last(1) + count(2) + start(8) + end(8) + align_trunc(1) + lines(1) + spans(1) + flags(1) + len(2) + text(14)
    assert_eq!(fil_sans.len(), 4 + 1 + 1 + 2 + 8 + 8 + 1 + 1 + 1 + 1 + 2 + "ZZ-TEST-neutre".len());
}

#[test]
fn given_entree_9_mio_when_decodee_then_refus_type_rapide_avant_decodage() {
    let huge = vec![b'A'; 9 * 1024 * 1024];
    let started = Instant::now();
    assert_eq!(decode_text(&huge, MAX_TEXT_BYTES), Err(TextError::TooLarge));
    assert!(started.elapsed() < Duration::from_secs(2), "refus trop lent : {:?}", started.elapsed());
}

#[test]
fn given_utf16_impair_et_utf8_invalide_when_decodes_then_fffd_sans_panique() {
    // UTF-16 LE impair
    let mut le_odd = utf16_bytes("ZZ-TEST-", true);
    le_odd.push(0x41);
    assert_eq!(decode_text(&le_odd, MAX_TEXT_BYTES).expect("utf16 le impair"), "ZZ-TEST-\u{FFFD}");

    // UTF-16 BE impair
    let mut be_odd = utf16_bytes("ZZ-TEST-", false);
    be_odd.push(0x41);
    assert_eq!(decode_text(&be_odd, MAX_TEXT_BYTES).expect("utf16 be impair"), "ZZ-TEST-\u{FFFD}");

    // Surrogate non appaire en UTF-16 LE
    let mut unpaired = vec![0xFF, 0xFE];
    unpaired.extend_from_slice(&0xD800u16.to_le_bytes());
    assert_eq!(decode_text(&unpaired, MAX_TEXT_BYTES).expect("surrogate seul"), "\u{FFFD}");

    // UTF-8 BOM + octet invalide
    let utf8_bad = [0xEF, 0xBB, 0xBF, b'Z', b'Z', 0xFF, b'!'];
    assert_eq!(decode_text(&utf8_bad, MAX_TEXT_BYTES).expect("utf8 bom invalide"), "ZZ\u{FFFD}!");

    // Repli Windows-1252 sans BOM
    let cp1252 = b"ZZ-TEST-\x80-\x81";
    assert_eq!(decode_text(cp1252, MAX_TEXT_BYTES).expect("cp1252"), "ZZ-TEST-\u{20AC}-\u{FFFD}");
}

#[test]
fn given_fins_de_ligne_et_controles_when_nettoyes_then_normalises_et_marques_gardees() {
    assert_eq!(normalize_newlines("a\r\nb\rc\nd"), "a\nb\nc\nd");
    let raw = "ZZ-TEST-\u{0000}\t\u{007F}\u{202E}\u{2066}\u{200B}\u{FEFF}\u{200E}\u{200F}\u{061C}\u{FFFD}";
    assert_eq!(sanitize_segment(raw), "ZZ-TEST- \u{200E}\u{200F}\u{061C}\u{FFFD}");
}

#[test]
fn given_image_palette_valide_ou_invalide_when_validee_then_resultat_type() {
    let valid = PalettedImage {
        canvas_width: 1920,
        canvas_height: 1080,
        rect: SubtitleRect { x: 100, y: 900, width: 2, height: 2 },
        palette: vec![Rgba { r: 0, g: 0, b: 0, a: 0 }, Rgba { r: 255, g: 255, b: 255, a: 255 }],
        pixels: vec![0, 1, 1, 0],
    };
    assert_eq!(valid.validate(), Ok(()));

    let mut bad = valid.clone();
    bad.canvas_width = 0;
    assert_eq!(bad.validate(), Err(ImageError::EmptyCanvas));

    let mut bad = valid.clone();
    bad.rect.width = 0;
    assert_eq!(bad.validate(), Err(ImageError::EmptyRect));

    let mut bad = valid.clone();
    bad.rect.x = u32::MAX;
    bad.rect.width = 2;
    assert_eq!(bad.validate(), Err(ImageError::OutOfBounds));

    let mut bad = valid.clone();
    bad.palette = vec![Rgba::default(); MAX_PALETTE_ENTRIES + 1];
    assert_eq!(bad.validate(), Err(ImageError::PaletteTooLarge));

    let mut bad = valid.clone();
    bad.pixels.pop();
    assert_eq!(bad.validate(), Err(ImageError::PixelCountMismatch));

    let mut bad = valid.clone();
    bad.pixels[0] = 2;
    assert_eq!(bad.validate(), Err(ImageError::InvalidPixelIndex));

    let cue_ok = ImageCue { start_ms: 100, end_ms: 500, images: vec![valid] };
    assert_eq!(cue_ok.validate(), Ok(()));

    let cue_bad = ImageCue { start_ms: 500, end_ms: 500, images: vec![] };
    assert_eq!(cue_bad.validate(), Err(ImageError::InvalidTimingOrder));
}
