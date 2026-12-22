//! Tests TDD du branchement MKV et MP4 sur `TrackData` (lot ST.7b).
//!
//! Couvre le branchement `read_container_subtitle_track` -> `serve_subtitles_tracks` :
//! MKV texte (SRT, ASS), MKV PGS, MKV compresse zlib, MKV partiel, MP4 tx3g (dont `track_ID`
//! `tkhd` non contigu distinct du rang), piste inconnue/forgee/video, conteneur inconnu et
//! plafonds cumules ST.9. Donnees fictives `ZZ-TEST-*` uniquement.

use std::io::Cursor;

use utsushi_analyze::corpus_mkv::{
    SynthSubtitleTrack, SynthVideoTrack, avcc_high_8_bit, ebml_elem, ebml_elem_declared_size, ebml_header, ebml_uint,
    make_block_payload, make_header_strip_encoding, make_info, make_subtitle_track_entry, make_video_track_entry,
};
use utsushi_analyze::corpus_subtitles::{
    ASS_CODEC_PRIVATE, MkvSubtitleBlock, MkvSubtitleTrack, build_mkv_subtitles, reference_mkv_compressed,
    reference_mkv_subtitles, reference_mp4_clcp, reference_mp4_tx3g, reference_mp4_tx3g_sample_100mib,
};
use utsushi_analyze::{read_container_subtitle_track, serve_subtitles_tracks};
use utsushi_ipc::{Codec, ErrorCode, Message, Role, SubtitleCue, encode_frame, read_message};

fn frames(messages: &[Message]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for message in messages {
        encode_frame(message, &mut bytes).expect("trame valide");
    }
    bytes
}

fn sent(output: &[u8]) -> Vec<Message> {
    let mut reader = output;
    let mut messages = Vec::new();
    while let Some(message) = read_message(&mut reader).expect("sortie lisible") {
        messages.push(message);
    }
    messages
}

fn serve_container(messages: &[Message], file: Vec<u8>) -> Vec<Message> {
    let input = frames(messages);
    let mut output = Vec::new();
    serve_subtitles_tracks(
        &mut input.as_slice(),
        &mut output,
        |_| Ok(Cursor::new(file)),
        read_container_subtitle_track,
    )
    .expect("session servie");
    sent(&output)
}

fn open_track(track_id: u32, hint: Codec) -> Vec<Message> {
    vec![
        Message::Hello { role: Role::Main },
        Message::OpenSubtitles { epoch: 1, file_handle: 7, aux_handle: 0, track_id, format_hint: hint },
    ]
}

fn cues_of(messages: &[Message]) -> Vec<SubtitleCue> {
    messages
        .iter()
        .filter_map(|m| match m {
            Message::SubtitleCues { cues, .. } => Some(cues.clone()),
            _ => None,
        })
        .flatten()
        .collect()
}

fn error_of(messages: &[Message]) -> Option<ErrorCode> {
    messages.iter().find_map(|m| match m {
        Message::Error { code } => Some(*code),
        _ => None,
    })
}

// ---- Constructeur MP4 minimal avec `track_ID` `tkhd` personnalise ------------------------------------------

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

fn tx3g_bytes(text: &str) -> Vec<u8> {
    let mut out = u16::try_from(text.len()).unwrap().to_be_bytes().to_vec();
    out.extend_from_slice(text.as_bytes());
    out
}

