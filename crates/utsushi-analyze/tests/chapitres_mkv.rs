//! Tests du parseur de chapitres MKV (`Chapters` 0x1043A770) : cas nominal, éditions multiples,
//! imbrication ignorée, bornes T2 (129 chapitres, temps hors durée, titre long / caractères de contrôle,
//! EBML tronqué, profondeur excessive). Données fictives `ZZ-TEST` uniquement.

use std::io::Cursor;

use utsushi_analyze::corpus_mkv::{build_mkv_with_chapters, chapters_element, ebml_elem, ebml_uint};
use utsushi_analyze::probe;
use utsushi_ipc::limits::{MAX_CHAPTERS, MAX_DURATION_MS, MAX_TITLE_LEN};
use utsushi_ipc::{Container, Message};

fn mkv_90s_with_chapters(chapters: &[u8], after_cluster: bool) -> Vec<u8> {
    build_mkv_with_chapters(90_000.0, chapters, after_cluster)
}

#[test]
fn given_mkv_with_three_chapters_when_probed_then_sorted_and_contract_valid() {
    // Chapitres fournis dans le désordre : la sonde les trie par temps et le contrat les valide.
    let ch = chapters_element(&[(60_000, b"Final"), (0, b"Intro"), (30_000, b"Acte 1")]);
    // build_reference_mkv a une durée de 10 s par défaut ; construisons un MKV de durée 90 s.
    let bytes = mkv_90s_with_chapters(&ch, false);
    let info = probe(Cursor::new(&bytes)).expect("sonde MKV avec chapitres");
    assert_eq!(info.container, Container::Mkv);
    assert_eq!(info.duration_ms, 90_000);
    let got: Vec<(u64, &str)> = info.chapters.iter().map(|c| (c.start_ms, c.title.as_str())).collect();
    assert_eq!(got, vec![(0, "Intro"), (30_000, "Acte 1"), (60_000, "Final")]);
    assert_eq!(Message::Probe(info).validate(), Ok(()));
}

#[test]
fn given_mkv_with_chapters_after_cluster_when_probed_then_still_read() {
    let ch = chapters_element(&[(0, b"Debut"), (30_000, b"Milieu"), (60_000, b"Fin")]);
    let bytes = mkv_90s_with_chapters(&ch, true);
    let info = probe(Cursor::new(&bytes)).expect("sonde MKV chapitres apres Cluster");
    let got: Vec<(u64, &str)> = info.chapters.iter().map(|c| (c.start_ms, c.title.as_str())).collect();
    assert_eq!(got, vec![(0, "Debut"), (30_000, "Milieu"), (60_000, "Fin")]);
}

#[test]
fn given_mkv_with_two_editions_and_nested_atom_when_probed_then_first_edition_flat_only() {
    let nested_child = ebml_elem(
        0xB6,
        &[ebml_uint(0x91, 15_000_000_000), ebml_elem(0x80, &ebml_elem(0x85, b"Sous-chapitre"))].concat(),
    );
    let atom1 =
        ebml_elem(0xB6, &[ebml_uint(0x91, 0), ebml_elem(0x80, &ebml_elem(0x85, b"Chap 1")), nested_child].concat());
    let atom2 =
        ebml_elem(0xB6, &[ebml_uint(0x91, 30_000_000_000), ebml_elem(0x80, &ebml_elem(0x85, b"Chap 2"))].concat());
    let ed1 = ebml_elem(0x45B9, &[atom1, atom2].concat());
    let ed2_atom =
        ebml_elem(0xB6, &[ebml_uint(0x91, 5_000_000_000), ebml_elem(0x80, &ebml_elem(0x85, b"Edition 2"))].concat());
    let ed2 = ebml_elem(0x45B9, &ed2_atom);
    let ch = ebml_elem(0x1043_A770, &[ed1, ed2].concat());
    let bytes = mkv_90s_with_chapters(&ch, false);
    let info = probe(Cursor::new(&bytes)).expect("sonde editions multiples");
    let got: Vec<(u64, &str)> = info.chapters.iter().map(|c| (c.start_ms, c.title.as_str())).collect();
    assert_eq!(got, vec![(0, "Chap 1"), (30_000, "Chap 2")]);
}

