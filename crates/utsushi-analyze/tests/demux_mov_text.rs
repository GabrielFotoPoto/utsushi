//! Tests TDD de la lecture des échantillons de sous-titres MP4 (lot ST.8 : critères 8.1 à 8.4).
//!
//! Les fichiers de référence et les cas hostiles communs viennent de ST.21 (`corpus_subtitles.rs`). Les cas propres
//! à ST.8 que ST.21 ne couvre pas (plafonds, horloge nulle, fragmenté, 65 pistes, entrées texte non prises en
//! charge...) sont construits en ligne (données fictives `ZZ-TEST-*`).

use std::io::Cursor;

use utsushi_analyze::DemuxError;
use utsushi_analyze::corpus_subtitles::{
    mp4_hostile_cases, reference_mp4_clcp, reference_mp4_tx3g, reference_mp4_tx3g_co64,
    tx3g_sample as corpus_tx3g_sample,
};
use utsushi_analyze::demux_mov_text::{TextFormat, TextSample, list_text_tracks, read_text_samples};

fn mp4_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = u32::try_from(payload.len() + 8).unwrap().to_be_bytes().to_vec();
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    out
}

fn full_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut payload = vec![0u8; 4];
    payload.extend_from_slice(body);
    mp4_box(kind, &payload)
}

fn u32s(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_be_bytes()).collect()
}

/// Échantillon tx3g : longueur sur 16 bits puis texte.
fn tx3g_sample(text: &str) -> Vec<u8> {
    let mut out = u16::try_from(text.len()).unwrap().to_be_bytes().to_vec();
    out.extend_from_slice(text.as_bytes());
    out
}

#[derive(Clone)]
struct Trak {
    handler: [u8; 4],
    entry: [u8; 4],
    packed_lang: u16,
    name: Vec<u8>,
    timescale: u32,
    /// (durée en ticks, octets de l'échantillon)
    samples: Vec<(u32, Vec<u8>)>,
    /// Remplace le nombre d'entrées déclaré par `stsz`.
    stsz_count: Option<u32>,
    /// `stsz` à taille fixe (plus de table) : taille déclarée de chaque échantillon.
    stsz_size: Option<u32>,
    chunk_offset: Option<u64>,
    co64: bool,
    duplicate_stsd: bool,
    /// Remplace `stts` par une unique entrée de ce nombre d'échantillons.
    stts_count: Option<u32>,
    /// Remplace l'identifiant `tkhd` (par défaut : rang + 1).
    track_id: Option<u32>,
    omit_mdhd: bool,
    omit_stsz: bool,
    /// `stz2` à la place de `stsz`.
    stz2: bool,
    /// Nombre d'entrées déclaré (tables tronquées) pour `stts`, `stsc` et `stco`.
    stts_declared: Option<u32>,
    stsc_declared: Option<u32>,
    stco_declared: Option<u32>,
    /// `stco` ET `co64` dans le même `stbl`.
    both_chunk_boxes: bool,
}

/// « fra » en ISO 639-2 sur trois fois cinq bits.
const FRA: u16 = (((b'f' - 0x60) as u16) << 10) | (((b'r' - 0x60) as u16) << 5) | (b'a' - 0x60) as u16;

fn tx3g_trak(samples: Vec<(u32, Vec<u8>)>) -> Trak {
    Trak {
        handler: *b"sbtl",
        entry: *b"tx3g",
        packed_lang: FRA,
        name: b"ZZ-TEST-francais\0".to_vec(),
        timescale: 1000,
        samples,
        stsz_count: None,
        stsz_size: None,
        chunk_offset: None,
        co64: false,
        duplicate_stsd: false,
        stts_count: None,
        track_id: None,
        omit_mdhd: false,
        omit_stsz: false,
        stz2: false,
        stts_declared: None,
        stsc_declared: None,
        stco_declared: None,
        both_chunk_boxes: false,
    }
}

fn three_samples() -> Vec<(u32, Vec<u8>)> {
    vec![(1000, tx3g_sample("ZZ-TEST-un")), (2000, tx3g_sample("ZZ-TEST-deux")), (500, tx3g_sample("ZZ-TEST-trois"))]
}

