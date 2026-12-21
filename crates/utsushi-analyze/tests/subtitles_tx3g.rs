//! Tests ST.4 : analyseur tx3g (echantillons texte MP4), donnees fictives ZZ-TEST-*.

use utsushi_analyze::subtitles::cue::MAX_CUES;
use utsushi_analyze::subtitles::tx3g::{MAX_TX3G_SAMPLE_BYTES, Tx3gSample, parse_sample, parse_samples};

const HOUR_MS: u64 = 60 * 60 * 1000;
const WEEK_MS: u64 = 7 * 24 * HOUR_MS;

/// Échantillon tx3g : longueur du texte sur 16 bits grand-boutiste, puis texte, puis boîtes ignorées.
fn wrap(text: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + text.len());
    out.extend_from_slice(&u16::try_from(text.len()).expect("texte de test borne").to_be_bytes());
    out.extend_from_slice(text);
    out
}

fn utf16_sample(text: &str, little_endian: bool) -> Vec<u8> {
    let mut bytes = if little_endian { vec![0xFF, 0xFE] } else { vec![0xFE, 0xFF] };
    for unit in text.encode_utf16() {
        if little_endian {
            bytes.extend_from_slice(&unit.to_le_bytes());
        } else {
            bytes.extend_from_slice(&unit.to_be_bytes());
        }
    }
    wrap(&bytes)
}

fn valid_sample(text: &str) -> Vec<u8> {
    wrap(text.as_bytes())
}

#[test]
fn given_un_echantillon_utf8_avec_boites_when_il_est_analyse_then_le_texte_est_restaure_sans_les_boites() {
    let mut data = valid_sample("ZZ-TEST-Bonjour\r\nSeconde ligne");
    // Boîtes styl/hlit/krok hostiles (tailles et décalages hors bornes) : ignorées, jamais interprétées.
    data.extend_from_slice(&[
        0x00, 0x00, 0x00, 0x80, b's', b't', b'y', b'l', 0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x00, 0x00, 0x01, 0x00, 0x10,
        0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x0A, 0x00, 0x02, 0xFF,
    ]);
    let cue = parse_sample(&data, 1_000, 3_000).expect("echantillon valide");
    assert_eq!((cue.start_ms, cue.end_ms), (1_000, 3_000));
    assert_eq!(cue.plain_text(), "ZZ-TEST-Bonjour\nSeconde ligne");
    assert_eq!(cue.lines.len(), 2);
    assert_eq!(cue.alignment, None);
    assert_eq!(cue.lines[0].spans[0].color, None);

    let mut huge_boxes = valid_sample("ZZ-TEST-texte");
    huge_boxes.extend_from_slice(&[0x00, 0x00, 0x00, 0xFF, b's', b't', b'y', b'l']);
    assert_eq!(parse_sample(&huge_boxes, 0, 1_000).expect("boite ignoree").plain_text(), "ZZ-TEST-texte");
}

#[test]
fn given_un_echantillon_utf16_avec_bom_when_il_est_analyse_then_le_texte_est_lu() {
    for little_endian in [true, false] {
        let data = utf16_sample("ZZ-TEST-éàü", little_endian);
        let cue = parse_sample(&data, 0, 1_000).expect("UTF-16 avec BOM");
        assert_eq!(cue.plain_text(), "ZZ-TEST-éàü", "little_endian={little_endian}");
    }
    let mut payload = vec![0xEF, 0xBB, 0xBF];
    payload.extend_from_slice("ZZ-TEST-BOM".as_bytes());
    let framed = wrap(&payload);
    assert_eq!(parse_sample(&framed, 0, 1_000).expect("UTF-8 BOM").plain_text(), "ZZ-TEST-BOM");
}

#[test]
fn given_un_echantillon_vide_ou_un_texte_vide_when_il_est_analyse_then_aucune_cue() {
    assert!(parse_sample(&[], 0, 1_000).is_none());
    assert!(parse_sample(&[0x00], 0, 1_000).is_none());
    assert!(parse_sample(&[0x00, 0x00], 0, 1_000).is_none());
    assert!(parse_sample(&[0x00, 0x00, 0x00, 0x00, 0x00, 0x08, b's', b't', b'y', b'l'], 0, 1_000).is_none());
    assert!(parse_samples(&[Tx3gSample { start_ms: 0, end_ms: 1_000, data: &[] }]).is_empty());
}

