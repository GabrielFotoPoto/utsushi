//! Le moteur de lecture avec les vrais fils (analyse et décodage), le vrai superviseur, le vrai rendu GPU (hors
//! écran) et des vidéos de synthèse. Tests `#[ignore]` : ils exigent un GPU et les fils construits ; ils tournent par
//! `scripts/verify.ps1` (le runner de la CI n'a pas de GPU).
#![cfg(windows)]

mod commun;

use std::time::Duration;

use commun::*;
use utsushi_app::engine::{Command, Event};
use utsushi_media::synth::Spec;
use utsushi_ui::ErrorKind;

const GPU: &str = "exige un GPU et les fils construits (scripts/verify.ps1)";

fn seconds(n: i64) -> i64 {
    n * 1_000_000
}

/// Ouvre `spec` et attend la première image.
fn play(harness: &mut Harness, spec: utsushi_media::synth::Spec) -> utsushi_app::engine::Started {
    harness.open(&video(spec));
    let events = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
    match events.last() {
        Some(Event::Started(started)) => started.clone(),
        other => panic!("lecture non démarrée : {other:?}"),
    }
}

// --- D1, D2 : ouverture directe à la position de reprise ----------------------------------------------------------

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_saved_position_when_opened_then_the_first_image_is_there_and_none_comes_from_the_beginning() {
    let mut harness = Harness::new();
    harness.open_resuming(&video(LONG), Some(8));
    let mut events = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
    assert!(matches!(events.last(), Some(Event::Started(s)) if s.start_us == seconds(8)), "{events:?}");
    events.extend(harness.collect(Duration::from_secs(1)));
    let positions = positions(&events);
    assert_eq!(positions.first(), Some(&seconds(8)), "{positions:?}");
    assert!(positions.iter().all(|&us| us >= seconds(8)), "{positions:?}");
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_saved_position_beyond_the_duration_when_opened_then_it_starts_at_the_beginning_without_error() {
    let mut harness = Harness::new();
    harness.open_resuming(&video(SHORT), Some(720));
    let mut events = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
    assert!(matches!(events.last(), Some(Event::Started(s)) if s.start_us == 0), "{events:?}");
    events.extend(harness.collect(Duration::from_secs(1)));
    assert!(!events.iter().any(is_failed), "{events:?}");
    assert_eq!(positions(&events).first(), Some(&0));
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_folder_intro_when_opened_then_no_image_comes_from_before_it() {
    let mut harness = Harness::new();
    // Il doit rester 30 s après le début passé : la vidéo est plus longue que les autres.
    harness.open_at(&video(Spec { frames: 1200, ..LONG }), None, Some(8));
    let mut events = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
    assert!(matches!(events.last(), Some(Event::Started(s)) if s.from_intro && s.start_us == seconds(8)), "{events:?}");
    events.extend(harness.collect(Duration::from_secs(1)));
    let positions = positions(&events);
    assert!(positions.first() == Some(&seconds(8)) && positions.iter().all(|&us| us >= seconds(8)), "{positions:?}");
}

/// GIVEN un début de 2 s retenu WHEN une autre vidéo du dossier s'ouvre THEN elle démarre à 2 s, même si 2 s ne
/// tombe pas sur une image clé (images clés toutes les 3 s ici).
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_2s_intro_when_another_video_opens_between_keyframes_then_it_starts_at_2s() {
    let scratch = Scratch::new("intro-2s");
    let path = scratch.path("ZZ-TEST-intro-2s.mp4");
    let status = std::process::Command::new("ffmpeg")
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x240:rate=30:duration=35",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-profile:v",
            "main",
            "-g",
            "90",
            "-keyint_min",
            "90",
            "-sc_threshold",
            "0",
            "-pix_fmt",
            "yuv420p",
            "-f",
            "mp4",
        ])
        .arg(&path)
        .status()
        .expect("ffmpeg requis pour générer la vidéo de synthèse");
    assert!(status.success(), "génération de la vidéo de synthèse");
    let data_dir = scratch.path("donnees");
    std::fs::create_dir_all(&data_dir).expect("dossier de données");
    let now = 1_800_000_000;
    let mut data = utsushi_app::data::Data::from_dir(Ok(data_dir), now);
    assert_eq!(data.set_intro(&path, 2, now), Some(true), "début de 2 s retenu");
    assert_eq!(data.intro_start(&path), Some(2));
    let mut harness = Harness::new();
    harness.open_at(&path, None, data.intro_start(&path));
    let mut events = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
    assert!(matches!(events.last(), Some(Event::Started(s)) if s.from_intro && s.start_us == seconds(2)), "{events:?}");
    events.extend(harness.collect(Duration::from_secs(1)));
    let positions = positions(&events);
    let first = positions.first().copied().expect("une première image");
    assert!(
        first >= seconds(2) && first < seconds(3),
        "première image {first} us : attendue à 2 s, avant l'image clé de 3 s"
    );
    assert!(positions.iter().all(|&us| us >= seconds(2)), "{positions:?}");
}