#[test]
fn given_mkv_with_129_chapters_and_out_of_duration_when_probed_then_capped_and_filtered() {
    let mut list: Vec<(u64, Vec<u8>)> =
        (0..129u64).map(|i| (i * 500, format!("ZZ-TEST-{i:03}").into_bytes())).collect();
    // Ajoute un chapitre hors duree (90 000 ms) au debut (avant tri) : filtre apres lecture.
    list[10].0 = 120_000;
    let refs: Vec<(u64, &[u8])> = list.iter().map(|(t, b)| (*t, b.as_slice())).collect();
    let ch = chapters_element(&refs);
    let bytes = mkv_90s_with_chapters(&ch, false);
    let info = probe(Cursor::new(&bytes)).expect("sonde 129 chapitres");
    assert!(info.chapters.len() <= MAX_CHAPTERS);
    assert!(info.chapters.iter().all(|c| c.start_ms <= 90_000), "chapitre hors duree conserve");
    assert_eq!(Message::Probe(info).validate(), Ok(()));
}

#[test]
fn given_mkv_with_overlong_and_control_char_title_when_probed_then_sanitized() {
    let mut dirty = b"ZZ-TEST\x00\x07\x1B[31m\n\r".to_vec();
    dirty.extend(std::iter::repeat_n(b'a', 200));
    let ch = chapters_element(&[(0, &dirty)]);
    let bytes = mkv_90s_with_chapters(&ch, false);
    let info = probe(Cursor::new(&bytes)).expect("sonde titre piege");
    assert_eq!(info.chapters.len(), 1);
    let title = info.chapters[0].title.as_str();
    assert!(title.len() <= MAX_TITLE_LEN, "titre non tronque: {} octets", title.len());
    assert!(!title.chars().any(|c| c.is_control()), "caractere de controle conserve: {title:?}");
    assert_eq!(Message::Probe(info).validate(), Ok(()));
}

#[test]
fn given_truncated_chapters_ebml_when_probed_then_returns_error() {
    let ch = chapters_element(&[(0, b"Intro"), (30_000, b"Acte 1")]);
    // Tronque le bloc Chapters au milieu de son contenu.
    let truncated = mkv_90s_with_chapters(&ch[..ch.len() / 2], false);
    assert!(probe(Cursor::new(&truncated)).is_err(), "Chapters tronque doit renvoyer une erreur");
}

#[test]
fn given_deeply_nested_chapter_atoms_when_probed_then_skipped_without_panic() {
    // Imbrique 40 ChapterAtom dans Chapters -> EditionEntry : le parseur ne descend jamais dans un
    // ChapterAtom imbriqué, donc profondeur strictement bornée et fichier toujours lisible.
    let mut inner = ebml_uint(0x91, 0);
    for _ in 0..40 {
        inner = ebml_elem(0xB6, &inner);
    }
    let ch = ebml_elem(0x1043_A770, &ebml_elem(0x45B9, &inner));
    let bytes = mkv_90s_with_chapters(&ch, false);
    let info = probe(Cursor::new(&bytes)).expect("imbrication ChapterAtom ignoree sans erreur");
    assert!(info.chapters.is_empty());
    assert_eq!(Message::Probe(info).validate(), Ok(()));
}

#[test]
fn given_unknown_ebml_size_in_chapters_hierarchy_when_probed_then_returns_error() {
    // Taille EBML inconnue (VINT 0xFF) sur Chapters, EditionEntry, ChapterAtom, ChapterString.
    let cases: [(&str, Vec<u8>); 4] = [
        ("Chapters", vec![0x10, 0x43, 0xA7, 0x70, 0xFF, 0x45, 0xB9, 0x80]),
        ("EditionEntry", ebml_elem(0x1043_A770, &[0x45, 0xB9, 0xFF, 0xB6, 0x80])),
        ("ChapterAtom", ebml_elem(0x1043_A770, &ebml_elem(0x45B9, &[0xB6, 0xFF, 0x91, 0x81, 0x00]))),
        (
            "ChapterString",
            ebml_elem(
                0x1043_A770,
                &ebml_elem(
                    0x45B9,
                    &ebml_elem(0xB6, &[ebml_uint(0x91, 0), ebml_elem(0x80, &[0x85, 0xFF, b'A'])].concat()),
                ),
            ),
        ),
    ];
    for (name, ch) in cases {
        let bytes = mkv_90s_with_chapters(&ch, false);
        assert!(probe(Cursor::new(&bytes)).is_err(), "taille inconnue sur {name} doit echouer");
    }
}

