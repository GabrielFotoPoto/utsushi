//! Lot S-a (IPC v10) : le fils lit le MKV **une fois**, sert la piste choisie puis les autres pistes texte, sous des
//! plafonds d'ensemble. Critères S18, S19, S20. Données fictives `ZZ-TEST` uniquement.

use std::cell::Cell;
use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::rc::Rc;

use utsushi_analyze::corpus_mkv::{
    SynthVideoTrack, avcc_high_8_bit, ebml_elem, ebml_header, ebml_uint, make_block_payload, make_info,
    make_video_track_entry,
};
use utsushi_analyze::corpus_subtitles::{MkvSubtitleBlock, MkvSubtitleTrack, build_mkv_subtitles};
use utsushi_analyze::demux::mkv::MkvDemuxer;
use utsushi_analyze::{read_container_subtitle_tracks, serve_subtitles_tracks};
use utsushi_ipc::limits::{MAX_SUBTITLE_EXTRA_TRACKS, MAX_SUBTITLE_SET_BYTES, MAX_SUBTITLE_SET_CUES};
use utsushi_ipc::{Codec, ErrorCode, Message, Peer, Role, Session, encode_frame, read_message};

fn srt_block(text: &str, timestamp_ms: i16) -> MkvSubtitleBlock {
    MkvSubtitleBlock { timestamp_ms, duration_ms: Some(1_000), data: text.as_bytes().to_vec() }
}

fn srt_track(num: u64, blocks: usize) -> MkvSubtitleTrack {
    let mut track = MkvSubtitleTrack::srt(num, "fre", "ZZ-TEST");
    track.blocks =
        (0..blocks).map(|i| srt_block(&format!("ZZ-TEST piste {num} replique {i}"), (i % 30_000) as i16)).collect();
    track
}

fn ass_track(num: u64) -> MkvSubtitleTrack {
    let mut track = MkvSubtitleTrack::ass(num, "eng", "ZZ-TEST");
    track.blocks = vec![MkvSubtitleBlock {
        timestamp_ms: 500,
        duration_ms: Some(1_000),
        data: b"0,0,Default,,0,0,0,,ZZ-TEST ass".to_vec(),
    }];
    track
}

fn big_track(num: u64, mib: usize) -> MkvSubtitleTrack {
    let mut track = MkvSubtitleTrack::srt(num, "fre", "ZZ-TEST");
    let text = format!("ZZ-TEST piste {num} ").repeat(4_000);
    let text = &text[..60 * 1024];
    track.blocks = (0..mib * 1024 / 60).map(|i| srt_block(text, (i % 30_000) as i16)).collect();
    track
}

/// Ouvre la piste `chosen` du MKV `file` et rend tout ce que le fils répond ; la session du principal accepte chaque
/// message (bornes et séquence v10).
fn serve(file: Vec<u8>, chosen: u32) -> Vec<Message> {
    let open =
        Message::OpenSubtitles { epoch: 1, file_handle: 7, aux_handle: 0, track_id: chosen, format_hint: Codec::Srt };
    let mut input = Vec::new();
    encode_frame(&Message::Hello { role: Role::Main }, &mut input).unwrap();
    encode_frame(&open, &mut input).unwrap();
    let mut output = Vec::new();
    serve_subtitles_tracks(
        &mut input.as_slice(),
        &mut output,
        |_| Ok(Cursor::new(file)),
        read_container_subtitle_tracks,
    )
    .expect("session servie");
    let mut reader = output.as_slice();
    let mut replies = Vec::new();
    while let Some(message) = read_message(&mut reader).expect("sortie lisible") {
        replies.push(message);
    }
    let mut session = Session::new(Peer::Subtitles);
    session.send(&Message::Hello { role: Role::Main }).unwrap();
    session.receive(&replies[0]).unwrap();
    session.send(&open).unwrap();
    for message in &replies[1..] {
        session.receive(message).unwrap_or_else(|e| panic!("{:?} refusé : {e:?}", message.kind()));
    }
    replies
}

