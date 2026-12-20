//! Tests TDD de la lecture des échantillons de sous-titres MP4 (lot ST.8 : critères 8.1 à 8.4).
//!
//! Les octets d'essai sont écrits en ligne (données fictives `ZZ-TEST-*`) : le lot ST.21 (`corpus_subtitles.rs`)
//! n'est pas encore fusionné ; ils seront remplacés par ses constructeurs avant la relecture.

use std::io::Cursor;

use utsushi_analyze::DemuxError;
use utsushi_analyze::demux_mov_text::{TextFormat, TextSample, list_text_tracks, read_text_samples};
use utsushi_ipc::ErrorCode;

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

fn build_trak(t: &Trak, data_offset: u64) -> Vec<u8> {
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
    let stts = full_box(b"stts", &stts_body);
    let mut stsz_body = u32s(&[t.stsz_size.unwrap_or(0), t.stsz_count.unwrap_or(count)]);
    if t.stsz_size.is_none() {
        for (_, data) in &t.samples {
            stsz_body.extend_from_slice(&u32s(&[u32::try_from(data.len()).unwrap()]));
        }
    }
    let stsz = full_box(b"stsz", &stsz_body);
    let spc = t.stsz_count.unwrap_or(count).max(1);
    let stsc = full_box(b"stsc", &u32s(&[1, 1, spc, 1]));
    let offset = t.chunk_offset.unwrap_or(data_offset);
    let chunks = if t.co64 {
        let mut b = u32s(&[1]);
        b.extend_from_slice(&offset.to_be_bytes());
        full_box(b"co64", &b)
    } else {
        full_box(b"stco", &[u32s(&[1]), u32s(&[u32::try_from(offset).unwrap_or(u32::MAX)])].concat())
    };
    let mut stbl_body = stsd.clone();
    if t.duplicate_stsd {
        stbl_body.extend_from_slice(&stsd);
    }
    for part in [&stts, &stsz, &stsc, &chunks] {
        stbl_body.extend_from_slice(part);
    }
    let minf = mp4_box(b"minf", &mp4_box(b"stbl", &stbl_body));
    let mut mdia_body = full_box(b"mdhd", &mdhd);
    mdia_body.extend_from_slice(&full_box(b"hdlr", &hdlr_body));
    mdia_body.extend_from_slice(&minf);
    mp4_box(b"trak", &mp4_box(b"mdia", &mdia_body))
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
    for (t, off) in traks.iter().zip(&offsets) {
        moov_body.extend_from_slice(&build_trak(t, *off));
    }
    let mut file = ftyp;
    file.extend_from_slice(&mp4_box(b"mdat", &mdat_payload));
    file.extend_from_slice(&mp4_box(b"moov", &moov_body));
    file
}

fn read(file: Vec<u8>, index: u32) -> Result<Vec<TextSample>, DemuxError> {
    read_text_samples(Cursor::new(file), index)
}

#[test]
fn st8_1_given_piste_tx3g_when_listee_then_format_langue_et_titre_assaini() {
    let mut sub = tx3g_trak(three_samples());
    sub.name = "ZZ-TEST-fr\u{202E}ançais\0".as_bytes().to_vec();
    let file = build_mp4(&[video_trak(), sub], &[]);
    let tracks = list_text_tracks(Cursor::new(file)).unwrap();
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].index, 1, "l'indice est le rang de la piste dans moov");
    assert_eq!(tracks[0].format, TextFormat::Tx3g);
    assert_eq!(tracks[0].language, Some(*b"fra"));
    assert_eq!(tracks[0].title.as_str(), "ZZ-TEST-français");
}

#[test]
fn st8_1_given_langue_indeterminee_when_listee_then_absente() {
    let mut sub = tx3g_trak(three_samples());
    sub.packed_lang = 0x55C4; // « und »
    let tracks = list_text_tracks(Cursor::new(build_mp4(&[sub], &[]))).unwrap();
    assert_eq!(tracks[0].language, None);
}

#[test]
fn st8_2_given_piste_choisie_when_lue_then_echantillons_minutes_dans_l_ordre() {
    let samples = read(build_mp4(&[video_trak(), tx3g_trak(three_samples())], &[]), 1).unwrap();
    let times: Vec<(i64, i64)> = samples.iter().map(|s| (s.start_us, s.end_us)).collect();
    assert_eq!(times, vec![(0, 1_000_000), (1_000_000, 3_000_000), (3_000_000, 3_500_000)]);
    assert_eq!(samples[0].data, tx3g_sample("ZZ-TEST-un"));
    assert_eq!(samples[2].data, tx3g_sample("ZZ-TEST-trois"));
}

#[test]
fn st8_2_given_co64_when_lue_then_memes_echantillons() {
    let mut sub = tx3g_trak(three_samples());
    sub.co64 = true;
    let samples = read(build_mp4(&[sub], &[]), 0).unwrap();
    assert_eq!(samples.len(), 3);
    assert_eq!(samples[1].data, tx3g_sample("ZZ-TEST-deux"));
}

