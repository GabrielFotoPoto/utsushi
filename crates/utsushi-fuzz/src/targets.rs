//! Les cibles : chaque analyseur d'une entrée qui ne vient pas du programme (fichier média, trame d'un processus
//! fils, fichiers de données de l'utilisateur).
//!
//! Seulement des crates sans interface ni GPU (`utsushi-analyze`, `-ipc`, `-store`) : le message de l'instance unique
//! (`utsushi-app`) et la ligne de commande (`utsushi-ui`) tirent Slint et wgpu, dont la construction en release a pris
//! plus de 30 minutes sur le runner. Ils attendent une crate légère qui porte `cmdline` et `wire`.
//!
//! Chaque contrôle exige l'absence de panique et, quand l'entrée est acceptée, un aller-retour stable : ce que
//! l'analyseur accepte, l'encodeur doit pouvoir le réécrire et le relire à l'identique.

use std::io::Cursor;
use std::path::Path;

use utsushi_analyze::MovDemuxer;
use utsushi_analyze::corpus::{reference_avi_file, reference_file, samples};
use utsushi_analyze::corpus_mkv::{
    mkv_samples, reference_mkv_h264, reference_mkv_header_strip, reference_mkv_hevc, reference_mkv_with_chapters,
};
use utsushi_analyze::corpus_mov::{mov_samples, reference_mov_h264, reference_mov_hevc};
use utsushi_analyze::demux::mkv::MkvDemuxer;
use utsushi_analyze::limits::{MAX_CODEC_PRIVATE_BYTES, MAX_VIDEO_PACKET_BYTES};
use utsushi_analyze::subtitles::pgs::{
    MAX_IMAGE_CUES, MAX_IMAGE_DIM, MAX_IMAGE_PIXELS, MAX_PALETTE_ENTRIES, PgsDecoder, parse_pgs_sup,
};
use utsushi_analyze::subtitles::srt::{
    MAX_CUE_DURATION_MS, MAX_CUE_LINES, MAX_CUE_TEXT_BYTES, MAX_CUES, MAX_TIME_MS, parse_srt,
};
use utsushi_audio::ac3::Ac3Decoder;
use utsushi_audio::{AudioDecoderSession, PcmFormat, ValidatedPcmBlock};
use utsushi_ipc::{Codec, ColorMatrix, ErrorCode, Message, PixelFormat, PoolInit, Role, Rotation, SeekMode};
use utsushi_ipc::{decode_frame, encode_frame, read_message};
use utsushi_store::prefs::{self, Preferences, Theme, WindowPlacement};
use utsushi_store::recent::RecentList;

use crate::harness::Target;

pub const ALL: &[Target] =
    &[PROBE, DEMUX_MOV, DEMUX_MKV, DECODE_MP3, DECODE_AC3, IPC, PREFERENCES, RECENT, SPS, HVCC, SRT, PGS];

const PROBE: Target = Target { name: "probe", seeds: probe_seeds, check: probe_check };
const DEMUX_MOV: Target = Target { name: "demux_mov", seeds: demux_mov_seeds, check: demux_mov_check };
const DEMUX_MKV: Target = Target { name: "demux_mkv", seeds: demux_mkv_seeds, check: demux_mkv_check };
const DECODE_MP3: Target = Target { name: "decode_mp3", seeds: decode_mp3_seeds, check: decode_mp3_check };
const DECODE_AC3: Target = Target { name: "decode_ac3", seeds: decode_ac3_seeds, check: decode_ac3_check };
const IPC: Target = Target { name: "ipc", seeds: ipc_seeds, check: ipc_check };
const PREFERENCES: Target = Target { name: "preferences", seeds: prefs_seeds, check: prefs_check };
const RECENT: Target = Target { name: "recent", seeds: recent_seeds, check: recent_check };
const SPS: Target = Target { name: "sps", seeds: sps_seeds, check: sps_check };
const HVCC: Target = Target { name: "hvcc", seeds: hvcc_seeds, check: hvcc_check };
const SRT: Target = Target { name: "srt", seeds: srt_seeds, check: srt_check };
const PGS: Target = Target { name: "pgs", seeds: pgs_seeds, check: pgs_check };

// --- SPS H.264 (bloc `avcC` et unité NAL, partagé par la sonde et le décodeur) ----------------------

fn sps_seeds() -> Vec<Vec<u8>> {
    use utsushi_analyze::corpus_mkv::{avcc_high_8_bit, avcc_synthetic, avcc_two_sps};
    let nal_of = |avcc: Vec<u8>| avcc[8..8 + usize::from(u16::from_be_bytes([avcc[6], avcc[7]]))].to_vec();
    vec![
        avcc_high_8_bit(),
        avcc_synthetic(110, 1, 2, 2),
        avcc_synthetic(122, 2, 0, 0),
        avcc_two_sps((100, 1, 0, 0), (110, 1, 2, 2)),
        // Un SPS seul (unité NAL complète).
        nal_of(avcc_synthetic(244, 3, 0, 0)),
    ]
}