fn video_trak() -> Trak {
    let mut t = tx3g_trak(vec![(1000, vec![0u8; 4])]);
    t.handler = *b"vide";
    t.entry = *b"avc1";
    t
}

fn build_trak(t: &Trak, rank: usize, data_offset: u64) -> Vec<u8> {
    let mut mdhd = vec![0u8; 8];
    mdhd.extend_from_slice(&t.timescale.to_be_bytes());
    mdhd.extend_from_slice(&[0u8; 4]);
    mdhd.extend_from_slice(&t.packed_lang.to_be_bytes());
    mdhd.extend_from_slice(&[0, 0]);
    let mut hdlr_body = vec![0u8; 4];
    hdlr_body.extend_from_slice(&t.handler);
    hdlr_body.extend_from_slice(&[0u8; 12]);
    hdlr_body.extend_from_slice(&t.name);
    let mut stsd_body = u32s(&[1]);
    stsd_body.extend_from_slice(&mp4_box(&t.entry, &[0u8; 8]));
    let stsd = full_box(b"stsd", &stsd_body);
    let count = u32::try_from(t.samples.len()).unwrap();
    let stts_body = match t.stts_count {
        Some(forced) => u32s(&[1, forced, 1000]),
        None => {
            let mut b = u32s(&[count]);
            for (delta, _) in &t.samples {
                b.extend_from_slice(&u32s(&[1, *delta]));
            }
            b
        }
    };
    let stts_body = match t.stts_declared {
        Some(declared) => [u32s(&[declared]), stts_body.get(4..).unwrap().to_vec()].concat(),
        None => stts_body,
    };
    let stts = full_box(b"stts", &stts_body);
    let mut stsz_body = u32s(&[t.stsz_size.unwrap_or(0), t.stsz_count.unwrap_or(count)]);
    if t.stsz_size.is_none() {
        for (_, data) in &t.samples {
            stsz_body.extend_from_slice(&u32s(&[u32::try_from(data.len()).unwrap()]));
        }
    }
    let stsz = full_box(if t.stz2 { b"stz2" } else { b"stsz" }, &stsz_body);
    let spc = t.stsz_count.unwrap_or(count).max(1);
    let stsc = full_box(b"stsc", &u32s(&[t.stsc_declared.unwrap_or(1), 1, spc, 1]));
    let offset = t.chunk_offset.unwrap_or(data_offset);
    let chunks = if t.co64 {
        let mut b = u32s(&[1]);
        b.extend_from_slice(&offset.to_be_bytes());
        full_box(b"co64", &b)
    } else {
        full_box(
            b"stco",
            &[u32s(&[t.stco_declared.unwrap_or(1)]), u32s(&[u32::try_from(offset).unwrap_or(u32::MAX)])].concat(),
        )
    };
    let mut stbl_body = stsd.clone();
    if t.duplicate_stsd {
        stbl_body.extend_from_slice(&stsd);
    }
    for part in [&stts, &stsz, &stsc, &chunks] {
        if t.omit_stsz && std::ptr::eq(part, &stsz) {
            continue;
        }
        stbl_body.extend_from_slice(part);
    }
    if t.both_chunk_boxes {
        let mut co64 = u32s(&[1]);
        co64.extend_from_slice(&offset.to_be_bytes());
        stbl_body.extend_from_slice(&full_box(b"co64", &co64));
    }
    let minf = mp4_box(b"minf", &mp4_box(b"stbl", &stbl_body));
    let mut mdia_body = if t.omit_mdhd { Vec::new() } else { full_box(b"mdhd", &mdhd) };
    mdia_body.extend_from_slice(&full_box(b"hdlr", &hdlr_body));
    mdia_body.extend_from_slice(&minf);
    let id = t.track_id.unwrap_or_else(|| u32::try_from(rank + 1).unwrap());
    let tkhd = full_box(b"tkhd", &[u32s(&[0, 0, id, 0, 0])].concat());
    mp4_box(b"trak", &[tkhd, mp4_box(b"mdia", &mdia_body)].concat())
}