#[test]
fn st8_2_given_echantillon_vide_when_lu_then_rendu_tel_quel_pour_l_analyseur() {
    let file = build_mp4(&[tx3g_trak(vec![(1000, tx3g_sample(""))])], &[]);
    let samples = read(file, 0).unwrap();
    assert_eq!(samples.len(), 1);
    assert_eq!(samples[0].data, vec![0, 0]);
}

#[test]
fn st8_4_given_piste_clcp_when_listee_then_reperee_non_prise_en_charge_et_jamais_lue() {
    let mut cc = tx3g_trak(three_samples());
    cc.handler = *b"clcp";
    cc.entry = *b"c608";
    let file = build_mp4(&[cc], &[]);
    let tracks = list_text_tracks(Cursor::new(file.clone())).unwrap();
    assert_eq!(tracks[0].format, TextFormat::Unsupported);
    assert_eq!(read(file, 0), Err(DemuxError::UnsupportedCodec));
}

#[test]
fn st8_4_given_autre_entree_texte_when_lue_then_non_prise_en_charge() {
    for entry in [*b"wvtt", *b"text", *b"stpp", *b"subp"] {
        let mut sub = tx3g_trak(three_samples());
        sub.entry = entry;
        let file = build_mp4(&[sub], &[]);
        assert_eq!(list_text_tracks(Cursor::new(file.clone())).unwrap()[0].format, TextFormat::Unsupported);
        assert_eq!(read(file, 0), Err(DemuxError::UnsupportedCodec), "{entry:?}");
    }
}

#[test]
fn st8_2_given_piste_video_ou_indice_absent_when_lue_then_refus_type() {
    let file = build_mp4(&[video_trak(), tx3g_trak(three_samples())], &[]);
    assert_eq!(read(file.clone(), 0), Err(DemuxError::UnsupportedCodec));
    assert_eq!(read(file, 7), Err(DemuxError::UnsupportedCodec));
}

#[test]
fn st8_3_given_stsz_de_10_millions_when_lue_then_plafond_avant_toute_allocation() {
    let mut sub = tx3g_trak(three_samples());
    sub.stsz_count = Some(10_000_000);
    let err = read(build_mp4(&[sub], &[]), 0).unwrap_err();
    assert_eq!(err, DemuxError::IndexTooLarge);
    assert_eq!(err.code(), ErrorCode::LimitExceeded);
}

#[test]
fn st8_3_given_plus_de_50_000_echantillons_when_lue_then_plafond() {
    let mut sub = tx3g_trak(three_samples());
    sub.stsz_size = Some(2);
    sub.stsz_count = Some(50_001);
    sub.stts_count = Some(50_001);
    assert_eq!(read(build_mp4(&[sub], &[]), 0), Err(DemuxError::IndexTooLarge));
}

#[test]
fn st8_3_given_stco_hors_du_fichier_when_lue_then_refus_type() {
    let mut sub = tx3g_trak(three_samples());
    sub.chunk_offset = Some(4_000_000_000);
    assert_eq!(read(build_mp4(&[sub], &[]), 0), Err(DemuxError::SampleOutOfBounds));
    let mut sub = tx3g_trak(three_samples());
    sub.co64 = true;
    sub.chunk_offset = Some(u64::MAX - 3);
    assert_eq!(read(build_mp4(&[sub], &[]), 0), Err(DemuxError::SampleOutOfBounds));
}

#[test]
fn st8_3_given_echantillon_de_100_mio_when_lue_then_refus_sans_allouer() {
    let mut sub = tx3g_trak(three_samples());
    sub.stsz_size = Some(100 * 1024 * 1024);
    sub.stsz_count = Some(3);
    assert_eq!(read(build_mp4(&[sub], &[]), 0), Err(DemuxError::PacketTooLarge));
}

#[test]
fn st8_3_given_echantillon_de_64_kio_plus_un_when_lue_then_plafond_et_64_kio_passe() {
    let over = tx3g_trak(vec![(1000, vec![0u8; 64 * 1024 + 1])]);
    assert_eq!(read(build_mp4(&[over], &[]), 0), Err(DemuxError::PacketTooLarge));
    let exact = tx3g_trak(vec![(1000, vec![0u8; 64 * 1024])]);
    assert_eq!(read(build_mp4(&[exact], &[]), 0).unwrap()[0].data.len(), 64 * 1024);
}

#[test]
fn st8_3_given_stsd_en_double_when_lue_then_refus_type() {
    let mut sub = tx3g_trak(three_samples());
    sub.duplicate_stsd = true;
    let file = build_mp4(&[sub], &[]);
    assert_eq!(read(file.clone(), 0), Err(DemuxError::DuplicateBox));
    assert_eq!(list_text_tracks(Cursor::new(file)).unwrap_err(), DemuxError::DuplicateBox);
}

#[test]
fn st8_3_given_stts_incoherent_when_lue_then_table_incomplete() {
    let mut sub = tx3g_trak(three_samples());
    sub.stts_count = Some(5);
    assert_eq!(read(build_mp4(&[sub], &[]), 0), Err(DemuxError::IncompleteSampleTable));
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
    assert_eq!(read(file, 0), Err(DemuxError::FragmentedMov));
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
        let _ = read(part, 1);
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
    assert_eq!(read(build_mp4(&[sub], &[]), 0), Err(DemuxError::IndexTooLarge));
}