/// Ni le bloc `avcC` (tous ses SPS) ni une unité NAL seule ne font paniquer ; un format accepté reste dans la norme.
pub fn sps_check(bytes: &[u8]) -> Result<(), String> {
    let in_range = |format: utsushi_ipc::h264::SpsFormat| {
        format.chroma_format_idc <= 3
            && (8..=14).contains(&format.bit_depth_luma)
            && (8..=14).contains(&format.bit_depth_chroma)
    };
    if let Ok(formats) = utsushi_ipc::h264::avcc_sps_formats(bytes)
        && !formats.into_iter().all(in_range)
    {
        return Err("format de SPS accepté hors norme (bloc avcC)".to_owned());
    }
    if let Ok(format) = utsushi_ipc::h264::sps_format(bytes)
        && !in_range(format)
    {
        return Err("format de SPS accepté hors norme (unité NAL)".to_owned());
    }
    Ok(())
}

// --- hvcC HEVC (en-tête, préfixe et configuration du décodeur) -------------------------------------

fn hvcc_seeds() -> Vec<Vec<u8>> {
    use utsushi_analyze::corpus_mkv::hvcc_synthetic;
    let with_one_nal = |mut hvcc: Vec<u8>, nal_type: u8| {
        hvcc[22] = 1;
        hvcc.extend_from_slice(&[nal_type, 0, 1, 0, 4, 0x42, 0x01, 0x01, 0x60]);
        hvcc
    };
    vec![
        hvcc_synthetic(1, 0, 0),
        hvcc_synthetic(1, 2, 2),
        hvcc_synthetic(2, 0, 0),
        with_one_nal(hvcc_synthetic(1, 0, 0), 33),
        with_one_nal(hvcc_synthetic(1, 2, 2), 33),
    ]
}

/// Même format pour `hvcC` complet et préfixe ; `CodecConfig::parse(Hevc)` reste cohérent avec l'en-tête.
pub fn hvcc_check(bytes: &[u8]) -> Result<(), String> {
    use utsushi_ipc::hevc::{HvccFormat, hvcc_format, hvcc_prefix_format};
    let format = hvcc_format(bytes);
    let prefix = hvcc_prefix_format(bytes, bytes.len());
    if let Ok(format) = format {
        let in_range = |format: HvccFormat| {
            format.chroma_format_idc <= 3
                && (8..=15).contains(&format.bit_depth_luma)
                && (8..=15).contains(&format.bit_depth_chroma)
        };
        if !in_range(format) {
            return Err("format hvcC accepté hors norme".to_owned());
        }
        if prefix != Ok(format) {
            return Err("préfixe hvcC différent du format complet".to_owned());
        }
    }
    #[cfg(windows)]
    {
        let format = format.ok();
        let parsed = utsushi_media::annexb::CodecConfig::parse(utsushi_ipc::Codec::Hevc, bytes);
        match &parsed {
            Ok(cfg) => {
                let Some(format) = format else {
                    return Err("CodecConfig accepté alors que hvcC est invalide".to_owned());
                };
                let ok_nv12 = format.is_nv12() && cfg.pixel_format == utsushi_ipc::PixelFormat::Nv12;
                let ok_p010 = format.is_main10_420() && cfg.pixel_format == utsushi_ipc::PixelFormat::P010;
                if !ok_nv12 && !ok_p010 {
                    return Err("CodecConfig accepté pour un hvcC hors NV12/Main 10 4:2:0".to_owned());
                }
            }
            Err(error) => {
                if error.code == utsushi_ipc::ErrorCode::UnsupportedBitDepth
                    && !format.is_some_and(|f| f.chroma_format_idc == 1 && !f.is_nv12() && !f.is_main10_420())
                {
                    return Err("UnsupportedBitDepth incohérent avec hvcC".to_owned());
                }
                if error.code == utsushi_ipc::ErrorCode::UnsupportedChroma
                    && !format.is_some_and(|format| format.chroma_format_idc != 1)
                {
                    return Err("UnsupportedChroma sans hvcC non 4:2:0".to_owned());
                }
            }
        }
    }
    Ok(())
}

// --- Sonde MP4 (processus d'analyse) ---------------------------------------------------------------

fn probe_seeds() -> Vec<Vec<u8>> {
    const MAX_SEED_LEN: usize = 64 * 1024;
    let mut seeds = vec![reference_file(), reference_avi_file()];
    seeds.extend(samples().into_iter().map(|s| s.bytes).filter(|bytes| bytes.len() <= MAX_SEED_LEN));
    seeds
}