/// Fichier : ftyp, mdat (échantillons de toutes les pistes à la suite), moov.
fn build_mp4(traks: &[Trak], extra_moov: &[u8]) -> Vec<u8> {
    let ftyp = mp4_box(b"ftyp", b"isom\0\0\0\0isom");
    let mut mdat_payload = Vec::new();
    let mut offsets = Vec::new();
    let base = u64::try_from(ftyp.len() + 8).unwrap();
    for t in traks {
        offsets.push(base + u64::try_from(mdat_payload.len()).unwrap());
        for (_, data) in &t.samples {
            mdat_payload.extend_from_slice(data);
        }
    }
    let mut moov_body = extra_moov.to_vec();
    for (rank, (t, off)) in traks.iter().zip(&offsets).enumerate() {
        moov_body.extend_from_slice(&build_trak(t, rank, *off));
    }
    let mut file = ftyp;
    file.extend_from_slice(&mp4_box(b"mdat", &mdat_payload));
    file.extend_from_slice(&mp4_box(b"moov", &moov_body));
    file
}

fn read(file: Vec<u8>, track_id: u32) -> Result<Vec<TextSample>, DemuxError> {
    read_text_samples(Cursor::new(file), track_id)
}

#[test]
fn st8_1_given_langue_indeterminee_when_listee_then_absente() {
    let mut sub = tx3g_trak(three_samples());
    sub.packed_lang = 0x55C4; // « und »
    let tracks = list_text_tracks(Cursor::new(build_mp4(&[sub], &[]))).unwrap();
    assert_eq!(tracks[0].language, None);
}

#[test]
fn st8_2_given_echantillon_vide_when_lu_then_rendu_tel_quel_pour_l_analyseur() {
    let file = build_mp4(&[tx3g_trak(vec![(1000, tx3g_sample(""))])], &[]);
    let samples = read(file, 1).unwrap();
    assert_eq!(samples.len(), 1);
    assert_eq!(samples[0].data, vec![0, 0]);
}

#[test]
fn st8_4_given_autre_entree_texte_when_lue_then_non_prise_en_charge() {
    for entry in [*b"wvtt", *b"text", *b"stpp", *b"subp"] {
        let mut sub = tx3g_trak(three_samples());
        sub.entry = entry;
        let file = build_mp4(&[sub], &[]);
        assert_eq!(list_text_tracks(Cursor::new(file.clone())).unwrap()[0].format, TextFormat::Unsupported);
        assert_eq!(read(file, 1), Err(DemuxError::UnsupportedCodec), "{entry:?}");
    }
}

#[test]
fn st8_2_given_piste_video_ou_indice_absent_when_lue_then_refus_type() {
    let file = build_mp4(&[video_trak(), tx3g_trak(three_samples())], &[]);
    assert_eq!(read(file.clone(), 1), Err(DemuxError::UnsupportedCodec));
    assert_eq!(read(file, 7), Err(DemuxError::UnsupportedCodec));
}

#[test]
fn st8_3_given_plus_de_50_000_echantillons_when_lue_then_plafond() {
    let mut sub = tx3g_trak(three_samples());
    sub.stsz_size = Some(2);
    sub.stsz_count = Some(50_001);
    sub.stts_count = Some(50_001);
    assert_eq!(read(build_mp4(&[sub], &[]), 1), Err(DemuxError::IndexTooLarge));
}

#[test]
fn st8_3_given_mp4_complet_50_001_echantillons_when_read_text_samples_then_rejet_amont_max_text_samples() {
    // MP4 coherent en tout point (mdat de 100 002 octets <= 8 Mio, stts/stsc/stco valides, duree 50 001 s <= 7 j)
    // sauf le nombre d'echantillons qui depasse MAX_TEXT_SAMPLES (50 000).
    let mut sub = tx3g_trak(vec![(1000, vec![0u8; 50_001 * 2])]);
    sub.stsz_size = Some(2);
    sub.stsz_count = Some(50_001);
    sub.stts_count = Some(50_001);
    assert_eq!(read_text_samples(Cursor::new(build_mp4(&[sub], &[])), 1), Err(DemuxError::IndexTooLarge));
}