/// MP4 avec une piste video (`track_ID = 1`) et des pistes `tx3g` aux `(track_id, texte)` choisis.
fn build_mp4_with_track_ids(tracks: &[(u32, &str)]) -> Vec<u8> {
    let ftyp = mp4_box(b"ftyp", b"isom\0\0\0\0isom");
    let mut mdat_payload = vec![0x00, 0x00, 0x00, 0x04, 0x65, 0x88, 0x84, 0x21];
    let base_offset = (ftyp.len() + 8) as u64;
    let mut offsets = Vec::new();
    let mut payloads = Vec::new();
    for &(_, text) in tracks {
        let sample = tx3g_bytes(text);
        offsets.push(base_offset + mdat_payload.len() as u64);
        mdat_payload.extend_from_slice(&sample);
        payloads.push(sample);
    }

    let make_trak = |track_id: u32, handler: &[u8; 4], entry: &[u8; 4], data_offset: u64, size: u32| -> Vec<u8> {
        let mut tkhd = vec![0u8; 8];
        tkhd.extend_from_slice(&track_id.to_be_bytes());
        tkhd.extend_from_slice(&[0u8; 4]);
        tkhd.extend_from_slice(&2_000u32.to_be_bytes());
        tkhd.extend_from_slice(&[0u8; 60]);
        let mut mdhd = vec![0u8; 8];
        mdhd.extend_from_slice(&1_000u32.to_be_bytes());
        mdhd.extend_from_slice(&2_000u32.to_be_bytes());
        mdhd.extend_from_slice(&[0x1A, 0x41, 0, 0]);
        let mut hdlr = vec![0u8; 4];
        hdlr.extend_from_slice(handler);
        hdlr.extend_from_slice(&[0u8; 12]);
        hdlr.extend_from_slice(b"ZZ-TEST-piste\0");
        let mut stsd = u32s(&[1]);
        stsd.extend_from_slice(&mp4_box(entry, &[0u8; 8]));
        let stbl = mp4_box(
            b"stbl",
            &[
                full_box(b"stsd", &stsd),
                full_box(b"stts", &u32s(&[1, 1, 1_500])),
                full_box(b"stsc", &u32s(&[1, 1, 1, 1])),
                full_box(b"stsz", &u32s(&[0, 1, size])),
                full_box(b"stco", &u32s(&[1, u32::try_from(data_offset).unwrap()])),
            ]
            .concat(),
        );
        let minf = mp4_box(b"minf", &stbl);
        let mdia = mp4_box(b"mdia", &[full_box(b"mdhd", &mdhd), full_box(b"hdlr", &hdlr), minf].concat());
        mp4_box(b"trak", &[full_box(b"tkhd", &tkhd), mdia].concat())
    };

    let mut moov_body = full_box(b"mvhd", &[vec![0u8; 8], u32s(&[1_000, 2_000]), vec![0u8; 80]].concat());
    moov_body.extend_from_slice(&make_trak(1, b"vide", b"avc1", base_offset, 8));
    for ((&(track_id, _), &offset), sample) in tracks.iter().zip(&offsets).zip(&payloads) {
        moov_body.extend_from_slice(&make_trak(
            track_id,
            b"sbtl",
            b"tx3g",
            offset,
            u32::try_from(sample.len()).unwrap(),
        ));
    }

    let mut file = ftyp;
    file.extend_from_slice(&mp4_box(b"mdat", &mdat_payload));
    file.extend_from_slice(&mp4_box(b"moov", &moov_body));
    file
}

// ---- Criteres ST.7b ----------------------------------------------------------------------------------------

fn pgs_mkv_seg(seg_type: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![seg_type];
    out.extend_from_slice(&u16::try_from(payload.len()).unwrap().to_be_bytes());
    out.extend_from_slice(payload);
    out
}

fn pgs_mkv_display_set(comp: u16, show: bool) -> Vec<u8> {
    let mut pcs = Vec::new();
    pcs.extend_from_slice(&1920u16.to_be_bytes());
    pcs.extend_from_slice(&1080u16.to_be_bytes());
    pcs.push(0x10);
    pcs.extend_from_slice(&comp.to_be_bytes());
    if !show {
        pcs.extend_from_slice(&[0x00, 0x00, 0, 0]);
        return [pgs_mkv_seg(0x16, &pcs), pgs_mkv_seg(0x80, &[])].concat();
    }
    pcs.extend_from_slice(&[0x80, 0x00, 0, 1]);
    pcs.extend_from_slice(&0u16.to_be_bytes());
    pcs.extend_from_slice(&[0, 0x00]);
    pcs.extend_from_slice(&100u16.to_be_bytes());
    pcs.extend_from_slice(&100u16.to_be_bytes());

    let mut wds = vec![1u8, 0];
    for v in [100u16, 100, 8, 4] {
        wds.extend_from_slice(&v.to_be_bytes());
    }
    let pds = [0u8, 0, 0, 16, 128, 128, 0, 1, 235, 128, 128, 255];
    let mut rle = Vec::new();
    for _ in 0..4 {
        rle.extend_from_slice(&[0x00, 0x88, 1, 0x00, 0x00]);
    }
    let mut ods = vec![0u8, 0, 0, 0xC0];
    let total = 4 + rle.len();
    ods.extend_from_slice(&[(total >> 16) as u8, (total >> 8) as u8, total as u8]);
    ods.extend_from_slice(&8u16.to_be_bytes());
    ods.extend_from_slice(&4u16.to_be_bytes());
    ods.extend_from_slice(&rle);

    [
        pgs_mkv_seg(0x16, &pcs),
        pgs_mkv_seg(0x17, &wds),
        pgs_mkv_seg(0x14, &pds),
        pgs_mkv_seg(0x15, &ods),
        pgs_mkv_seg(0x80, &[]),
    ]
    .concat()
}