pub fn probe_check(bytes: &[u8]) -> Result<(), String> {
    match utsushi_analyze::probe(Cursor::new(bytes)) {
        Ok(info) => Message::Probe(info).validate().map_err(|e| format!("sonde hors contrat : {e}")),
        Err(error) => {
            let _ = (error.code(), error.to_string());
            Ok(())
        }
    }
}

// --- Démultiplexeur MOV (processus d'analyse, F.2b) ------------------------------------------------

fn demux_mov_seeds() -> Vec<Vec<u8>> {
    const MAX_SEED_LEN: usize = 64 * 1024;
    let mut seeds = vec![reference_mov_h264(), reference_mov_hevc()];
    seeds.extend(mov_samples().into_iter().map(|s| s.bytes).filter(|bytes| bytes.len() <= MAX_SEED_LEN));
    seeds
}

pub fn demux_mov_check(bytes: &[u8]) -> Result<(), String> {
    match MovDemuxer::open(Cursor::new(bytes)) {
        Ok(mut demux) => {
            let track = demux.track();
            if track.width == 0 || track.height == 0 || track.codec_private.is_empty() {
                return Err("piste MOV acceptée avec métadonnées invalides".to_owned());
            }
            for _ in 0..8 {
                if demux.next_packet().is_err() {
                    break;
                }
            }
            let _ = demux.seek(5_000_000);
            let _ = demux.next_packet();
            Ok(())
        }
        Err(error) => {
            let _ = (error.code(), error.to_string());
            Ok(())
        }
    }
}

// --- Démultiplexeur MKV (F.2c, processus d'analyse) ------------------------------------------------

fn demux_mkv_seeds() -> Vec<Vec<u8>> {
    const MAX_SEED_LEN: usize = 64 * 1024;
    let mut seeds =
        vec![reference_mkv_h264(), reference_mkv_hevc(), reference_mkv_header_strip(), reference_mkv_with_chapters()];
    seeds.extend(mkv_samples().into_iter().map(|s| s.bytes).filter(|bytes| bytes.len() <= MAX_SEED_LEN));
    seeds
}

pub fn demux_mkv_check(bytes: &[u8]) -> Result<(), String> {
    let mut demux = match MkvDemuxer::open(Cursor::new(bytes)) {
        Ok(d) => d,
        Err(err) => {
            let _ = (err.code(), err.to_string());
            return Ok(());
        }
    };
    let cfg = demux.video_config();
    if !matches!(cfg.codec, Codec::H264 | Codec::Hevc) {
        return Err(format!("codec vidéo inattendu : {:?}", cfg.codec));
    }
    if cfg.width == 0 || cfg.height == 0 {
        return Err("dimensions vidéo nulles acceptées".to_owned());
    }
    if cfg.codec_private.len() > MAX_CODEC_PRIVATE_BYTES {
        return Err("CodecPrivate dépasse 64 Kio".to_owned());
    }
    let chapters = demux.chapters();
    if chapters.len() > utsushi_ipc::limits::MAX_CHAPTERS {
        return Err("chapitres MKV dépassent MAX_CHAPTERS".to_owned());
    }
    if !chapters.windows(2).all(|w| w[0].start_ms <= w[1].start_ms) {
        return Err("chapitres MKV non triés par temps".to_owned());
    }
    if chapters.iter().any(|c| c.start_ms > utsushi_ipc::limits::MAX_DURATION_MS) {
        return Err("chapitre MKV au-delà de MAX_DURATION_MS".to_owned());
    }
    for _ in 0..64 {
        match demux.next_packet() {
            Ok(Some(pkt)) => {
                if pkt.data.len() > MAX_VIDEO_PACKET_BYTES {
                    return Err("paquet vidéo dépasse 16 Mio".to_owned());
                }
            }
            Ok(None) => break,
            Err(err) => {
                let _ = (err.code(), err.to_string());
                return Ok(());
            }
        }
    }
    if demux.seek(5_000_000).is_ok() {
        for _ in 0..4 {
            match demux.next_packet() {
                Ok(Some(pkt)) => {
                    if pkt.data.len() > MAX_VIDEO_PACKET_BYTES {
                        return Err("paquet vidéo après seek dépasse 16 Mio".to_owned());
                    }
                }
                Ok(None) | Err(_) => break,
            }
        }
    }
    Ok(())
}

// --- Décodeur MP3 Symphonia (fils audio S.2, LOT-SON.md:310) ---------------------------------------

fn encode_synchsafe(len: usize) -> [u8; 4] {
    let n = len as u32;
    [((n >> 21) & 0x7F) as u8, ((n >> 14) & 0x7F) as u8, ((n >> 7) & 0x7F) as u8, (n & 0x7F) as u8]
}