#[test]
fn given_huge_ebml_size_and_overflow_in_chapters_when_probed_then_returns_error() {
    // VINT 8 octets maximal fini (0x01FF_FFFF_FFFF_FFFE = 2^56 - 2) -> dépassement / hors limites.
    let huge_vint = [0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFE];
    let mut huge_chapters = vec![0x10, 0x43, 0xA7, 0x70];
    huge_chapters.extend_from_slice(&huge_vint);
    let mut huge_edition = vec![0x45, 0xB9];
    huge_edition.extend_from_slice(&huge_vint);
    let mut huge_atom = vec![0xB6];
    huge_atom.extend_from_slice(&huge_vint);
    let mut huge_string = vec![0x85];
    huge_string.extend_from_slice(&huge_vint);

    let cases: [(&str, Vec<u8>); 4] = [
        ("Chapters", huge_chapters),
        ("EditionEntry", ebml_elem(0x1043_A770, &huge_edition)),
        ("ChapterAtom", ebml_elem(0x1043_A770, &ebml_elem(0x45B9, &huge_atom))),
        (
            "ChapterString",
            ebml_elem(
                0x1043_A770,
                &ebml_elem(0x45B9, &ebml_elem(0xB6, &[ebml_uint(0x91, 0), ebml_elem(0x80, &huge_string)].concat())),
            ),
        ),
    ];
    for (name, ch) in cases {
        let bytes = mkv_90s_with_chapters(&ch, false);
        assert!(probe(Cursor::new(&bytes)).is_err(), "taille enorme sur {name} doit echouer");
    }
}

#[test]
fn given_chapter_time_start_over_8_bytes_when_probed_then_returns_error() {
    // ChapterTimeStart (0x91) de 9 octets (> u64) : refusé par read_uint.
    let bad_time = ebml_elem(0x91, &[0u8; 9]);
    let ch = ebml_elem(0x1043_A770, &ebml_elem(0x45B9, &ebml_elem(0xB6, &bad_time)));
    let bytes = mkv_90s_with_chapters(&ch, false);
    assert!(probe(Cursor::new(&bytes)).is_err(), "ChapterTimeStart > 8 octets doit echouer");
}

#[test]
fn given_chapter_time_start_over_max_duration_when_probed_then_ignored() {
    // ChapterTimeStart > MAX_DURATION_MS (en nanosecondes) : filtré, contrat valide.
    let over_max_ns = MAX_DURATION_MS.saturating_add(1).saturating_mul(1_000_000);
    let atom = ebml_elem(0xB6, &[ebml_uint(0x91, over_max_ns), ebml_elem(0x80, &ebml_elem(0x85, b"HorsMax"))].concat());
    let ch = ebml_elem(0x1043_A770, &ebml_elem(0x45B9, &atom));
    let bytes = mkv_90s_with_chapters(&ch, false);
    let info = probe(Cursor::new(&bytes)).expect("chapitre > MAX_DURATION_MS ignore proprement");
    assert!(info.chapters.is_empty());
    assert_eq!(Message::Probe(info).validate(), Ok(()));
}

#[test]
fn given_bidi_characters_in_chapter_title_when_probed_then_stripped() {
    let raw = "ZZ-TEST\u{202E}RLE\u{2066}LRI-fin".as_bytes();
    let ch = chapters_element(&[(0, raw)]);
    let bytes = mkv_90s_with_chapters(&ch, false);
    let info = probe(Cursor::new(&bytes)).expect("sonde titre avec BiDi");
    assert_eq!(info.chapters.len(), 1);
    let title = info.chapters[0].title.as_str();
    assert!(!title.contains('\u{202E}') && !title.contains('\u{2066}'), "BiDi conserve dans le titre");
    assert_eq!(Message::Probe(info).validate(), Ok(()));
}

#[test]
fn given_mkv_with_250_chapters_when_probed_then_file_remains_readable_and_capped() {
    // Régression MAX_EBML_ELEMENTS : un MKV légitime de 250 chapitres doit rester lisible,
    // seuls les 128 premiers chapitres étant retenus.
    let list: Vec<(u64, Vec<u8>)> = (0..250u64).map(|i| (i * 200, format!("ZZ-TEST-{i:03}").into_bytes())).collect();
    let refs: Vec<(u64, &[u8])> = list.iter().map(|(t, b)| (*t, b.as_slice())).collect();
    let ch = chapters_element(&refs);
    let bytes = mkv_90s_with_chapters(&ch, false);
    let info = probe(Cursor::new(&bytes)).expect("MKV 250 chapitres doit rester lisible");
    assert_eq!(info.chapters.len(), MAX_CHAPTERS);
    assert_eq!(Message::Probe(info).validate(), Ok(()));
}