#[test]
fn st7b_given_mkv_srt_et_ass_valides_when_servis_then_cues_texte_recues() {
    // SRT MKV : piste 2, bloc avec BlockDuration 2000 ms a 4000 ms.
    let mut srt = MkvSubtitleTrack::srt(2, "fra", "ZZ-TEST SRT");
    srt.blocks =
        vec![MkvSubtitleBlock { timestamp_ms: 4_000, duration_ms: Some(2_000), data: b"ZZ-TEST <b>gras</b>".to_vec() }];
    let messages = serve_container(&open_track(2, Codec::Srt), build_mkv_subtitles(&[srt]));
    let cues = cues_of(&messages);
    assert_eq!(cues.len(), 1);
    assert_eq!((cues[0].start_ms, cues[0].end_ms), (4_000, 6_000));
    assert!(cues[0].lines[0].spans.iter().any(|s| s.bold && s.text == "gras"));
    assert!(matches!(messages.last(), Some(Message::SubtitleCues { last: true, .. })));

    // ASS MKV avec CodecPrivate et bloc au format MKV (`ReadOrder,Layer,Style,Name,ML,MR,MV,Effect,Text`) : piste 3.
    let mut ass = MkvSubtitleTrack::ass(3, "eng", "ZZ-TEST ASS");
    ass.codec_private = ASS_CODEC_PRIVATE.to_vec();
    ass.blocks = vec![MkvSubtitleBlock {
        timestamp_ms: 1_500,
        duration_ms: Some(2_000),
        data: b"0,0,Default,,0,0,0,,{\\an8}ZZ-TEST Bonjour ASS".to_vec(),
    }];
    let mkv = build_mkv_subtitles(&[ass]);
    let messages = serve_container(&open_track(3, Codec::Ass), mkv);
    let cues = cues_of(&messages);
    assert_eq!(cues.len(), 1);
    assert_eq!((cues[0].start_ms, cues[0].end_ms), (1_500, 3_500));
    assert_eq!(cues[0].alignment, 8);
    assert!(cues[0].lines[0].spans.iter().any(|s| s.text.contains("ZZ-TEST Bonjour ASS")));
}

#[test]
fn st7b_given_mkv_pgs_valide_when_fenetre_demandee_then_images_et_window_done() {
    let mut pgs = MkvSubtitleTrack::pgs(4, "deu", "ZZ-TEST PGS");
    pgs.blocks = vec![
        MkvSubtitleBlock { timestamp_ms: 1_000, duration_ms: None, data: pgs_mkv_display_set(1, true) },
        MkvSubtitleBlock { timestamp_ms: 2_500, duration_ms: None, data: pgs_mkv_display_set(2, false) },
    ];
    let mkv = build_mkv_subtitles(&[pgs]);

    let mut req = open_track(4, Codec::Pgs);
    req.push(Message::SubtitleWindow { epoch: 1, from_ms: 0, to_ms: 4_000 });
    let messages = serve_container(&req, mkv);
    assert!(messages.iter().any(|m| matches!(m, Message::SubtitleImage(_))), "image PGS attendue : {messages:?}");
    assert!(matches!(messages.last(), Some(Message::SubtitleWindowDone { epoch: 1, from_ms: 0 })));
}