fn minimal_mp3_frame() -> Vec<u8> {
    // MPEG-1 Layer III, 128 kbps, 44 100 Hz, stéréo sans CRC : taille de trame = 417 octets.
    let mut frame = vec![0u8; 417];
    frame[0] = 0xFF;
    frame[1] = 0xFB;
    frame[2] = 0x90;
    frame[3] = 0x00;
    frame
}

fn decode_mp3_seeds() -> Vec<Vec<u8>> {
    let frame = minimal_mp3_frame();

    // 1. Flux MP3 minimal valide (deux trames MPEG-1 Layer III fictives).
    let mut valid = Vec::with_capacity(frame.len() * 2);
    valid.extend_from_slice(&frame);
    valid.extend_from_slice(&frame);

    // 2. Tags ID3v2.4 imbriquant un en-tête ID3v2.3 fictif suivi d'une trame MP3.
    let mut inner_id3 = b"ID3\x03\x00\x00".to_vec();
    let tit2 = b"TIT2\x00\x00\x00\x0B\x00\x00\x00ZZ-TEST-mp3";
    inner_id3.extend_from_slice(&encode_synchsafe(tit2.len()));
    inner_id3.extend_from_slice(tit2);
    let mut nested_id3 = b"ID3\x04\x00\x00".to_vec();
    nested_id3.extend_from_slice(&encode_synchsafe(inner_id3.len()));
    nested_id3.extend_from_slice(&inner_id3);
    nested_id3.extend_from_slice(&frame);

    // 3. ID3v2.4 avec drapeaux étendu + désynchronisation et faux syncword dans le corps du tag.
    let mut complex_id3 = b"ID3\x04\x00\xC0".to_vec();
    let body = b"\x00\x00\x00\x06\x01\x00\xFF\xFB\x90\x00\xFF\x00\xE0\x00";
    complex_id3.extend_from_slice(&encode_synchsafe(body.len()));
    complex_id3.extend_from_slice(body);
    complex_id3.extend_from_slice(&frame);

    // 4. Faux en-têtes de trame MP3 (syncwords corrompus / bitrate interdit / tronqué).
    let fake_headers = vec![
        0xFF, 0xFB, 0xFF, 0xFF, 0x00, 0x00, 0xFF, 0xFA, 0x90, 0x00, 0xFF, 0xF3, 0xF0, 0x00, 0xFF, 0xE0, 0x00, 0x00,
    ];

    // 5. Tag ID3v2.4 à taille synchsafe maximale suivi d'un faux en-tête de trame.
    let giant_id3 = b"ID3\x04\x00\x00\x7F\x7F\x7F\x7F\xFF\xFB\x90\x00".to_vec();

    vec![valid, nested_id3, complex_id3, fake_headers, giant_id3]
}

pub fn decode_mp3_check(bytes: &[u8]) -> Result<(), String> {
    let mut session = match AudioDecoderSession::open_bytes(bytes.to_vec(), Some("mp3")) {
        Ok(s) => s,
        Err(_) => return Ok(()),
    };
    let format = PcmFormat::new(session.sample_rate(), session.channels())
        .map_err(|e| format!("format PCM hors contrat accepté par decode_mp3 : {e}"))?;
    let mut block = Vec::new();
    for _ in 0..16 {
        match session.next_block(&mut block) {
            Ok(Some((_frames, _pts_us))) => {
                ValidatedPcmBlock::validate(format, &block)
                    .map_err(|e| format!("bloc PCM invalide émis par decode_mp3 : {e}"))?;
            }
            Ok(None) | Err(_) => break,
        }
    }
    Ok(())
}

// --- AC-3 / E-AC-3 (oxideav-ac3 dans le fils confiné) -----------------------------------------------

/// Format d'entrée : octet 0 (bit 0 = E-AC-3, bits 1 et 2 = fréquence du décodeur : 48, 44,1, 32 ou 24 kHz), puis des
/// paquets `[longueur sur 2 octets, modulo 20 000, plus 1][octets]` (le dernier peut être tronqué). La longueur peut
/// dépasser le plafond de 16 Kio de `Ac3Decoder`.
const AC3_FUZZ_RATES: [u32; 4] = [48_000, 44_100, 32_000, 24_000];

fn ac3_packet(header: [u8; 6], len: usize) -> Vec<u8> {
    let mut packet = u16::try_from(len - 1).expect("longueur").to_be_bytes().to_vec();
    let mut body = header.to_vec();
    body.resize(len, 0);
    packet.extend_from_slice(&body);
    packet
}