#[test]
fn given_des_longueurs_et_textes_invalides_when_ils_sont_analyses_then_ignores_et_suivants_lus() {
    let after_length = valid_sample("ZZ-TEST-apres-longueur");
    let invalid_utf8 = wrap(&[0xC3, 0x28]);
    let after_utf8 = valid_sample("ZZ-TEST-apres-utf8");
    let invalid_utf16 = wrap(&[0xFF, 0xFE, b'A']);
    let after_utf16 = valid_sample("ZZ-TEST-apres-utf16");
    let too_long = vec![
        Tx3gSample { start_ms: 0, end_ms: 1_000, data: &[0x00, 0x05, b'Z'] },
        Tx3gSample { start_ms: 1_000, end_ms: 2_000, data: &after_length },
        Tx3gSample { start_ms: 2_000, end_ms: 3_000, data: &invalid_utf8 },
        Tx3gSample { start_ms: 3_000, end_ms: 4_000, data: &after_utf8 },
        Tx3gSample { start_ms: 4_000, end_ms: 5_000, data: &invalid_utf16 },
        Tx3gSample { start_ms: 5_000, end_ms: 6_000, data: &after_utf16 },
    ];
    let cues = parse_samples(&too_long);
    assert_eq!(
        cues.iter().map(|cue| cue.plain_text()).collect::<Vec<_>>(),
        ["ZZ-TEST-apres-longueur", "ZZ-TEST-apres-utf8", "ZZ-TEST-apres-utf16"]
    );
    assert_eq!(
        cues.iter().map(|cue| (cue.start_ms, cue.end_ms)).collect::<Vec<_>>(),
        [(1_000, 2_000), (3_000, 4_000), (5_000, 6_000)]
    );

    // UTF-16 avec surrogate isolé : invalide, ignoré.
    let orphan = wrap(&[0xFF, 0xFE, 0x00, 0xD8, b'A', 0x00]);
    assert!(parse_sample(&orphan, 0, 1_000).is_none());
    let orphan_be = wrap(&[0xFE, 0xFF, 0xD8, 0x00, 0x00, b'A']);
    assert!(parse_sample(&orphan_be, 0, 1_000).is_none());
    assert!(parse_sample(&wrap(&[0xFF, 0xFE]), 0, 1_000).is_none());
    assert!(parse_sample(&wrap(b"\x00\x01\x1f"), 0, 1_000).is_none());

    // Un échantillon de plus de 64 Kio est refusé avant lecture (même règle qu'un échantillon de 100 Mio).
    let mut geant = vec![0u8; MAX_TX3G_SAMPLE_BYTES + 1];
    geant[..2].copy_from_slice(&1u16.to_be_bytes());
    geant[2] = b'Z';
    assert!(parse_sample(&geant, 0, 1_000).is_none());
}

#[test]
fn given_des_minutages_invalides_when_ils_sont_analyses_then_l_echantillon_est_ignore() {
    let data = valid_sample("ZZ-TEST-minutage");
    assert!(parse_sample(&data, 1_000, 1_000).is_none());
    assert!(parse_sample(&data, 2_000, 1_000).is_none());
    assert!(parse_sample(&data, 0, HOUR_MS + 1).is_none());
    assert!(parse_sample(&data, 0, WEEK_MS + 1).is_none());
    assert_eq!(parse_sample(&data, 0, HOUR_MS).expect("une heure exacte").plain_text(), "ZZ-TEST-minutage");
    assert_eq!(
        parse_sample(&data, WEEK_MS - HOUR_MS, WEEK_MS).expect("fin a sept jours").plain_text(),
        "ZZ-TEST-minutage"
    );
}