#[test]
fn st7b_given_mkv_compresse_zlib_when_lu_then_unsupported_subtitle() {
    let file = reference_mkv_compressed();
    assert_eq!(read_container_subtitle_track(Cursor::new(file.clone()), 2), Err(ErrorCode::UnsupportedSubtitle));
    let messages = serve_container(&open_track(2, Codec::Srt), file);
    assert_eq!(error_of(&messages), Some(ErrorCode::UnsupportedSubtitle));
}

#[test]
fn st7b_given_mkv_partiel_when_lu_then_blocs_valides_servis_sans_erreur() {
    let video = make_video_track_entry(&SynthVideoTrack {
        track_num: 1,
        codec_id: "V_MPEG4/ISO/AVC",
        codec_private: &avcc_high_8_bit(),
        width: 1280,
        height: 720,
        content_encodings: None,
    });
    let sub = make_subtitle_track_entry(&SynthSubtitleTrack {
        track_num: 2,
        codec_id: "S_TEXT/UTF8",
        language: Some(b"fre"),
        name: Some(b"ZZ-TEST-partiel"),
        flag_default: Some(1),
        flag_forced: None,
        flag_hearing_impaired: None,
        raw_flags: Vec::new(),
    });
    let mut group_body = ebml_elem(0xA1, &make_block_payload(2, 1000, 0, b"ZZ-TEST-valide-avant-coupure"));
    group_body.extend_from_slice(&ebml_uint(0x9B, 1500));
    let valid_block = ebml_elem(0xA0, &group_body);
    let truncated = ebml_elem_declared_size(0xA3, 10_000, &make_block_payload(2, 3000, 0x80, b"ZZ-TEST-coupe"));
    let video_block = ebml_elem(0xA3, &make_block_payload(1, 0, 0x80, &[0x65, 0, 0, 0xAA]));

    let mut cluster_body = ebml_uint(0xE7, 0);
    cluster_body.extend_from_slice(&video_block);
    cluster_body.extend_from_slice(&valid_block);
    cluster_body.extend_from_slice(&truncated);

    let mut seg = make_info(1_000_000, 8_000.0);
    seg.extend_from_slice(&ebml_elem(0x1654_AE6B, &[video, sub].concat()));
    seg.extend_from_slice(&ebml_elem(0x1F43_B675, &cluster_body));
    let mut mkv = ebml_header("matroska");
    mkv.extend_from_slice(&ebml_elem(0x1853_8067, &seg));

    let messages = serve_container(&open_track(2, Codec::Srt), mkv);
    let cues = cues_of(&messages);
    assert_eq!(cues.len(), 1);
    assert_eq!((cues[0].start_ms, cues[0].end_ms), (1_000, 2_500));
    assert_eq!(cues[0].lines[0].spans[0].text, "ZZ-TEST-valide-avant-coupure");
}

#[test]
fn st7b_given_mp4_tx3g_valide_when_servi_then_cues_recues() {
    let messages = serve_container(&open_track(2, Codec::Tx3g), reference_mp4_tx3g());
    let cues = cues_of(&messages);
    assert_eq!(cues.len(), 3);
    assert_eq!((cues[0].start_ms, cues[0].end_ms), (0, 1_500));
    assert_eq!(cues[0].lines[0].spans[0].text, "ZZ-TEST Bonjour");
    assert_eq!(cues[2].lines[0].spans[0].text, "ZZ-TEST Fin");
}