// --- C1, C2 : lecture, pause, reprise ---------------------------------------------------------------------------

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_synthetic_h264_when_opened_then_it_starts_with_its_duration_and_the_positions_advance_in_real_time() {
    let mut harness = Harness::new();
    let started = play(&mut harness, SHORT);
    assert_eq!((started.width, started.height), (640, 360));
    assert!((started.duration_us - seconds(10)).abs() < 200_000, "durée {}", started.duration_us);
    // La lecture est en cadence réelle : environ 3 s de vidéo en 3 s.
    let events = harness.collect(Duration::from_secs(3));
    let positions = positions(&events);
    assert!(!positions.is_empty(), "aucune position annoncée");
    let last = *positions.last().expect("position");
    assert!((2_000_000..=3_800_000).contains(&last), "dernière position {last} après 3 s de lecture");
    assert!(positions.windows(2).all(|w| w[0] <= w[1]), "positions non croissantes : {positions:?}");
    let _ = GPU;
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_playing_video_when_paused_and_resumed_then_nothing_moves_during_the_pause_and_it_resumes_at_the_same_position()
 {
    let mut harness = Harness::new();
    play(&mut harness, LONG);
    let playing = positions(&harness.collect(Duration::from_millis(1500)));
    harness.engine.send(Command::Pause);
    // Les annonces déjà en route se vident, puis plus rien ne bouge.
    let settled = positions(&harness.collect(Duration::from_millis(400))).last().copied().or(playing.last().copied());
    let during = harness.collect(Duration::from_millis(2000));
    assert!(positions(&during).is_empty(), "la position a changé pendant la pause : {during:?}");
    harness.engine.send(Command::Resume);
    let after = positions(&harness.collect(Duration::from_millis(1500)));
    let first = after.first().copied().expect("la lecture reprend");
    let reference = settled.unwrap_or(0);
    assert!(first >= reference - 300_000 && first <= reference + 1_500_000, "reprise à {first}, pause à {reference}");
}

// --- C3 : seek ----------------------------------------------------------------------------------------------------

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_seek_when_playback_resumes_then_no_image_before_the_target_is_shown() {
    let mut harness = Harness::new();
    play(&mut harness, LONG);
    harness.collect(Duration::from_millis(600));
    let target = seconds(12) + 340_000;
    harness.seek(target);
    let events = harness.collect(Duration::from_millis(2500));
    let positions = positions(&events);
    let first = positions.first().copied().expect("une image après le seek");
    assert!(first >= target, "première image {first} avant la cible {target}");
    assert!(first <= target + 200_000, "première image {first} trop loin de la cible {target}");
    assert!(positions.iter().all(|p| *p >= target), "image antérieure à la cible : {positions:?}");
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_seek_while_paused_when_the_image_arrives_then_it_is_shown_and_playback_stays_paused() {
    let mut harness = Harness::new();
    play(&mut harness, LONG);
    harness.engine.send(Command::Pause);
    harness.collect(Duration::from_millis(500));
    let target = seconds(8);
    harness.seek(target);
    let events = harness.collect(Duration::from_millis(1500));
    let positions = positions(&events);
    assert_eq!(positions.len(), 1, "une seule image montrée en pause : {positions:?}");
    assert!(positions[0] >= target && positions[0] <= target + 100_000, "{positions:?}");
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_20_seeks_in_a_burst_when_they_settle_then_the_last_target_is_the_one_shown() {
    let mut harness = Harness::new();
    play(&mut harness, LONG);
    harness.collect(Duration::from_millis(300));
    for notch in 1..=20 {
        harness.seek(seconds(notch / 2));
    }
    let last_target = seconds(10);
    let events = harness.collect(Duration::from_millis(3000));
    let positions = positions(&events);
    assert!(!positions.is_empty(), "aucune image après la rafale");
    let first_settled = positions
        .iter()
        .copied()
        .find(|p| (last_target..=last_target + 300_000).contains(p))
        .expect("la dernière cible est atteinte");
    assert!(first_settled >= last_target);
    // Aucune image de la fin de rafale n'est affichée avant la dernière cible, sauf les quelques seeks fusionnés.
    assert!(positions.iter().filter(|p| **p < last_target).count() <= 2, "{positions:?}");
}

/// Remuxe une vidéo de synthèse MP4 en MKV (clusters d'environ 1 s, un `CuePoint` par cluster) : le moteur ne passe
/// par le pont de paquets que pour MKV et MOV, pas pour MP4. `declared` : dimensions écrites à la place des vraies.
fn synthetic_mkv(
    scratch: &Scratch,
    spec: utsushi_media::synth::Spec,
    declared: Option<(u16, u16)>,
) -> std::path::PathBuf {
    use utsushi_analyze::MovDemuxer;
    use utsushi_analyze::corpus_mkv::{
        SynthVideoTrack, ebml_elem, ebml_header, ebml_uint, make_block_payload, make_info, make_video_track_entry,
    };

    let mut demuxer = MovDemuxer::open(std::fs::File::open(video(spec)).expect("vidéo de synthèse")).expect("MP4");
    let track = demuxer.track().clone();
    let (width, height) = declared.map_or((track.width, track.height), |(w, h)| (w.into(), h.into()));
    let mut packets = Vec::new();
    while let Some(packet) = demuxer.next_packet().expect("paquet") {
        packets.push(packet);
    }
    // Un cluster commence à la première image clé qui suit au moins 1 s du cluster courant.
    let mut groups: Vec<Vec<&utsushi_analyze::DemuxPacket>> = Vec::new();
    for packet in &packets {
        let starts = groups
            .last()
            .and_then(|g| g.first())
            .is_none_or(|first| packet.keyframe && packet.pts_us - first.pts_us >= 1_000_000);
        if starts {
            groups.push(Vec::new());
        }
        groups.last_mut().expect("groupe").push(packet);
    }
    let clusters: Vec<(u64, Vec<u8>)> = groups
        .iter()
        .map(|group| {
            let start_ms = group.iter().map(|p| p.pts_us).min().expect("paquet").max(0) as u64 / 1_000;
            let mut body = ebml_uint(0xE7, start_ms);
            for packet in group {
                let rel = i16::try_from(packet.pts_us.max(0) / 1_000 - start_ms as i64).expect("décalage");
                let flags = if packet.keyframe { 0x80 } else { 0x00 };
                body.extend_from_slice(&ebml_elem(0xA3, &make_block_payload(1, rel, flags, &packet.data)));
            }
            (start_ms, ebml_elem(0x1F43_B675, &body))
        })
        .collect();

    let info = make_info(1_000_000, track.duration_us as f64 / 1_000.0);
    let tracks = ebml_elem(
        0x1654_AE6B,
        &make_video_track_entry(&SynthVideoTrack {
            track_num: 1,
            codec_id: "V_MPEG4/ISO/AVC",
            codec_private: &track.codec_private,
            width: u64::from(width),
            height: u64::from(height),
            content_encodings: None,
        }),
    );
    let seekhead_len = 128usize;
    let info_pos = seekhead_len as u64;
    let tracks_pos = info_pos + info.len() as u64;
    let mut cursor = tracks_pos + tracks.len() as u64;
    let mut cues_body = Vec::new();
    for (start_ms, cluster) in &clusters {
        let mut position = ebml_uint(0xF7, 1);
        position.extend_from_slice(&ebml_uint(0xF1, cursor));
        let mut point = ebml_uint(0xB3, *start_ms);
        point.extend_from_slice(&ebml_elem(0xB7, &position));
        cues_body.extend_from_slice(&ebml_elem(0xBB, &point));
        cursor += cluster.len() as u64;
    }
    let cues = ebml_elem(0x1C53_BB6B, &cues_body);
    let mut seekhead_body = Vec::new();
    for (id, pos) in [(0x1549_A966u32, info_pos), (0x1654_AE6Bu32, tracks_pos), (0x1C53_BB6Bu32, cursor)] {
        let mut entry = ebml_elem(0x53AB, &id.to_be_bytes());
        entry.extend_from_slice(&ebml_uint(0x53AC, pos));
        seekhead_body.extend_from_slice(&ebml_elem(0x4DBB, &entry));
    }
    let mut seekhead = ebml_elem(0x114D_9B74, &seekhead_body);
    let pad = seekhead_len - seekhead.len() - 2;
    seekhead.push(0xEC);
    seekhead.push((pad as u8) | 0x80);
    seekhead.resize(seekhead_len, 0);

    let mut segment = seekhead;
    segment.extend_from_slice(&info);
    segment.extend_from_slice(&tracks);
    for (_, cluster) in &clusters {
        segment.extend_from_slice(cluster);
    }
    segment.extend_from_slice(&cues);
    let mut file = ebml_header("matroska");
    file.extend_from_slice(&ebml_elem(0x1853_8067, &segment));
    scratch.write("ZZ-TEST-sauts.mkv", &file)
}

/// Copie d'un MP4 de synthèse dont la description d'image (`avc1` de `stsd`) annonce d'autres dimensions.
fn mp4_declaring(scratch: &Scratch, spec: Spec, (width, height): (u16, u16)) -> std::path::PathBuf {
    let mut bytes = std::fs::read(video(spec)).expect("vidéo de synthèse");
    let find = |bytes: &[u8], from: usize, tag: &[u8]| {
        from + bytes[from..].windows(tag.len()).position(|w| w == tag).expect("boîte MP4")
    };
    let stsd = find(&bytes, 0, b"stsd");
    let size = find(&bytes, stsd, b"avc1") + 28;
    bytes[size..size + 2].copy_from_slice(&width.to_be_bytes());
    bytes[size + 2..size + 4].copy_from_slice(&height.to_be_bytes());
    scratch.write("ZZ-TEST-dimensions.mp4", &bytes)
}

/// #215. GIVEN un MKV qui annonce 320 x 180 pour un flux de 640 x 360 WHEN la lecture démarre THEN l'image, qui serait
/// rognée, n'est pas montrée, l'erreur est lisible, et le lecteur ouvre le fichier suivant.
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_an_mkv_stream_larger_than_its_container_says_when_opened_then_it_is_refused_and_the_next_file_plays() {
    let scratch = Scratch::new("dimensions-mkv");
    let mut harness = Harness::new();
    harness.open(&synthetic_mkv(&scratch, SHORT, Some((320, 180))));
    let events = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
    assert_eq!(failure_kind(&events), Some(ErrorKind::Unsupported), "{events:?}");
    play(&mut harness, SHORT);
}

/// #215. GIVEN un MP4 qui annonce 320 x 180 pour un flux de 640 x 360 WHEN il s'ouvre THEN il se lit en entier : son
/// pool suit le vrai flux.
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_an_mp4_stream_larger_than_its_container_says_when_opened_then_the_whole_image_plays() {
    let scratch = Scratch::new("dimensions-mp4");
    let mut harness = Harness::new();
    harness.open(&mp4_declaring(&scratch, SHORT, (320, 180)));
    let events = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
    assert!(matches!(events.last(), Some(Event::Started(s)) if (s.width, s.height) == (640, 360)), "{events:?}");
}

/// #215. GIVEN un fichier dont les dimensions ne s'écartent que de l'alignement du décodeur WHEN il s'ouvre THEN il
/// se lit comme avant.
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_container_within_decoder_alignment_when_opened_then_it_plays() {
    let scratch = Scratch::new("alignement");
    let mut harness = Harness::new();
    for size in [(640, 360), (640, 352), (640, 368)] {
        for path in [synthetic_mkv(&scratch, SHORT, Some(size)), mp4_declaring(&scratch, SHORT, size)] {
            harness.open(&path);
            let events = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
            assert!(matches!(events.last(), Some(Event::Started(_))), "{path:?} {size:?} : {events:?}");
        }
    }
}

/// Sauts de 5 s enchaînés sans arrêt (touche flèche maintenue) sur un MKV : aucune erreur ne doit apparaître, et la
/// lecture reprend après le dernier. Le défaut vivait dans le crédit du canal de paquets : un `Seek` pris alors que
/// la file du décodeur était pleine de paquets de l'époque précédente ne rendait au producteur que les octets de ces
/// paquets, parfois moins que l'image clé de la cible, et le canal restait muet jusqu'au délai de 4 s.
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_300_successive_seeks_in_an_mkv_when_they_follow_each_other_then_no_error_comes_and_playback_resumes() {
    let scratch = Scratch::new("sauts-mkv");
    let path = synthetic_mkv(&scratch, LONG, None);
    let mut harness = Harness::new();
    harness.open(&path);
    let events = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
    assert!(matches!(events.last(), Some(Event::Started(_))), "lecture non démarrée : {events:?}");
    harness.collect(Duration::from_millis(300));
    for notch in 0..300_i64 {
        harness.seek(seconds(notch * 5 % 18));
        let events = harness.collect(Duration::from_millis(90));
        assert!(failure_kind(&events).is_none(), "erreur au saut {notch} : {events:?}");
    }
    let target = seconds(4);
    harness.seek(target);
    let events = harness.collect(Duration::from_millis(2500));
    assert!(failure_kind(&events).is_none(), "erreur après la série de sauts : {events:?}");
    let positions = positions(&events);
    assert!(positions.iter().any(|p| *p >= target), "aucune image après la série de sauts : {positions:?}");
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_seek_past_the_end_when_it_completes_then_the_end_of_the_video_is_announced() {
    let mut harness = Harness::new();
    play(&mut harness, SHORT);
    harness.seek(seconds(10) + 500_000);
    let events = harness.wait_for(Duration::from_secs(10), |e| matches!(e, Event::Ended | Event::Failed { .. }));
    assert!(matches!(events.last(), Some(Event::Ended)), "{events:?}");
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_the_end_of_the_stream_when_the_last_image_is_shown_then_ended_comes_and_a_seek_replays() {
    let mut harness = Harness::new();
    play(&mut harness, SHORT);
    harness.seek(seconds(9) + 500_000);
    harness.wait_for(Duration::from_secs(15), |e| matches!(e, Event::Ended));
    harness.seek(seconds(2));
    let events = harness.collect(Duration::from_millis(1500));
    let positions = positions(&events);
    assert!(positions.first().is_some_and(|p| *p >= seconds(2)), "{positions:?}");
}

// --- C8 : fils tué ----------------------------------------------------------------------------------------------------

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_decoder_killed_during_playback_when_detected_then_a_readable_error_comes_and_a_new_file_plays() {
    let scratch = Scratch::new("c8");
    let (decoder, image) = unique_decoder(&scratch, "c8");
    let mut harness = Harness::with_decoder(decoder);
    play(&mut harness, LONG);
    harness.collect(Duration::from_millis(500));
    assert!(taskkill(&image), "le décodeur n'a pas pu être tué");
    let events = harness.wait_for(WAIT, is_failed);
    assert_eq!(failure_kind(&events), Some(ErrorKind::DecoderStopped), "{events:?}");
    // Le moteur accepte une nouvelle commande : un autre fichier est lu.
    let started = play(&mut harness, SHORT);
    assert_eq!(started.width, 640);
}

// --- C9, C10 : fichiers abîmés ----------------------------------------------------------------------------------------------

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_10_bit_or_422_h264_when_opened_then_a_typed_refusal_comes_and_an_8_bit_file_plays_afterwards() {
    use utsushi_analyze::corpus_mkv::{avcc_synthetic, build_reference_mkv};
    let scratch = Scratch::new("h264-10-bits");
    let mut harness = Harness::new();
    for (name, avcc, attendu) in [
        ("ZZ-TEST-10-bits.mkv", avcc_synthetic(110, 1, 2, 2), ErrorKind::UnsupportedBitDepth),
        ("ZZ-TEST-422-8-bits.mkv", avcc_synthetic(122, 2, 0, 0), ErrorKind::UnsupportedChroma),
    ] {
        let path = scratch.write(name, &build_reference_mkv("V_MPEG4/ISO/AVC", &avcc, None, &[], None));
        harness.open(&path);
        let events = harness.wait_for(WAIT, |e| is_failed(e) || is_started(e));
        assert_eq!(failure_kind(&events), Some(attendu), "{name} : {events:?}");
    }
    // Le lecteur reste utilisable : un fichier 8 bits se lit ensuite.
    play(&mut harness, SHORT);
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_12_bit_or_422_hevc_mkv_when_opened_then_typed_refusal_comes_and_an_8_bit_file_plays_afterwards() {
    use utsushi_analyze::corpus_mkv::{build_reference_mkv, hvcc_synthetic};
    let scratch = Scratch::new("hevc-a4");
    let mut harness = Harness::new();
    for (name, hvcc, expected) in [
        ("ZZ-TEST-hevc-12-bits.mkv", hvcc_synthetic(1, 4, 4), ErrorKind::UnsupportedBitDepth),
        ("ZZ-TEST-hevc-422-10-bits.mkv", hvcc_synthetic(2, 2, 2), ErrorKind::UnsupportedChroma),
        ("ZZ-TEST-hevc-444-10-bits.mkv", hvcc_synthetic(3, 2, 2), ErrorKind::UnsupportedChroma),
    ] {
        let path = scratch.write(name, &build_reference_mkv("V_MPEGH/ISO/HEVC", &hvcc, None, &[], None));
        harness.open(&path);
        let events = harness.wait_for(WAIT, |e| is_failed(e) || is_started(e));
        assert_eq!(failure_kind(&events), Some(expected), "{name}: {events:?}");
    }
    play(&mut harness, SHORT);
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_truncated_mp4_when_opened_then_an_error_is_shown_and_the_player_stays_alive() {
    let scratch = Scratch::new("c9");
    let bytes = std::fs::read(video(SHORT)).expect("vidéo de synthèse");
    let truncated = scratch.write("DEMO-tronque.mp4", &bytes[..bytes.len() / 3]);
    let mut harness = Harness::new();
    harness.open(&truncated);
    let events = harness.wait_for(WAIT, |e| is_failed(e) || is_started(e));
    let kind = failure_kind(&events).expect("une erreur est attendue");
    assert!(matches!(kind, ErrorKind::Corrupt | ErrorKind::Unsupported), "{kind:?}");
    play(&mut harness, SHORT);
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_damaged_files_when_opened_then_each_gives_a_readable_error_or_plays_and_never_hangs() {
    let scratch = Scratch::new("c10");
    let good = std::fs::read(video(SHORT)).expect("vidéo de synthèse");
    let mut header_damaged = good.clone();
    header_damaged[4..8].copy_from_slice(b"free");
    let mut lying_sizes = good.clone();
    lying_sizes[0..4].copy_from_slice(&u32::MAX.to_be_bytes());
    let random: Vec<u8> = (0..4096u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
    let cases = [
        ("DEMO-entete.mp4", header_damaged),
        ("DEMO-tailles.mp4", lying_sizes),
        ("DEMO-aleatoire.mp4", random),
        ("DEMO-vide.mp4", Vec::new()),
        ("DEMO-un-octet.mp4", vec![0]),
    ];
    let mut harness = Harness::new();
    for (name, bytes) in cases {
        let path = scratch.write(name, &bytes);
        harness.open(&path);
        let events = harness.wait_for(WAIT, |e| is_failed(e) || is_started(e));
        if let Some(Event::Failed { error, .. }) = events.last() {
            let text = error.to_string();
            assert!(
                !text.contains(name) && !text.contains("DEMO") && !text.contains('\\'),
                "chemin dans le message : {text}"
            );
        }
        harness.engine.send(Command::Close);
    }
    play(&mut harness, SHORT);
}

// --- C11 : fichier absent, interdit, autre format ---------------------------------------------------------------------------------

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_missing_file_when_opened_then_the_error_says_it_is_missing_and_the_player_stays_usable() {
    let scratch = Scratch::new("c11-absent");
    let mut harness = Harness::new();
    harness.open(&scratch.path("ZZ-TEST-absent.mp4"));
    let events = harness.wait_for(WAIT, is_failed);
    assert_eq!(failure_kind(&events), Some(ErrorKind::Missing));
    play(&mut harness, SHORT);
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_file_without_read_permission_when_opened_then_the_error_says_access_denied() {
    let scratch = Scratch::new("c11-refuse");
    let path = scratch.write("ZZ-TEST-interdit.mp4", b"x");
    let user = std::env::var("USERNAME").expect("USERNAME");
    let deny = |args: &[&str]| {
        std::process::Command::new("icacls").arg(&path).args(args).output().expect("icacls").status.success()
    };
    // Refus explicite de la lecture pour l'utilisateur courant (le refus l'emporte sur tout droit hérité).
    assert!(deny(&["/deny", &format!("{user}:(R)")]), "icacls /deny");
    let mut harness = Harness::new();
    harness.open(&path);
    let events = harness.wait_for(WAIT, is_failed);
    let kind = failure_kind(&events);
    // Nettoyage du refus avant toute assertion, pour que le dossier de test puisse être supprimé.
    assert!(deny(&["/remove:d", &user]), "icacls /remove:d");
    assert_eq!(kind, Some(ErrorKind::Denied));
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_folder_when_opened_then_it_is_not_reported_as_a_missing_permission() {
    let scratch = Scratch::new("c11-dossier");
    let mut harness = Harness::new();
    harness.open(scratch.dir());
    let events = harness.wait_for(WAIT, is_failed);
    assert_eq!(failure_kind(&events), Some(ErrorKind::OpenFailed));
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_an_mkv_when_opened_then_the_error_says_the_format_is_not_supported() {
    let scratch = Scratch::new("c11-mkv");
    // En-tête EBML Matroska valide (EBMLVersion = 1, DocType = "matroska") suivi d'un Segment vide :
    // la sonde l'identifie comme Matroska (CF1) et le principal le refuse avec Unsupported (C11).
    let mut bytes = vec![0x1A, 0x45, 0xDF, 0xA3, 0x8F, 0x42, 0x86, 0x81, 0x01, 0x42, 0x82, 0x88];
    bytes.extend_from_slice(b"matroska");
    bytes.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x80]);
    let path = scratch.write("DEMO-film.mkv", &bytes);
    let mut harness = Harness::new();
    harness.open(&path);
    let events = harness.wait_for(WAIT, is_failed);
    assert_eq!(failure_kind(&events), Some(ErrorKind::Unsupported));
    play(&mut harness, SHORT);
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_an_hevc_mp4_when_opened_then_the_error_says_the_format_is_not_supported() {
    let mut harness = Harness::new();
    harness.open(&video(HEVC));
    let events = harness.wait_for(WAIT, |e| is_failed(e) || is_started(e));
    assert_eq!(failure_kind(&events), Some(ErrorKind::Unsupported), "{events:?}");
}

// --- Fermeture ----------------------------------------------------------------------------------------------------------------------

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_closed_file_when_the_engine_shuts_down_then_it_stops_promptly_without_events() {
    let mut harness = Harness::new();
    play(&mut harness, SHORT);
    harness.engine.send(Command::Close);
    let started = std::time::Instant::now();
    let Harness { engine, events, .. } = harness;
    engine.shutdown();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(events.try_iter().all(|e| !matches!(e, Event::Failed { .. })));
}

// --- 2.4, C84 : fermer sans quitter ---------------------------------------------------------------------------------

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_playing_file_when_closed_then_the_decoder_stops_and_the_player_plays_a_new_file() {
    let mut harness = Harness::new();
    play(&mut harness, SHORT);
    harness.engine.send(Command::Close);
    // Les positions déjà en route arrivent d'abord ; ensuite plus rien : ni position, ni échec, ni fin.
    harness.collect(Duration::from_millis(500));
    let after = harness.collect(Duration::from_secs(2));
    assert!(after.is_empty(), "le décodeur continue après la fermeture : {after:?}");
    // Le lecteur reste utilisable : un autre fichier démarre.
    play(&mut harness, SHORT);
}

// --- C31 : la matrice de couleur choisie dans les préférences ------------------------------------------------------

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_color_matrix_chosen_in_the_preferences_when_files_are_played_then_it_applies_before_and_after_the_renderer_exists()
 {
    use utsushi_render::{ColorSetting, Matrix};
    let mut harness = Harness::new();
    // Avant le premier fichier : le rendu n'existe pas encore, le réglage de départ le porte.
    harness.engine.send(Command::SetColor(ColorSetting::Bt601));
    let first = play(&mut harness, SHORT);
    assert_eq!(first.matrix, Matrix::Bt601, "la matrice choisie l'emporte sur celle du flux (709)");
    assert!(!first.matrix_guessed, "un choix de l'utilisateur n'est pas une supposition");
    // Pendant la lecture, le rendu existe : le changement s'applique au fichier suivant.
    harness.engine.send(Command::SetColor(ColorSetting::Bt709));
    let second = play(&mut harness, SHORT);
    assert_eq!(second.matrix, Matrix::Bt709);
    // Retour à « automatique » : la matrice du flux revient (709 pour ce fichier de synthèse).
    harness.engine.send(Command::SetColor(ColorSetting::Bt601));
    harness.engine.send(Command::SetColor(ColorSetting::Auto));
    let third = play(&mut harness, SHORT);
    assert_eq!(third.matrix, Matrix::Bt709);
    assert!(!third.matrix_guessed, "la matrice est déclarée par le flux");
}

// --- 2.9 : image par image vers l'avant (C66, C67, C68) -------------------------------------------------------------

/// Attend la position de l'unique image montrée par un `StepFrame`, puis vérifie que le moteur reste immobile.
fn step_once(harness: &mut Harness) -> i64 {
    harness.engine.send(Command::StepFrame);
    let events = harness.wait_for(WAIT, |e| matches!(e, Event::Position { .. } | Event::Ended | Event::Failed { .. }));
    match events.last() {
        Some(Event::Position { us, .. }) => *us,
        other => panic!("une position d'image était attendue, reçu {other:?}"),
    }
}

/// C66. GIVEN une vidéo en pause WHEN `StepFrame` est répété 10 fois THEN exactement 10 images consécutives sont
/// affichées (`pts` strictement croissants), sans saut ni doublon, et le lecteur reste en pause après chacune.
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_paused_video_when_step_frame_is_repeated_ten_times_then_ten_consecutive_frames_are_shown() {
    let mut harness = Harness::new();
    play(&mut harness, SHORT);
    harness.engine.send(Command::Pause);
    // Vider les annonces déjà en route avant la pause, puis se caler au début pour connaître le numéro de chaque image.
    harness.collect(Duration::from_millis(300));
    harness.seek(0);
    let first = positions(&harness.wait_for(WAIT, |e| matches!(e, Event::Position { .. })))[0];
    assert_eq!(first, 0);
    assert!(positions(&harness.collect(Duration::from_millis(300))).is_empty(), "immobile en pause");

    let mut seen = Vec::with_capacity(10);
    for i in 1..=10u32 {
        let pts = step_once(&mut harness);
        let expected = SHORT.frame_time_us(i);
        assert!(pts.abs_diff(expected) < 500, "pas {i} : pts {pts}, attendu {expected} (liste : {seen:?})");
        seen.push(pts);
    }
    assert_eq!(seen.len(), 10);
    assert!(seen.windows(2).all(|w| w[0] < w[1]), "pts non strictement croissants : {seen:?}");
    // Le lecteur reste en pause après les 10 pas ; `Resume` repart normalement en lecture libre.
    assert!(positions(&harness.collect(Duration::from_millis(500))).is_empty(), "toujours en pause après 10 pas");
    harness.engine.send(Command::Resume);
    let resumed = positions(&harness.collect(Duration::from_millis(1200)));
    assert!(!resumed.is_empty() && resumed[0] > *seen.last().unwrap(), "reprise après image par image : {resumed:?}");
}

/// C67. GIVEN la dernière image WHEN `StepFrame` est répété THEN rien ne change et aucune erreur n'est affichée.
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_the_last_frame_when_step_frame_is_repeated_then_nothing_changes_and_no_error_is_raised() {
    let mut harness = Harness::new();
    play(&mut harness, SHORT);
    harness.engine.send(Command::Pause);
    harness.collect(Duration::from_millis(300));
    // Se placer à 3 images de la fin (image 297 sur 0..299), puis avancer pas à pas jusqu'à la dernière image (299).
    harness.seek(SHORT.frame_time_us(297));
    let start = positions(&harness.wait_for(WAIT, |e| matches!(e, Event::Position { .. })))[0];
    assert!(start.abs_diff(SHORT.frame_time_us(297)) < 500, "départ {start}");
    let f298 = step_once(&mut harness);
    let f299 = step_once(&mut harness);
    assert!(f298.abs_diff(SHORT.frame_time_us(298)) < 500 && f299.abs_diff(SHORT.frame_time_us(299)) < 500);

    // Le pas suivant découvre la fin du flux (`Ended`) sans changer d'image ; les répétitions suivantes ne produisent
    // ni position, ni erreur.
    for _ in 0..4 {
        harness.engine.send(Command::StepFrame);
    }
    let after = harness.collect(Duration::from_millis(800));
    assert!(positions(&after).is_empty(), "aucune nouvelle image après la dernière : {after:?}");
    assert!(failure_kind(&after).is_none(), "aucune erreur sur la dernière image : {after:?}");
}

/// C68. GIVEN une lecture en cours WHEN `StepFrame` est déclenché THEN la lecture se met en pause puis avance d'une
/// seule image.
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_playing_video_when_step_frame_is_triggered_then_playback_pauses_and_advances_by_one_frame() {
    let mut harness = Harness::new();
    play(&mut harness, LONG);
    let before = positions(&harness.collect(Duration::from_millis(700)));
    let stepped = step_once(&mut harness);
    if let Some(&last_before) = before.last() {
        assert!(stepped > last_before, "l'image du pas ({stepped}) doit suivre la dernière annoncée ({last_before})");
    }
    // Reste en pause ensuite : aucune position de plus pendant une seconde.
    let quiet = harness.collect(Duration::from_secs(1));
    assert!(positions(&quiet).is_empty(), "la lecture ne s'est pas arrêtée après le pas : {quiet:?}");
    assert!(failure_kind(&quiet).is_none());
}

/// C68, C69. GIVEN une lecture en cours et un seek en vol WHEN `StepFrame` arrive pendant le seek THEN la lecture
/// passe en pause sans émettre de `Step` pendant le seek : seule l'image cible est montrée et la vidéo reste en pause.
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_seek_in_flight_while_playing_when_step_frame_arrives_then_playback_pauses_at_the_target() {
    let mut harness = Harness::new();
    play(&mut harness, LONG);
    harness.collect(Duration::from_millis(500));
    let target = seconds(8);
    harness.seek(target);
    let seek_serial = harness.serial();
    harness.engine.send(Command::StepFrame);

    let events = harness.collect(Duration::from_millis(1500));
    assert!(failure_kind(&events).is_none(), "aucune erreur pendant le seek : {events:?}");
    let after_seek: Vec<i64> = events
        .iter()
        .filter_map(|e| match e {
            Event::Position { us, serial } if *serial == seek_serial => Some(*us),
            _ => None,
        })
        .collect();
    assert_eq!(after_seek.len(), 1, "la lecture devait rester en pause à la cible du seek : {after_seek:?}");
    assert!((target..=target + 100_000).contains(&after_seek[0]), "{after_seek:?}");
}

// --- 2.16 : indicateur de débit (C74, C75) ---------------------------------------------------------------------

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_a_running_decode_when_stats_is_sent_then_a_bitrate_event_comes_and_playback_continues() {
    let mut harness = Harness::new();
    play(&mut harness, SHORT);
    harness.engine.send(Command::Stats);
    let events = harness.wait_for(WAIT, |e| matches!(e, Event::Bitrate(_)));
    match events.last() {
        Some(Event::Bitrate(value)) => assert!(value.is_some(), "débit déclaré par l'encodeur de synthèse"),
        other => panic!("Bitrate attendu, reçu {other:?}"),
    }
    // La lecture continue : une position arrive encore après.
    let after = harness.wait_for(WAIT, |e| matches!(e, Event::Position { .. } | Event::Ended));
    assert!(!after.is_empty());
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn given_no_file_open_when_stats_is_sent_then_nothing_happens() {
    let harness = Harness::new();
    harness.engine.send(Command::Stats);
    let events = harness.collect(Duration::from_millis(500));
    assert!(events.is_empty(), "sans lecture en cours, Stats est sans effet : {events:?}");
}