#[test]
fn given_des_caracteres_de_controle_et_bidi_when_le_texte_est_analyse_then_il_est_assaini_et_borne() {
    let text = "ZZ-TEST-\u{202E}\u{200B}\t\u{0007}Bonjour\u{200E}\u{200F}\u{061C}\u{FFFD}\rSeconde\r\n";
    let cue = parse_sample(&valid_sample(text), 0, 1_000).expect("texte assaini");
    assert_eq!(cue.plain_text(), "ZZ-TEST- Bonjour\u{200E}\u{200F}\u{061C}\u{FFFD}\nSeconde");

    let ten_lines = (0..10).map(|i| format!("ZZ-TEST-ligne-{i}")).collect::<Vec<_>>().join("\n");
    let cue = parse_sample(&valid_sample(&ten_lines), 0, 1_000).expect("10 lignes acceptees");
    assert_eq!(cue.lines.len(), 10);
    let eleven_lines = (0..11).map(|i| format!("ZZ-TEST-ligne-{i}")).collect::<Vec<_>>().join("\n");
    assert!(parse_sample(&valid_sample(&eleven_lines), 0, 1_000).is_none());

    let exact = "C".repeat(2_048);
    assert_eq!(parse_sample(&valid_sample(&exact), 0, 1_000).expect("2048 octets").plain_text().len(), 2_048);
    let too_many_bytes = "C".repeat(2_049);
    assert!(parse_sample(&valid_sample(&too_many_bytes), 0, 1_000).is_none());
}

#[test]
fn given_des_lignes_d_espaces_ou_de_tabulations_when_le_texte_est_analyse_then_elles_sont_ecartees() {
    let cue = parse_sample(&valid_sample("ZZ-TEST-un\n   \t  \nZZ-TEST-deux"), 0, 1_000).expect("lignes utiles");
    assert_eq!(cue.plain_text(), "ZZ-TEST-un\nZZ-TEST-deux");
    assert_eq!(cue.lines.len(), 2);
    assert!(parse_sample(&valid_sample(" \t  "), 0, 1_000).is_none());
}

#[test]
fn given_la_graine_windows1252_when_elle_est_analysee_then_l_echantillon_est_rejete() {
    let seed = include_bytes!("../../../fuzz/seeds/tx3g/04-windows1252.bin");
    assert_eq!(seed, &[0x00, 0x09, b'Z', b'Z', b'-', b'T', b'E', b'S', b'T', b'-', 0xE9]);
    assert!(parse_sample(seed, 0, 1_000).is_none());
    assert!(parse_samples(&[Tx3gSample { start_ms: 0, end_ms: 1_000, data: seed }]).is_empty());
}

#[test]
fn given_plus_de_max_cues_when_parse_samples_tourne_then_le_plafond_est_respecte() {
    let data = valid_sample("ZZ-TEST-plafond");
    let sample = Tx3gSample { start_ms: 0, end_ms: 1_000, data: &data };
    let samples = vec![sample; MAX_CUES + 1];
    let cues = parse_samples(&samples);
    assert_eq!(cues.len(), MAX_CUES);
    assert!(cues.iter().all(|cue| cue.plain_text() == "ZZ-TEST-plafond"));
}

#[test]
fn given_plusieurs_echantillons_valides_when_ils_sont_analyses_then_l_ordre_et_les_minutages_sont_gardes() {
    let data = [valid_sample("ZZ-TEST-un"), valid_sample("ZZ-TEST-deux"), valid_sample("ZZ-TEST-trois")];
    let samples = [
        Tx3gSample { start_ms: 0, end_ms: 1_000, data: &data[0] },
        Tx3gSample { start_ms: 1_000, end_ms: 2_000, data: &data[1] },
        Tx3gSample { start_ms: 2_000, end_ms: 3_000, data: &data[2] },
    ];
    let cues = parse_samples(&samples);
    assert_eq!(
        cues.iter().map(|cue| cue.plain_text()).collect::<Vec<_>>(),
        ["ZZ-TEST-un", "ZZ-TEST-deux", "ZZ-TEST-trois"]
    );
    assert_eq!(
        cues.iter().map(|cue| (cue.start_ms, cue.end_ms)).collect::<Vec<_>>(),
        [(0, 1_000), (1_000, 2_000), (2_000, 3_000)]
    );
}

#[test]
fn given_un_echantillon_debug_when_on_l_affiche_then_le_texte_n_est_jamais_recopie() {
    let data = valid_sample("ZZ-TEST-secret");
    let sample = Tx3gSample { start_ms: 0, end_ms: 1_000, data: &data };
    let shown = format!("{sample:?}");
    assert!(shown.contains("data_len"), "{shown}");
    assert!(!shown.contains("ZZ-TEST"), "{shown}");
}