#[test]
fn st7b_given_mp4_track_id_non_contigu_when_servi_then_piste_tkhd_exacte_et_rang_refuse() {
    let mp4 = build_mp4_with_track_ids(&[(30, "ZZ-TEST-trente"), (10, "ZZ-TEST-dix")]);

    let m10 = serve_container(&open_track(10, Codec::Tx3g), mp4.clone());
    let c10 = cues_of(&m10);
    assert_eq!(c10.len(), 1);
    assert_eq!(c10[0].lines[0].spans[0].text, "ZZ-TEST-dix");

    let m30 = serve_container(&open_track(30, Codec::Tx3g), mp4.clone());
    let c30 = cues_of(&m30);
    assert_eq!(c30.len(), 1);
    assert_eq!(c30[0].lines[0].spans[0].text, "ZZ-TEST-trente");

    // Le rang 2 n'est pas un track_ID : refus propre.
    let m_rank = serve_container(&open_track(2, Codec::Tx3g), mp4);
    assert_eq!(error_of(&m_rank), Some(ErrorCode::UnsupportedSubtitle));
}

#[test]
fn st7b_given_piste_inconnue_forgee_video_clcp_ou_conteneur_inconnu_then_unsupported_subtitle() {
    // Piste inconnue ou video dans MKV.
    assert_eq!(
        error_of(&serve_container(&open_track(999, Codec::Srt), reference_mkv_subtitles())),
        Some(ErrorCode::UnsupportedSubtitle)
    );
    assert_eq!(
        error_of(&serve_container(&open_track(1, Codec::Srt), reference_mkv_subtitles())),
        Some(ErrorCode::UnsupportedSubtitle)
    );
    // Piste inconnue, video ou clcp dans MP4.
    assert_eq!(
        error_of(&serve_container(&open_track(999, Codec::Tx3g), reference_mp4_tx3g())),
        Some(ErrorCode::UnsupportedSubtitle)
    );
    assert_eq!(
        error_of(&serve_container(&open_track(1, Codec::Tx3g), reference_mp4_tx3g())),
        Some(ErrorCode::UnsupportedSubtitle)
    );
    assert_eq!(
        error_of(&serve_container(&open_track(2, Codec::Tx3g), reference_mp4_clcp())),
        Some(ErrorCode::UnsupportedSubtitle)
    );
    // track_id nul en appel direct.
    assert_eq!(
        read_container_subtitle_track(Cursor::new(reference_mp4_tx3g()), 0),
        Err(ErrorCode::UnsupportedSubtitle)
    );
    // Conteneur inconnu.
    assert_eq!(
        error_of(&serve_container(&open_track(2, Codec::Srt), b"ZZ-TEST conteneur inconnu".to_vec())),
        Some(ErrorCode::UnsupportedSubtitle)
    );
}