fn decode_ac3_seeds() -> Vec<Vec<u8>> {
    let eac3_48 = [0x0B, 0x77, 0x00, 0x00, 0x00, 0x80]; // fscod 48 kHz, bsid 16
    let ac3_48 = [0x0B, 0x77, 0x00, 0x00, 0x00, 0x40]; // fscod 48 kHz, bsid 8
    let eac3_441 = [0x0B, 0x77, 0x00, 0x00, 0x40, 0x80]; // fscod 44,1 kHz
    let eac3_24 = [0x0B, 0x77, 0x00, 0x00, 0xC0, 0x80]; // fscod 3, fscod2 0 : 24 kHz
    let join = |flags: u8, parts: Vec<Vec<u8>>| {
        let mut all = vec![flags];
        parts.into_iter().for_each(|p| all.extend(p));
        all
    };
    vec![
        join(1, vec![ac3_packet(eac3_48, 1025), ac3_packet(eac3_48, 1025)]),
        join(0, vec![ac3_packet(ac3_48, 769), ac3_packet(ac3_48, 769)]),
        join(1, vec![ac3_packet(eac3_48, 513), ac3_packet(eac3_441, 513)]),
        join(1, vec![ac3_packet(eac3_48, 16 * 1024)]),
        join(1, vec![ac3_packet(eac3_48, 17_000)]),
        join(1 | (1 << 1), vec![ac3_packet(eac3_441, 1025), ac3_packet(eac3_441, 1025)]),
        join(1 | (3 << 1), vec![ac3_packet(eac3_24, 1025), ac3_packet(eac3_24, 1025)]),
        vec![1],
    ]
}

pub fn decode_ac3_check(bytes: &[u8]) -> Result<(), String> {
    use utsushi_audio::ac3::{Ac3Error, MAX_AC3_PACKET_BYTES};
    let Some((&flags, mut rest)) = bytes.split_first() else { return Ok(()) };
    let rate = AC3_FUZZ_RATES[usize::from(flags >> 1) & 3];
    let Ok(mut decoder) = Ac3Decoder::new(flags & 1 == 1, rate, 6) else { return Ok(()) };
    let mut out = Vec::new();
    while rest.len() >= 2 {
        let wanted = usize::from(u16::from_be_bytes([rest[0], rest[1]])) % 20_000 + 1;
        let tail = &rest[2..];
        let (packet, next) = tail.split_at(wanted.min(tail.len()));
        rest = next;
        out.clear();
        let result = decoder.decode_packet(packet, &mut out);
        if packet.len() > MAX_AC3_PACKET_BYTES && result != Err(Ac3Error::Fatal(ErrorCode::LimitExceeded)) {
            return Err(format!("paquet de {} octets non refusé : {result:?}", packet.len()));
        }
        if out.iter().any(|s| !s.is_finite()) {
            return Err("échantillon non fini émis par decode_ac3".to_string());
        }
        let channels = usize::from(decoder.channels().unwrap_or(1));
        if !out.len().is_multiple_of(channels) {
            return Err(format!("{} échantillons pour {channels} canaux", out.len()));
        }
    }
    Ok(())
}

// --- Trames IPC (principal et fils) ----------------------------------------------------------------

fn ipc_seeds() -> Vec<Vec<u8>> {
    let pool = PoolInit {
        epoch: 1,
        luid: 0x1234,
        width: 1920,
        height: 1080,
        matrix: ColorMatrix::Bt709,
        full_range: false,
        pixel_format: PixelFormat::Nv12,
        sar: None,
        rotation: Rotation::Deg0,
        handles: vec![0x10, 0x20, 0x30],
        fence: 0x40,
        decoder: "Decodeur de test".to_owned(),
    };
    let mut messages = vec![
        Message::Hello { role: Role::Analyze },
        Message::Open { epoch: 1, file_handle: 0x1C8, start_us: 0 },
        Message::PoolInit(pool),
        Message::FrameReady { epoch: 1, slot: 2, fence_val: 9, pts_us: 40_000 },
        Message::FrameRelease { epoch: 1, slot: 2, fence_val: 9 },
        Message::Eos { epoch: 1 },
        Message::Error { code: ErrorCode::CorruptMedia },
        Message::Seek { epoch: 2, mode: SeekMode::Precise, target_us: 5_000_000 },
        Message::Step { epoch: 2 },
        Message::Rate { epoch: 2, rate_permille: 1500 },
        Message::Stats { epoch: 2 },
        Message::OpenAudio { epoch: 1, file_handle: 0x1C8, start_us: 0, track_id: 2 },
        Message::SelectAudioTrack { epoch: 1, track_id: 3 },
        Message::AudioTrackReply { epoch: 1, track_id: 3, code: None, sample_rate: 48_000, channels: 6 },
        Message::AudioTrackReply {
            epoch: 1,
            track_id: 3,
            code: Some(ErrorCode::UnsupportedAudio),
            sample_rate: 0,
            channels: 0,
        },
    ];
    if let Ok(info) = utsushi_analyze::probe(Cursor::new(reference_file())) {
        messages.push(Message::Probe(info));
    }
    messages
        .iter()
        .filter_map(|message| {
            let mut frame = Vec::new();
            encode_frame(message, &mut frame).ok()?;
            Some(frame[4..].to_vec())
        })
        .collect()
}