/// (piste, nombre de cues) : la piste choisie d'abord (`None`), puis chaque autre piste servie.
fn served_tracks(replies: &[Message]) -> Vec<(Option<u32>, usize)> {
    let mut tracks = vec![(None, 0)];
    for message in &replies[1..] {
        match message {
            Message::SubtitleNextTrack { track_id } => tracks.push((Some(*track_id), 0)),
            Message::SubtitleCues { cues, .. } => tracks.last_mut().unwrap().1 += cues.len(),
            _ => {}
        }
    }
    tracks
}

/// S17 (côté fils) : GIVEN trois pistes texte et une piste image WHEN l'une est choisie THEN elle arrive d'abord, puis
/// les autres pistes texte, jamais l'image, et la session se termine par `SubtitleTracksDone`.
#[test]
fn given_three_text_tracks_when_one_is_chosen_then_the_others_follow_from_the_same_read() {
    let file = build_mkv_subtitles(&[
        srt_track(2, 3),
        srt_track(3, 4),
        MkvSubtitleTrack::pgs(4, "fre", "ZZ-TEST"),
        ass_track(5),
    ]);
    let replies = serve(file, 3);
    assert_eq!(served_tracks(&replies), [(None, 4), (Some(2), 3), (Some(5), 1)]);
    assert_eq!(replies.last(), Some(&Message::SubtitleTracksDone));
}

/// S20 : GIVEN une piste abîmée (bloc texte de plus de 64 Kio) parmi plusieurs WHEN une autre est choisie THEN les
/// autres restent utilisables ; choisie elle-même, elle donne l'erreur d'aujourd'hui.
#[test]
fn given_one_damaged_track_when_the_file_is_read_then_the_other_tracks_stay_usable() {
    let mut damaged = srt_track(3, 2);
    damaged.blocks.push(MkvSubtitleBlock { timestamp_ms: 50, duration_ms: None, data: vec![b'a'; 70 * 1024] });
    let tracks = [srt_track(2, 3), damaged, srt_track(4, 5)];
    let replies = serve(build_mkv_subtitles(&tracks), 2);
    assert_eq!(served_tracks(&replies), [(None, 3), (Some(4), 5)]);
    assert_eq!(serve(build_mkv_subtitles(&tracks), 3)[1], Message::Error { code: ErrorCode::SubtitleTooLarge });
}

/// Fichier abîmé : GIVEN un MKV coupé n'importe où WHEN il est lu THEN jamais de panique, une fin de session ou une
/// erreur typée.
#[test]
fn given_a_file_cut_anywhere_when_read_then_it_ends_with_done_or_a_typed_error() {
    let file = build_mkv_subtitles(&[srt_track(2, 8), srt_track(3, 8)]);
    for cut in (1..file.len()).step_by(7) {
        let replies = serve(file[..cut].to_vec(), 2);
        assert!(matches!(replies.last(), Some(Message::SubtitleTracksDone | Message::Error { .. })), "coupé à {cut}");
    }
}

/// S19 : GIVEN des pistes dont le total dépasse le plafond d'ensemble (octets, puis cues) WHEN on en choisit une THEN
/// elle arrive entière, et les autres ne dépassent jamais le plafond (les écartées seront lues à la demande).
#[test]
fn given_tracks_above_the_set_cap_when_one_is_chosen_then_it_is_kept_and_the_rest_is_left_for_later() {
    let bytes = [big_track(2, 6), big_track(3, 6), big_track(4, 6)];
    let cues = [srt_track(2, 40_000), srt_track(3, 40_000), srt_track(4, 40_000)];
    for tracks in [bytes, cues] {
        let expected = tracks[2].blocks.len();
        let set = read_container_subtitle_tracks(Cursor::new(build_mkv_subtitles(&tracks)), 4).unwrap();
        assert_eq!(set.primary.blocks.len(), expected);
        assert_eq!(set.others.len(), 1, "une seule autre piste tient sous les plafonds");
        let kept = std::iter::once(&set.primary).chain(set.others.iter().map(|(_, data)| data));
        let total: usize = kept.clone().flat_map(|data| &data.blocks).map(|block| block.data.len()).sum();
        assert!(total <= MAX_SUBTITLE_SET_BYTES);
        assert!(kept.map(|data| data.blocks.len()).sum::<usize>() <= MAX_SUBTITLE_SET_CUES);
    }
}