#[test]
fn st8_3_given_stco_hors_du_fichier_when_lue_then_refus_type() {
    let mut sub = tx3g_trak(three_samples());
    sub.chunk_offset = Some(4_000_000_000);
    assert_eq!(read(build_mp4(&[sub], &[]), 1), Err(DemuxError::SampleOutOfBounds));
    let mut sub = tx3g_trak(three_samples());
    sub.co64 = true;
    sub.chunk_offset = Some(u64::MAX - 3);
    assert_eq!(read(build_mp4(&[sub], &[]), 1), Err(DemuxError::SampleOutOfBounds));
}

#[test]
fn st8_3_given_echantillon_de_64_kio_plus_un_when_lue_then_plafond_et_64_kio_passe() {
    let over = tx3g_trak(vec![(1000, vec![0u8; 64 * 1024 + 1])]);
    assert_eq!(read(build_mp4(&[over], &[]), 1), Err(DemuxError::PacketTooLarge));
    let exact = tx3g_trak(vec![(1000, vec![0u8; 64 * 1024])]);
    assert_eq!(read(build_mp4(&[exact], &[]), 1).unwrap()[0].data.len(), 64 * 1024);
}

#[test]
fn st8_3_given_stts_incoherent_when_lue_then_table_incomplete() {
    let mut sub = tx3g_trak(three_samples());
    sub.stts_count = Some(5);
    assert_eq!(read(build_mp4(&[sub], &[]), 1), Err(DemuxError::IncompleteSampleTable));
}

#[test]
fn st8_3_given_horloge_nulle_when_listee_then_refus_type() {
    let mut sub = tx3g_trak(three_samples());
    sub.timescale = 0;
    assert_eq!(list_text_tracks(Cursor::new(build_mp4(&[sub], &[]))).unwrap_err(), DemuxError::ZeroTimescale);
}

#[test]
fn st8_3_given_fichier_fragmente_when_lu_then_refus_type() {
    let file = build_mp4(&[tx3g_trak(three_samples())], &mp4_box(b"mvex", &[]));
    assert_eq!(read(file, 1), Err(DemuxError::FragmentedMov));
}

#[test]
fn st8_3_given_fichier_non_iso_ou_vide_when_lu_then_refus_type_sans_panique() {
    assert!(list_text_tracks(Cursor::new(Vec::<u8>::new())).is_err());
    assert_eq!(
        list_text_tracks(Cursor::new(b"ZZ-TEST-pas-un-mp4-du-tout".to_vec())).unwrap_err(),
        DemuxError::NotIsoBmff
    );
}

#[test]
fn st8_3_given_fichier_tronque_a_chaque_octet_when_lu_then_jamais_de_panique() {
    let file = build_mp4(&[video_trak(), tx3g_trak(three_samples())], &[]);
    for cut in 0..file.len() {
        let part = file.get(..cut).unwrap().to_vec();
        let _ = list_text_tracks(Cursor::new(part.clone()));
        let _ = read(part, 2);
    }
}

#[test]
fn st8_3_given_65_pistes_when_listee_then_plafond() {
    let traks: Vec<Trak> = (0..65).map(|_| tx3g_trak(three_samples())).collect();
    assert_eq!(list_text_tracks(Cursor::new(build_mp4(&traks, &[]))).unwrap_err(), DemuxError::TooManyTracks);
}

#[test]
fn st8_3_given_total_de_plus_de_8_mio_when_lue_then_plafond() {
    let big = tx3g_sample(&"x".repeat(60_000));
    let sub = tx3g_trak((0..150).map(|_| (1000, big.clone())).collect());
    assert_eq!(read(build_mp4(&[sub], &[]), 1), Err(DemuxError::IndexTooLarge));
}

#[test]
fn st8_1_given_film_de_reference_when_liste_then_piste_tx3g_apres_la_video_avec_langue_et_titre() {
    let tracks = list_text_tracks(Cursor::new(reference_mp4_tx3g())).unwrap();
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].track_id, 2, "identifiant `tkhd` de la piste (la vidéo a le 1)");
    assert_eq!(tracks[0].format, TextFormat::Tx3g);
    assert_eq!(tracks[0].language, Some(*b"fra"));
    assert_eq!(tracks[0].title.as_str(), "ZZ-TEST sous-titres");
}