pub fn ipc_check(bytes: &[u8]) -> Result<(), String> {
    // Le même flux lu comme un flux de trames (avec son préfixe de longueur) : seule l'absence de panique compte.
    let _ = read_message(&mut &bytes[..]);
    let Ok(message) = decode_frame(bytes) else { return Ok(()) };
    message.validate().map_err(|e| format!("trame acceptée mais hors contrat : {e}"))?;
    let mut again = Vec::new();
    encode_frame(&message, &mut again).map_err(|e| format!("trame acceptée mais non réécrivable : {e}"))?;
    match decode_frame(&again[4..]) {
        Ok(back) if back == message => Ok(()),
        _ => Err("la trame acceptée ne se relit pas à l'identique".to_owned()),
    }
}

// --- Préférences (fichier TOML de l'utilisateur) ---------------------------------------------------

fn prefs_seeds() -> Vec<Vec<u8>> {
    let custom = Preferences {
        theme: Theme::Light,
        recents: false,
        always_on_top: true,
        window: Some(WindowPlacement { x: -20, y: 40, width: 1280, height: 720 }),
        ..Preferences::default()
    };
    [Preferences::default(), custom].iter().map(|p| prefs::render(p).into_bytes()).collect()
}

pub fn prefs_check(bytes: &[u8]) -> Result<(), String> {
    let Ok(parsed) = prefs::parse(bytes) else { return Ok(()) };
    match prefs::parse(prefs::render(&parsed).as_bytes()) {
        Ok(back) if back == parsed => Ok(()),
        _ => Err("des préférences acceptées ne se relisent pas à l'identique".to_owned()),
    }
}

// --- Fichiers récents ------------------------------------------------------------------------------

fn recent_seeds() -> Vec<Vec<u8>> {
    let mut list = RecentList::default();
    for (day, name) in ["a.mp4", "b.mkv", "c d.mp4"].iter().enumerate() {
        let path = Path::new(r"D:\Videos").join(format!("ZZ-TEST-{name}"));
        let _ = list.push(&path, 1_800_000_000 + day as u64);
    }
    vec![list.render().into_bytes(), RecentList::default().render().into_bytes()]
}

pub fn recent_check(bytes: &[u8]) -> Result<(), String> {
    let Ok(parsed) = RecentList::parse(bytes) else { return Ok(()) };
    match RecentList::parse(parsed.render().as_bytes()) {
        Ok(back) if back == parsed => Ok(()),
        _ => Err("des récents acceptés ne se relisent pas à l'identique".to_owned()),
    }
}

// --- Sous-titres SRT ------------------------------------------------------------------------------

fn srt_seeds() -> Vec<Vec<u8>> {
    vec![
        include_bytes!("../../../fuzz/seeds/srt/01-valid.srt").to_vec(),
        include_bytes!("../../../fuzz/seeds/srt/02-bom-utf8.srt").to_vec(),
        include_bytes!("../../../fuzz/seeds/srt/03-utf16le.srt").to_vec(),
        include_bytes!("../../../fuzz/seeds/srt/04-cp1252.srt").to_vec(),
        include_bytes!("../../../fuzz/seeds/srt/05-hostile.srt").to_vec(),
        include_bytes!("../../../fuzz/seeds/srt/06-utf16-invalide.srt").to_vec(),
    ]
}