/// MP4 valide en tout point (taille fixe 2 octets, total 100 002 octets <= 8 Mio, `stts` et `stsc`
/// coherents, duree 50 001 ms <= 7 jours) sauf le nombre d'echantillons qui depasse `MAX_TEXT_SAMPLES` (50 000).
fn build_mp4_tx3g_too_many_samples(sample_count: u32) -> Vec<u8> {
    let ftyp = mp4_box(b"ftyp", b"isom\0\0\0\0isom");
    let video_sample = [0x00u8, 0x00, 0x00, 0x04, 0x65, 0x88, 0x84, 0x21];
    let mut mdat_payload = video_sample.to_vec();
    let base_offset = (ftyp.len() + 8) as u64;
    let sub_offset = base_offset + video_sample.len() as u64;
    mdat_payload.extend(std::iter::repeat_n(0u8, usize::try_from(sample_count).unwrap() * 2));

    let make_video = || -> Vec<u8> {
        let mut tkhd = vec![0u8; 8];
        tkhd.extend_from_slice(&1u32.to_be_bytes());
        tkhd.extend_from_slice(&[0u8; 4]);
        tkhd.extend_from_slice(&sample_count.to_be_bytes());
        tkhd.extend_from_slice(&[0u8; 60]);
        let mut mdhd = vec![0u8; 8];
        mdhd.extend_from_slice(&1_000u32.to_be_bytes());
        mdhd.extend_from_slice(&sample_count.to_be_bytes());
        mdhd.extend_from_slice(&[0x1A, 0x41, 0, 0]);
        let mut hdlr = vec![0u8; 4];
        hdlr.extend_from_slice(b"vide");
        hdlr.extend_from_slice(&[0u8; 12]);
        hdlr.extend_from_slice(b"ZZ-TEST-video\0");
        let mut stsd = u32s(&[1]);
        stsd.extend_from_slice(&mp4_box(b"avc1", &[0u8; 8]));
        let stbl = mp4_box(
            b"stbl",
            &[
                full_box(b"stsd", &stsd),
                full_box(b"stts", &u32s(&[1, 1, sample_count])),
                full_box(b"stsc", &u32s(&[1, 1, 1, 1])),
                full_box(b"stsz", &u32s(&[0, 1, 8])),
                full_box(b"stco", &u32s(&[1, u32::try_from(base_offset).unwrap()])),
            ]
            .concat(),
        );
        let minf = mp4_box(b"minf", &stbl);
        let mdia = mp4_box(b"mdia", &[full_box(b"mdhd", &mdhd), full_box(b"hdlr", &hdlr), minf].concat());
        mp4_box(b"trak", &[full_box(b"tkhd", &tkhd), mdia].concat())
    };

    let make_sub = || -> Vec<u8> {
        let mut tkhd = vec![0u8; 8];
        tkhd.extend_from_slice(&2u32.to_be_bytes());
        tkhd.extend_from_slice(&[0u8; 4]);
        tkhd.extend_from_slice(&sample_count.to_be_bytes());
        tkhd.extend_from_slice(&[0u8; 60]);
        let mut mdhd = vec![0u8; 8];
        mdhd.extend_from_slice(&1_000u32.to_be_bytes());
        mdhd.extend_from_slice(&sample_count.to_be_bytes());
        mdhd.extend_from_slice(&[0x1A, 0x41, 0, 0]);
        let mut hdlr = vec![0u8; 4];
        hdlr.extend_from_slice(b"sbtl");
        hdlr.extend_from_slice(&[0u8; 12]);
        hdlr.extend_from_slice(b"ZZ-TEST-trop-echantillons\0");
        let mut stsd = u32s(&[1]);
        stsd.extend_from_slice(&mp4_box(b"tx3g", &[0u8; 8]));
        let stbl = mp4_box(
            b"stbl",
            &[
                full_box(b"stsd", &stsd),
                full_box(b"stts", &u32s(&[1, sample_count, 1])),
                full_box(b"stsc", &u32s(&[1, 1, sample_count, 1])),
                full_box(b"stsz", &u32s(&[2, sample_count])),
                full_box(b"stco", &u32s(&[1, u32::try_from(sub_offset).unwrap()])),
            ]
            .concat(),
        );
        let minf = mp4_box(b"minf", &stbl);
        let mdia = mp4_box(b"mdia", &[full_box(b"mdhd", &mdhd), full_box(b"hdlr", &hdlr), minf].concat());
        mp4_box(b"trak", &[full_box(b"tkhd", &tkhd), mdia].concat())
    };

    let moov_body = [
        full_box(b"mvhd", &[vec![0u8; 8], u32s(&[1_000, sample_count]), vec![0u8; 80]].concat()),
        make_video(),
        make_sub(),
    ]
    .concat();
    let mut file = ftyp;
    file.extend_from_slice(&mp4_box(b"mdat", &mdat_payload));
    file.extend_from_slice(&mp4_box(b"moov", &moov_body));
    file
}

#[test]
fn st7b_given_mp4_hostile_hors_plafonds_when_servi_then_subtitle_too_large() {
    for file in [build_mp4_tx3g_too_many_samples(50_001), reference_mp4_tx3g_sample_100mib()] {
        let messages = serve_container(&open_track(2, Codec::Tx3g), file);
        assert_eq!(error_of(&messages), Some(ErrorCode::SubtitleTooLarge));
        assert!(cues_of(&messages).is_empty(), "aucune cue ne doit etre envoyee en cas de plafond depasse");
    }
}