#[test]
fn st8_2_given_film_de_reference_when_lu_then_echantillons_minutes_dans_l_ordre() {
    for file in [reference_mp4_tx3g(), reference_mp4_tx3g_co64()] {
        let samples = read(file, 2).unwrap();
        let times: Vec<(i64, i64)> = samples.iter().map(|s| (s.start_us, s.end_us)).collect();
        assert_eq!(times, vec![(0, 1_500_000), (1_500_000, 4_000_000), (4_000_000, 6_000_000)]);
        assert_eq!(samples[0].data, corpus_tx3g_sample("ZZ-TEST Bonjour"));
        assert_eq!(samples[2].data, corpus_tx3g_sample("ZZ-TEST Fin"));
    }
}

#[test]
fn st8_4_given_film_clcp_when_liste_then_non_pris_en_charge_et_jamais_lu() {
    let file = reference_mp4_clcp();
    let tracks = list_text_tracks(Cursor::new(file.clone())).unwrap();
    assert_eq!(tracks[0].format, TextFormat::Unsupported);
    assert_eq!(read(file, tracks[0].track_id), Err(DemuxError::UnsupportedCodec));
}

#[test]
fn st8_3_given_cas_hostiles_de_st21_when_lus_then_refus_types_sans_panique() {
    for (name, file) in mp4_hostile_cases() {
        let expected = match name {
            "ZZ-TEST-stsz-10m.mp4" => DemuxError::IndexTooLarge,
            "ZZ-TEST-stco-hors-fichier.mp4" => DemuxError::SampleOutOfBounds,
            "ZZ-TEST-echantillon-100mio.mp4" => DemuxError::PacketTooLarge,
            "ZZ-TEST-stsd-double.mp4" => DemuxError::DuplicateBox,
            other => panic!("cas hostile inattendu : {other}"),
        };
        assert_eq!(read(file, 2), Err(expected), "{name}");
    }
}

#[test]
fn st8_3_given_stsd_en_double_when_listee_then_refus_type() {
    let (_, file) = mp4_hostile_cases().into_iter().find(|(name, _)| name.contains("stsd-double")).unwrap();
    assert_eq!(list_text_tracks(Cursor::new(file)).unwrap_err(), DemuxError::DuplicateBox);
}

fn find(haystack: &[u8], needle: &[u8]) -> usize {
    haystack.windows(needle.len()).position(|w| w == needle).unwrap()
}

#[test]
fn st8_2_given_mvex_apres_les_trak_when_lu_ou_liste_then_refus_type_dans_les_deux_cas() {
    let file = build_mp4(&[video_trak(), tx3g_trak(three_samples())], &[]);
    // `mvex` ajouté À LA FIN de moov (cas normal ISO BMFF), après les trak : la taille de moov est recalculée.
    let moov_at = find(&file, b"moov") - 4;
    let mut fragmented = file.get(..moov_at).unwrap().to_vec();
    let moov_body = file.get(moov_at + 8..).unwrap();
    fragmented.extend_from_slice(&mp4_box(b"moov", &[moov_body, &mp4_box(b"mvex", &[])].concat()));
    assert_eq!(list_text_tracks(Cursor::new(fragmented.clone())).unwrap_err(), DemuxError::FragmentedMov);
    assert_eq!(read(fragmented, 2), Err(DemuxError::FragmentedMov));
}

#[test]
fn st8_2_given_deux_pistes_de_meme_track_id_when_lues_then_refus_type() {
    let mut a = tx3g_trak(three_samples());
    a.track_id = Some(5);
    let mut b = tx3g_trak(three_samples());
    b.track_id = Some(5);
    let file = build_mp4(&[a, b], &[]);
    assert_eq!(list_text_tracks(Cursor::new(file.clone())).unwrap_err(), DemuxError::DuplicateBox);
    assert_eq!(read(file, 5), Err(DemuxError::DuplicateBox));
    // Doublon avec une piste vidéo.
    let mut sub = tx3g_trak(three_samples());
    sub.track_id = Some(1);
    let file = build_mp4(&[video_trak(), sub], &[]);
    assert_eq!(read(file, 1), Err(DemuxError::DuplicateBox));
}