/// Une entree SRT acceptee reste dans les bornes, sans controle, surcharge BiDi ni balise executable.
pub fn srt_check(bytes: &[u8]) -> Result<(), String> {
    let Ok(cues) = parse_srt(bytes) else { return Ok(()) };
    if cues.is_empty() || cues.len() > MAX_CUES {
        return Err("nombre de cues SRT accepte hors bornes".to_owned());
    }
    for cue in &cues {
        if cue.start_ms >= cue.end_ms || cue.end_ms > MAX_TIME_MS || cue.end_ms - cue.start_ms > MAX_CUE_DURATION_MS {
            return Err("minutage SRT accepte hors bornes".to_owned());
        }
        if cue.lines.is_empty() || cue.lines.len() > MAX_CUE_LINES {
            return Err("lignes d'une cue SRT acceptee hors bornes".to_owned());
        }
        let mut text_bytes = 0usize;
        for line in &cue.lines {
            if line.spans.is_empty() {
                return Err("ligne SRT acceptee sans texte".to_owned());
            }
            let text = line.plain_text();
            if text.is_empty() {
                return Err("ligne SRT acceptee vide".to_owned());
            }
            text_bytes += text.len();
            if text.chars().any(|c| {
                (c as u32) <= 0x1F
                    || (0x7F..=0x9F).contains(&(c as u32))
                    || (0x200B..=0x200D).contains(&(c as u32))
                    || (0x2028..=0x2029).contains(&(c as u32))
                    || (0x202A..=0x202E).contains(&(c as u32))
                    || (0x2061..=0x2064).contains(&(c as u32))
                    || (0x2066..=0x2069).contains(&(c as u32))
                    || c == '\u{2060}'
                    || (0xE0000..=0xE007F).contains(&(c as u32))
                    || c == '\u{180E}'
                    || c == '\u{3164}'
                    || c == '\u{FFA0}'
                    || c == '\u{FEFF}'
            }) {
                return Err("texte SRT accepte avec controle ou surcharge BiDi".to_owned());
            }
        }
        if text_bytes > MAX_CUE_TEXT_BYTES {
            return Err("texte d'une cue SRT acceptee hors bornes".to_owned());
        }
    }
    Ok(())
}

// --- Sous-titres PGS ------------------------------------------------------------------------------

fn pgs_seeds() -> Vec<Vec<u8>> {
    vec![
        include_bytes!("../../../fuzz/seeds/pgs/01-two-epochs.sup").to_vec(),
        include_bytes!("../../../fuzz/seeds/pgs/02-multi-object-crop.sup").to_vec(),
        include_bytes!("../../../fuzz/seeds/pgs/03-hostile-dimensions.sup").to_vec(),
        include_bytes!("../../../fuzz/seeds/pgs/04-hostile-rle.sup").to_vec(),
        include_bytes!("../../../fuzz/seeds/pgs/05-invalid-palette.sup").to_vec(),
        include_bytes!("../../../fuzz/seeds/pgs/06-truncated.sup").to_vec(),
    ]
}

fn check_pgs_cues(cues: &[utsushi_analyze::subtitles::pgs::SubtitleImageCue]) -> Result<(), String> {
    if cues.len() > MAX_IMAGE_CUES {
        return Err("nombre de cues PGS accepte hors bornes".to_owned());
    }
    for cue in cues {
        if cue.start_ms >= cue.end_ms || cue.end_ms > MAX_TIME_MS || cue.end_ms - cue.start_ms > MAX_CUE_DURATION_MS {
            return Err("minutage PGS accepte hors bornes".to_owned());
        }
        if cue.width == 0
            || cue.height == 0
            || cue.width > MAX_IMAGE_DIM
            || cue.height > MAX_IMAGE_DIM
            || cue.canvas_width == 0
            || cue.canvas_height == 0
            || cue.canvas_width > MAX_IMAGE_DIM
            || cue.canvas_height > MAX_IMAGE_DIM
        {
            return Err("dimensions PGS acceptees hors bornes".to_owned());
        }
        if usize::from(cue.width) * usize::from(cue.height) > MAX_IMAGE_PIXELS {
            return Err("aire d'image PGS acceptee hors bornes".to_owned());
        }
        if cue.x.checked_add(cue.width).is_none_or(|end| end > cue.canvas_width)
            || cue.y.checked_add(cue.height).is_none_or(|end| end > cue.canvas_height)
        {
            return Err("position d'image PGS hors canevas".to_owned());
        }
        if cue.palette.is_empty() || cue.palette.len() > MAX_PALETTE_ENTRIES {
            return Err("taille de palette PGS hors bornes".to_owned());
        }
        if cue.pixels.len() != usize::from(cue.width) * usize::from(cue.height) {
            return Err("taille du tampon de pixels PGS incoherente".to_owned());
        }
        for &[r, g, b, a] in &cue.palette {
            if r > a || g > a || b > a {
                return Err("entree de palette PGS non premultipliee".to_owned());
            }
        }
        if cue.pixels.iter().any(|&px| usize::from(px) >= cue.palette.len()) {
            return Err("pixel PGS referencant un index hors palette".to_owned());
        }
    }
    Ok(())
}

