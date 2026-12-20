//! Tests du parseur de chapitres MKV (`Chapters` 0x1043A770) : cas nominal, éditions multiples,
//! imbrication ignorée, bornes T2 (129 chapitres, temps hors durée, titre long / caractères de contrôle,
//! EBML tronqué, profondeur excessive). Données fictives `ZZ-TEST` uniquement.

use std::io::Cursor;

use utsushi_analyze::corpus_mkv::{build_mkv_with_chapters, chapters_element, ebml_elem, ebml_uint};
use utsushi_analyze::{ProbeError, probe};
use utsushi_ipc::limits::{MAX_CHAPTERS, MAX_TITLE_LEN};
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
fn given_truncated_chapters_ebml_when_probed_then_no_panic() {
    let ch = chapters_element(&[(0, b"Intro"), (30_000, b"Acte 1")]);
    // Tronque le bloc Chapters au milieu de son contenu.
    let truncated = mkv_90s_with_chapters(&ch[..ch.len() / 2], false);
    let _ = probe(Cursor::new(&truncated));
}

#[test]
fn given_deeply_nested_chapter_atoms_when_probed_then_nesting_too_deep_without_panic() {
    // Imbrique 40 ChapterAtom (> MAX_EBML_DEPTH = 32) dans Chapters -> EditionEntry.
    let mut inner = ebml_uint(0x91, 0);
    for _ in 0..40 {
        inner = ebml_elem(0xB6, &inner);
    }
    let ch = ebml_elem(0x1043_A770, &ebml_elem(0x45B9, &inner));
    let bytes = mkv_90s_with_chapters(&ch, false);
    assert_eq!(probe(Cursor::new(&bytes)), Err(ProbeError::NestingTooDeep));
}