#[test]
fn st7b_given_mkv_hors_plafonds_when_servi_then_subtitle_too_large_et_aucune_cue() {
    // 1. Bloc texte > 64 Kio apres un bloc valide.
    let mut big_block = MkvSubtitleTrack::srt(2, "fra", "ZZ-TEST-bloc-trop-gros");
    big_block.blocks = vec![
        MkvSubtitleBlock { timestamp_ms: 1_000, duration_ms: Some(1_000), data: b"ZZ-TEST-avant".to_vec() },
        MkvSubtitleBlock { timestamp_ms: 2_000, duration_ms: Some(1_000), data: vec![b'x'; 64 * 1024 + 1] },
    ];
    let messages = serve_container(&open_track(2, Codec::Srt), build_mkv_subtitles(&[big_block]));
    assert_eq!(error_of(&messages), Some(ErrorCode::SubtitleTooLarge));
    assert!(cues_of(&messages).is_empty());

    // 2. Taille totale texte > 8 Mio (129 blocs de 64 Kio).
    let mut big_total = MkvSubtitleTrack::srt(2, "fra", "ZZ-TEST-total-trop-gros");
    let chunk = vec![b'a'; 64 * 1024];
    big_total.blocks = (0..129)
        .map(|i| MkvSubtitleBlock { timestamp_ms: (i as i16) * 100, duration_ms: Some(50), data: chunk.clone() })
        .collect();
    let messages = serve_container(&open_track(2, Codec::Srt), build_mkv_subtitles(&[big_total]));
    assert_eq!(error_of(&messages), Some(ErrorCode::SubtitleTooLarge));
    assert!(cues_of(&messages).is_empty());

    // 3. Plus de MAX_SUBTITLE_CUES (50 001 blocs).
    let mut too_many = MkvSubtitleTrack::srt(2, "fra", "ZZ-TEST-trop-de-cues");
    too_many.blocks = (0..50_001)
        .map(|i| MkvSubtitleBlock { timestamp_ms: (i % 1000) as i16, duration_ms: Some(1), data: b"x".to_vec() })
        .collect();
    let messages = serve_container(&open_track(2, Codec::Srt), build_mkv_subtitles(&[too_many]));
    assert_eq!(error_of(&messages), Some(ErrorCode::SubtitleTooLarge));
    assert!(cues_of(&messages).is_empty());
}

#[test]
fn st7b_given_mkv_doublon_track_number_dans_meme_entree_when_servi_then_corrupt_media_sans_cue() {
    let video = make_video_track_entry(&SynthVideoTrack {
        track_num: 1,
        codec_id: "V_MPEG4/ISO/AVC",
        codec_private: &avcc_high_8_bit(),
        width: 1280,
        height: 720,
        content_encodings: None,
    });
    let sub = make_subtitle_track_entry(&SynthSubtitleTrack {
        track_num: 2,
        codec_id: "S_TEXT/UTF8",
        language: Some(b"fre"),
        name: Some(b"ZZ-TEST-doublon-tn"),
        flag_default: Some(1),
        flag_forced: None,
        flag_hearing_impaired: None,
        raw_flags: ebml_uint(0xD7, 3),
    });
    let video_block = ebml_elem(0xA3, &make_block_payload(1, 0, 0x80, &[0x65, 0, 0, 0xAA]));
    let sub_block = ebml_elem(0xA3, &make_block_payload(3, 1000, 0x80, b"ZZ-TEST-doublon"));
    let mut cluster_body = ebml_uint(0xE7, 0);
    cluster_body.extend_from_slice(&video_block);
    cluster_body.extend_from_slice(&sub_block);

    let mut seg = make_info(1_000_000, 8_000.0);
    seg.extend_from_slice(&ebml_elem(0x1654_AE6B, &[video, sub].concat()));
    seg.extend_from_slice(&ebml_elem(0x1F43_B675, &cluster_body));
    let mut mkv = ebml_header("matroska");
    mkv.extend_from_slice(&ebml_elem(0x1853_8067, &seg));

    let messages = serve_container(&open_track(3, Codec::Srt), mkv);
    assert_eq!(error_of(&messages), Some(ErrorCode::CorruptMedia));
    assert!(cues_of(&messages).is_empty());
}