/// Entrée hostile : GIVEN soixante pistes WHEN l'une est choisie THEN le nombre de pistes en plus reste borné.
#[test]
fn given_more_tracks_than_the_bound_when_read_then_the_extra_tracks_are_capped() {
    let tracks: Vec<_> = (2..62).map(|n| srt_track(n, 1)).collect();
    let replies = serve(build_mkv_subtitles(&tracks), 2);
    assert_eq!(served_tracks(&replies).len(), 1 + MAX_SUBTITLE_EXTRA_TRACKS);
}

/// Compte les octets reçus du fichier.
struct Counting(Cursor<Vec<u8>>, Rc<Cell<usize>>);

impl Read for Counting {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.0.read(buf)?;
        self.1.set(self.1.get() + read);
        Ok(read)
    }
}

impl Seek for Counting {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.0.seek(to)
    }
}

fn long_mkv(seconds: u64) -> Vec<u8> {
    let avcc = avcc_high_8_bit();
    let mut tracks = make_video_track_entry(&SynthVideoTrack {
        track_num: 1,
        codec_id: "V_MPEG4/ISO/AVC",
        codec_private: &avcc,
        width: 1280,
        height: 720,
        content_encodings: None,
    });
    for number in [2, 3] {
        let mut entry = ebml_uint(0xD7, number);
        entry.extend_from_slice(&ebml_uint(0x83, 17));
        entry.extend_from_slice(&ebml_elem(0x86, b"S_TEXT/UTF8"));
        tracks.extend_from_slice(&ebml_elem(0xAE, &entry));
    }
    let mut segment = make_info(1_000_000, seconds as f64 * 1_000.0);
    segment.extend_from_slice(&ebml_elem(0x1654_AE6B, &tracks));
    for second in 0..seconds {
        let mut cluster = ebml_uint(0xE7, second * 1_000);
        cluster.extend_from_slice(&ebml_elem(0xA3, &make_block_payload(1, 0, 0x80, &[0; 16 * 1024])));
        for i in 0..4 {
            cluster.extend_from_slice(&ebml_elem(0xA3, &make_block_payload(1, i * 40, 0x80, &[0; 200])));
        }
        for number in [2, 3] {
            cluster.extend_from_slice(&ebml_elem(0xA3, &make_block_payload(number, 500, 0x80, b"ZZ-TEST")));
        }
        segment.extend_from_slice(&ebml_elem(0x1F43_B675, &cluster));
    }
    let mut file = ebml_header("matroska");
    file.extend_from_slice(&ebml_elem(0x1853_8067, &segment));
    file
}

/// GIVEN un MKV fictif WHEN toutes les pistes texte sont lues THEN les octets lus ne dépassent pas ceux d'une lecture
/// d'une seule piste par l'ancien chemin, au texte des autres pistes près.
#[test]
fn given_a_long_mkv_when_all_text_tracks_are_read_then_no_more_bytes_are_read_than_for_one() {
    let file = long_mkv(300);
    let single = Rc::new(Cell::new(0));
    let mut demux = MkvDemuxer::open(Counting(Cursor::new(file.clone()), Rc::clone(&single))).unwrap();
    demux.read_subtitle_blocks(2).unwrap();
    let all = Rc::new(Cell::new(0));
    let set = read_container_subtitle_tracks(Counting(Cursor::new(file), Rc::clone(&all)), 2).unwrap();
    assert_eq!(set.others.len(), 1);
    let others: usize = set.others.iter().flat_map(|(_, data)| &data.blocks).map(|block| block.data.len()).sum();
    // L'ancien chemin lisait aussi les 8 octets qui reconnaissent le conteneur.
    let bound = single.get() + 8 + others;
    assert!(all.get() <= bound, "{} octets lus, {bound} au plus", all.get());
}