/// Une entree PGS (`.sup` ou bloc MKV brut) ne panique jamais et toute cue acceptee respecte les bornes.
pub fn pgs_check(bytes: &[u8]) -> Result<(), String> {
    if let Ok(cues) = parse_pgs_sup(bytes) {
        check_pgs_cues(&cues)?;
    }
    let mut dec = PgsDecoder::new();
    if dec.push_mkv_block(1_000, bytes).is_ok() {
        let cues = dec.finish();
        check_pgs_cues(&cues)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_chaque_cible_when_on_applique_ses_entrees_de_depart_then_toutes_passent() {
        for target in ALL {
            let seeds = (target.seeds)();
            assert!(!seeds.is_empty(), "{} : aucune entrée de départ", target.name);
            for seed in seeds {
                assert_eq!((target.check)(&seed), Ok(()), "{}", target.name);
            }
        }
    }

    #[test]
    fn given_une_entree_vide_ou_invalide_when_on_appelle_les_controles_publics_then_aucun_invariant_n_est_viole() {
        for input in [&[][..], b"\x00\xff\xfe\xfd", b"version = 999\n"] {
            assert_eq!(probe_check(input), Ok(()));
            assert_eq!(demux_mov_check(input), Ok(()));
            assert_eq!(demux_mkv_check(input), Ok(()));
            assert_eq!(decode_mp3_check(input), Ok(()));
            assert_eq!(decode_ac3_check(input), Ok(()));
            assert_eq!(ipc_check(input), Ok(()));
            assert_eq!(prefs_check(input), Ok(()));
            assert_eq!(recent_check(input), Ok(()));
            assert_eq!(hvcc_check(input), Ok(()));
            assert_eq!(srt_check(input), Ok(()));
            assert_eq!(pgs_check(input), Ok(()));
        }
    }

    #[test]
    fn given_graine_mp3_valide_when_ouverte_then_symphonia_mp3_decode_reellement() {
        let seeds = decode_mp3_seeds();
        let mut session = AudioDecoderSession::open_bytes(seeds[0].clone(), Some("mp3"))
            .expect("la graine MP3 de départ doit passer par le décodeur MP3 Symphonia");
        assert_eq!(session.decoder_name(), "symphonia-mp3");
        let mut block = Vec::new();
        let got = session.next_block(&mut block).expect("décodage premier bloc MP3");
        assert!(got.is_some() && !block.is_empty());
    }

    #[test]
    fn given_graines_mp3_when_comparees_au_corpus_libfuzzer_then_identiques_octet_a_octet() {
        let seeds = decode_mp3_seeds();
        let names =
            ["01-valid.bin", "02-nested-id3.bin", "03-complex-id3.bin", "04-fake-headers.bin", "05-giant-id3.bin"];
        assert_eq!(seeds.len(), names.len(), "nombre de graines MP3 différent des fichiers attendus");
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fuzz/seeds/decode_mp3");
        for (name, expected) in names.iter().zip(seeds.iter()) {
            let path = dir.join(name);
            let actual = std::fs::read(&path)
                .unwrap_or_else(|e| panic!("graine libFuzzer manquante ({}) : {e}", path.display()));
            assert_eq!(&actual, expected, "graine libFuzzer désynchronisée : {name}");
        }
    }

    #[test]
    fn given_graines_ac3_when_comparees_au_corpus_libfuzzer_then_identiques_octet_a_octet() {
        let seeds = decode_ac3_seeds();
        let names = [
            "01-eac3.bin",
            "02-ac3.bin",
            "03-changement-frequence.bin",
            "04-paquet-maximal.bin",
            "05-paquet-trop-gros.bin",
            "06-eac3-44100.bin",
            "07-eac3-24000.bin",
            "08-minimal.bin",
        ];
        assert_eq!(seeds.len(), names.len(), "nombre de graines AC-3 différent des fichiers attendus");
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fuzz/seeds/decode_ac3");
        for (name, expected) in names.iter().zip(seeds.iter()) {
            let path = dir.join(name);
            let actual = std::fs::read(&path)
                .unwrap_or_else(|e| panic!("graine libFuzzer manquante ({}) : {e}", path.display()));
            assert_eq!(&actual, expected, "graine libFuzzer désynchronisée : {name}");
        }
    }

    #[test]
    fn given_graines_hvcc_when_comparees_au_corpus_libfuzzer_then_identiques_octet_a_octet() {
        let seeds = hvcc_seeds();
        let names = ["01-8bits.bin", "02-10bits.bin", "03-422.bin", "04-8bits-nal.bin", "05-10bits-nal.bin"];
        assert_eq!(seeds.len(), names.len(), "nombre de graines hvcc différent des fichiers attendus");
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fuzz/seeds/hvcc");
        for (name, expected) in names.iter().zip(seeds.iter()) {
            let path = dir.join(name);
            let actual = std::fs::read(&path)
                .unwrap_or_else(|e| panic!("graine libFuzzer manquante ({}) : {e}", path.display()));
            assert_eq!(&actual, expected, "graine libFuzzer désynchronisée : {name}");
        }
    }
}