#[test]
fn st7b_given_mkv_header_strip_trop_grand_when_servi_then_subtitle_too_large_sans_track_data() {
    let video = make_video_track_entry(&SynthVideoTrack {
        track_num: 1,
        codec_id: "V_MPEG4/ISO/AVC",
        codec_private: &avcc_high_8_bit(),
        width: 1280,
        height: 720,
        content_encodings: None,
    });
    let sub = make_subtitle_track_entry(&SynthSubtitleTrack {
        track_num: 2,
        codec_id: "S_TEXT/UTF8",
        language: Some(b"fre"),
        name: Some(b"ZZ-TEST-strip-trop-grand"),
        flag_default: Some(1),
        flag_forced: None,
        flag_hearing_impaired: None,
        raw_flags: make_header_strip_encoding(&[b'Z'; 65]),
    });
    let video_block = ebml_elem(0xA3, &make_block_payload(1, 0, 0x80, &[0x65, 0, 0, 0xAA]));
    let sub_block = ebml_elem(0xA3, &make_block_payload(2, 1000, 0x80, b"ZZ-TEST-strip"));
    let mut cluster_body = ebml_uint(0xE7, 0);
    cluster_body.extend_from_slice(&video_block);
    cluster_body.extend_from_slice(&sub_block);

    let mut seg = make_info(1_000_000, 8_000.0);
    seg.extend_from_slice(&ebml_elem(0x1654_AE6B, &[video, sub].concat()));
    seg.extend_from_slice(&ebml_elem(0x1F43_B675, &cluster_body));
    let mut mkv = ebml_header("matroska");
    mkv.extend_from_slice(&ebml_elem(0x1853_8067, &seg));

    // Aucun TrackData n'est produit et le service renvoie SubtitleTooLarge sans aucune cue.
    assert_eq!(read_container_subtitle_track(Cursor::new(mkv.clone()), 2), Err(ErrorCode::LimitExceeded));
    let messages = serve_container(&open_track(2, Codec::Srt), mkv);
    assert_eq!(error_of(&messages), Some(ErrorCode::SubtitleTooLarge));
    assert!(cues_of(&messages).is_empty());
}

#[test]
fn st7b_given_mkv_header_strip_trop_grand_suivi_second_content_encodings_when_servi_then_subtitle_too_large() {
    let video = make_video_track_entry(&SynthVideoTrack {
        track_num: 1,
        codec_id: "V_MPEG4/ISO/AVC",
        codec_private: &avcc_high_8_bit(),
        width: 1280,
        height: 720,
        content_encodings: None,
    });
    let sub = make_subtitle_track_entry(&SynthSubtitleTrack {
        track_num: 2,
        codec_id: "S_TEXT/UTF8",
        language: Some(b"fre"),
        name: Some(b"ZZ-TEST-strip-double-enc"),
        flag_default: Some(1),
        flag_forced: None,
        flag_hearing_impaired: None,
        raw_flags: [make_header_strip_encoding(&[b'Z'; 65]), make_header_strip_encoding(b"AA")].concat(),
    });
    let video_block = ebml_elem(0xA3, &make_block_payload(1, 0, 0x80, &[0x65, 0, 0, 0xAA]));
    let sub_block = ebml_elem(0xA3, &make_block_payload(2, 1000, 0x80, b"ZZ-TEST-strip"));
    let mut cluster_body = ebml_uint(0xE7, 0);
    cluster_body.extend_from_slice(&video_block);
    cluster_body.extend_from_slice(&sub_block);

    let mut seg = make_info(1_000_000, 8_000.0);
    seg.extend_from_slice(&ebml_elem(0x1654_AE6B, &[video, sub].concat()));
    seg.extend_from_slice(&ebml_elem(0x1F43_B675, &cluster_body));
    let mut mkv = ebml_header("matroska");
    mkv.extend_from_slice(&ebml_elem(0x1853_8067, &seg));

    // La premiere erreur de plafond (HeaderStripTooLarge) prime sur le second ContentEncodings.
    assert_eq!(read_container_subtitle_track(Cursor::new(mkv.clone()), 2), Err(ErrorCode::LimitExceeded));
    let messages = serve_container(&open_track(2, Codec::Srt), mkv);
    assert_eq!(error_of(&messages), Some(ErrorCode::SubtitleTooLarge));
    assert!(cues_of(&messages).is_empty());
}