#[test]
fn st8_2_given_track_id_when_lue_then_la_piste_designee_et_pas_le_rang() {
    let mut first = tx3g_trak(vec![(1000, tx3g_sample("ZZ-TEST-premiere"))]);
    first.track_id = Some(30);
    let mut second = tx3g_trak(vec![(1000, tx3g_sample("ZZ-TEST-seconde"))]);
    second.track_id = Some(10);
    let file = build_mp4(&[first, second], &[]);
    let ids: Vec<u32> = list_text_tracks(Cursor::new(file.clone())).unwrap().iter().map(|t| t.track_id).collect();
    assert_eq!(ids, vec![30, 10]);
    assert_eq!(read(file.clone(), 10).unwrap()[0].data, tx3g_sample("ZZ-TEST-seconde"));
    assert_eq!(read(file.clone(), 30).unwrap()[0].data, tx3g_sample("ZZ-TEST-premiere"));
    assert_eq!(read(file, 1), Err(DemuxError::UnsupportedCodec), "un rang n'est pas un identifiant");
}

#[test]
fn st8_2_given_track_id_nul_sur_piste_texte_when_listee_then_refus_type() {
    let mut sub = tx3g_trak(three_samples());
    sub.track_id = Some(0);
    assert_eq!(list_text_tracks(Cursor::new(build_mp4(&[sub], &[]))).unwrap_err(), DemuxError::IncompleteSampleTable);
}

#[test]
fn st8_3_given_piste_texte_sans_mdhd_when_lue_ou_listee_then_horloge_nulle() {
    let mut sub = tx3g_trak(three_samples());
    sub.omit_mdhd = true;
    let file = build_mp4(&[sub], &[]);
    assert_eq!(list_text_tracks(Cursor::new(file.clone())).unwrap_err(), DemuxError::ZeroTimescale);
    assert_eq!(read(file, 1), Err(DemuxError::ZeroTimescale));
}

#[test]
fn st8_3_given_stbl_sans_stsz_ou_avec_stz2_when_lu_then_table_incomplete() {
    let mut none = tx3g_trak(three_samples());
    none.omit_stsz = true;
    assert_eq!(read(build_mp4(&[none], &[]), 1), Err(DemuxError::IncompleteSampleTable));
    let mut compact = tx3g_trak(three_samples());
    compact.stz2 = true;
    assert_eq!(read(build_mp4(&[compact], &[]), 1), Err(DemuxError::IncompleteSampleTable));
}

#[test]
fn st8_3_given_stsz_fixe_de_50_001_a_100_001_when_lue_then_plafond_avant_allocation() {
    for count in [50_001u32, 75_000, 100_000, 100_001] {
        let mut sub = tx3g_trak(three_samples());
        sub.stsz_size = Some(2);
        sub.stsz_count = Some(count);
        sub.stts_count = Some(count);
        assert_eq!(read(build_mp4(&[sub], &[]), 1), Err(DemuxError::IndexTooLarge), "{count}");
    }
}

#[test]
fn st8_3_given_stsz_fixe_dont_le_total_depasse_8_mio_when_lue_then_plafond() {
    let mut sub = tx3g_trak(three_samples());
    sub.stsz_size = Some(64 * 1024);
    sub.stsz_count = Some(129); // 129 x 64 Kio > 8 Mio
    sub.stts_count = Some(129);
    assert_eq!(read(build_mp4(&[sub], &[]), 1), Err(DemuxError::IndexTooLarge));
}

#[test]
fn st8_3_given_tables_tronquees_a_100_000_entrees_when_lues_then_boite_trop_courte() {
    let mut stts = tx3g_trak(three_samples());
    stts.stts_declared = Some(100_000);
    assert_eq!(read(build_mp4(&[stts], &[]), 1), Err(DemuxError::BoxTooShort));
    let mut stsc = tx3g_trak(three_samples());
    stsc.stsc_declared = Some(100_000);
    assert_eq!(read(build_mp4(&[stsc], &[]), 1), Err(DemuxError::BoxTooShort));
    let mut stco = tx3g_trak(three_samples());
    stco.stco_declared = Some(100_000);
    assert_eq!(read(build_mp4(&[stco], &[]), 1), Err(DemuxError::BoxTooShort));
    // co64 : le nombre d'entrées déclaré est patché.
    let mut co64 = tx3g_trak(three_samples());
    co64.co64 = true;
    let file = build_mp4(&[co64], &[]);
    let at = find(&file, b"co64") + 4 + 4;
    let mut patched = file;
    patched.get_mut(at..at + 4).unwrap().copy_from_slice(&100_000u32.to_be_bytes());
    assert_eq!(read(patched, 1), Err(DemuxError::BoxTooShort));
    // stsz en table tronquée (moins de 50 000 entrées déclarées : le plafond ne l'écarte pas).
    let file = build_mp4(&[tx3g_trak(three_samples())], &[]);
    let at = find(&file, b"stsz") + 4 + 4 + 4;
    let mut patched = file;
    patched.get_mut(at..at + 4).unwrap().copy_from_slice(&40_000u32.to_be_bytes());
    assert_eq!(read(patched, 1), Err(DemuxError::BoxTooShort));
}

#[test]
fn st8_3_given_stts_hostile_when_lue_then_horodatage_hors_bornes_refuse() {
    // Deux échantillons de 4 000 000 000 ticks à 1 tick par seconde : 4 milliards de secondes.
    let mut sub = tx3g_trak(vec![(4_000_000_000, tx3g_sample("a")), (4_000_000_000, tx3g_sample("b"))]);
    sub.timescale = 1;
    assert_eq!(read(build_mp4(&[sub], &[]), 1), Err(DemuxError::TimestampOutOfRange));
    // Début valide (juste sous 7 jours) mais fin au-delà : la fin est bornée aussi.
    let mut sub = tx3g_trak(vec![(604_000_000, tx3g_sample("a")), (604_000_000, tx3g_sample("b"))]);
    sub.timescale = 1000;
    assert_eq!(read(build_mp4(&[sub], &[]), 1), Err(DemuxError::TimestampOutOfRange));
}

#[test]
fn st8_3_given_stco_et_co64_ensemble_when_lue_then_doublon_refuse() {
    let mut sub = tx3g_trak(three_samples());
    sub.both_chunk_boxes = true;
    assert_eq!(read(build_mp4(&[sub], &[]), 1), Err(DemuxError::DuplicateBox));
}

#[test]
fn st8_3_given_boites_de_taille_0_1_ou_inferieure_a_8_when_lues_then_erreur_typee_sans_panique() {
    let file = build_mp4(&[video_trak(), tx3g_trak(three_samples())], &[]);
    let kinds: [&[u8; 4]; 13] = [
        b"moov", b"trak", b"mdia", b"minf", b"stbl", b"stsz", b"stts", b"stsc", b"stco", b"stsd", b"tkhd", b"hdlr",
        b"mdhd",
    ];
    for kind in kinds {
        let size_at = find(&file, kind) - 4;
        for size in [0u32, 1, 4, 7] {
            let mut patched = file.clone();
            patched.get_mut(size_at..size_at + 4).unwrap().copy_from_slice(&size.to_be_bytes());
            let _ = list_text_tracks(Cursor::new(patched.clone()));
            let _ = read(patched, 2);
        }
    }
    // Taille 4 (< 8) sur un en-tête de premier niveau : InvalidBoxSize.
    let at = find(&file, b"mdat") - 4;
    let mut patched = file.clone();
    patched.get_mut(at..at + 4).unwrap().copy_from_slice(&4u32.to_be_bytes());
    assert_eq!(list_text_tracks(Cursor::new(patched)).unwrap_err(), DemuxError::InvalidBoxSize);
    // `mdat` de taille 0 : il s'étend jusqu'à la fin et avale `moov`.
    let mut patched = file;
    patched.get_mut(at..at + 4).unwrap().copy_from_slice(&0u32.to_be_bytes());
    assert_eq!(list_text_tracks(Cursor::new(patched)).unwrap_err(), DemuxError::MissingMoov);
}

#[test]
fn st8_3_given_imbrication_au_dela_de_la_profondeur_maximale_when_lue_then_refus_type() {
    let mut nested = mp4_box(b"free", &[]);
    for _ in 0..40 {
        nested = mp4_box(b"udta", &nested);
    }
    let file = build_mp4(&[tx3g_trak(three_samples())], &nested);
    assert_eq!(list_text_tracks(Cursor::new(file)).unwrap_err(), DemuxError::NestingTooDeep);
}
