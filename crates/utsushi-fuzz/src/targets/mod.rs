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
use utsushi_analyze::corpus_avi::{AviIndex, SynthAviSpec, build_synth_avi};
use utsushi_analyze::corpus_mkv::{
    mkv_samples, reference_mkv_h264, reference_mkv_header_strip, reference_mkv_hevc, reference_mkv_with_chapters,
};
use utsushi_analyze::corpus_mov::{mov_samples, reference_mov_h264, reference_mov_hevc};
use utsushi_analyze::demux::avi::AviDemuxer;
use utsushi_analyze::demux::mkv::MkvDemuxer;
use utsushi_analyze::limits::{MAX_CODEC_PRIVATE_BYTES, MAX_VIDEO_PACKET_BYTES};
use utsushi_audio::ac3::Ac3Decoder;
use utsushi_audio::{AudioDecoderSession, PcmFormat, ValidatedPcmBlock};
use utsushi_ipc::{
    Codec, ColorMatrix, Container, ErrorCode, Message, PixelFormat, PoolInit, ProbeInfo, Role, Rotation, SeekMode,
    SubtitleCue, SubtitleImageHeader, SubtitleLine, SubtitleSpan, Title, TrackInfo, TrackKind,
};
use utsushi_ipc::{decode_frame, encode_frame, read_message};
#[cfg(any(windows, target_os = "macos"))]
use utsushi_store::intro::IntroCache;
use utsushi_store::prefs::{self, Preferences, Theme, WindowPlacement};
use utsushi_store::recent::RecentList;

pub mod ass;
pub mod ass_scene;
pub mod pgs;
pub mod srt;
pub mod tx3g;
pub mod vobsub;
pub mod webvtt;

pub use ass::ass_check;
pub use ass_scene::ass_scene_check;
pub use pgs::pgs_check;
pub use srt::srt_check;
pub use tx3g::tx3g_check;
pub use vobsub::vobsub_check;
pub use webvtt::webvtt_check;

use crate::harness::Target;

pub const ALL: &[Target] = &[
    PROBE,
    DEMUX_MOV,
    DEMUX_MKV,
    DEMUX_AVI,
    DECODE_MP3,
    DECODE_AC3,
    IPC,
    IPC_LOUDNESS,
    REPLAYGAIN_TAGS,
    PREFERENCES,
    RECENT,
    // Le module n'existe que là où le lecteur existe (le fuzzing guidé, sous Linux, ne l'a pas).
    #[cfg(any(windows, target_os = "macos"))]
    INTRO,
    SPS,
    HVCC,
    MPEG4_VOL,
    MPEG4_RESYNC,
    srt::SRT,
    webvtt::WEBVTT,
    ass::ASS,
    ass_scene::ASS_SCENE,
    tx3g::TX3G,
    pgs::PGS,
    vobsub::VOBSUB,
];

const PROBE: Target = Target { name: "probe", seeds: probe_seeds, check: probe_check, skeleton: false };
const DEMUX_MOV: Target = Target { name: "demux_mov", seeds: demux_mov_seeds, check: demux_mov_check, skeleton: false };
const DEMUX_MKV: Target = Target { name: "demux_mkv", seeds: demux_mkv_seeds, check: demux_mkv_check, skeleton: false };
const DEMUX_AVI: Target = Target { name: "demux_avi", seeds: demux_avi_seeds, check: demux_avi_check, skeleton: false };
const DECODE_MP3: Target =
    Target { name: "decode_mp3", seeds: decode_mp3_seeds, check: decode_mp3_check, skeleton: false };
const DECODE_AC3: Target =
    Target { name: "decode_ac3", seeds: decode_ac3_seeds, check: decode_ac3_check, skeleton: false };
const IPC: Target = Target { name: "ipc", seeds: ipc_seeds, check: ipc_check, skeleton: false };
const IPC_LOUDNESS: Target =
    Target { name: "ipc_loudness", seeds: ipc_loudness_seeds, check: ipc_loudness_check, skeleton: false };
const REPLAYGAIN_TAGS: Target =
    Target { name: "replaygain_tags", seeds: replaygain_tags_seeds, check: replaygain_tags_check, skeleton: false };
const PREFERENCES: Target = Target { name: "preferences", seeds: prefs_seeds, check: prefs_check, skeleton: false };
const RECENT: Target = Target { name: "recent", seeds: recent_seeds, check: recent_check, skeleton: false };
#[cfg(any(windows, target_os = "macos"))]
const INTRO: Target = Target { name: "intro", seeds: intro_seeds, check: intro_check, skeleton: false };
const SPS: Target = Target { name: "sps", seeds: sps_seeds, check: sps_check, skeleton: false };
const HVCC: Target = Target { name: "hvcc", seeds: hvcc_seeds, check: hvcc_check, skeleton: false };
const MPEG4_VOL: Target = Target { name: "mpeg4_vol", seeds: mpeg4_vol_seeds, check: mpeg4_vol_check, skeleton: false };
const MPEG4_RESYNC: Target =
    Target { name: "mpeg4_resync", seeds: mpeg4_resync_seeds, check: mpeg4_resync_check, skeleton: false };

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

// --- VOL MPEG-4 Part 2 (lot F.6b, partagé par utsushi-analyze et utsushi-media) ---------------------

fn mpeg4_vol_seeds() -> Vec<Vec<u8>> {
    vec![
        // VOL valide minimal 512x272 progressif 4:2:0 8 bits sans QPel ni GMC.
        vec![0x00, 0x00, 0x01, 0x20, 0x00, 0xC4, 0x88, 0x80, 0x0F, 0x50, 0x80, 0x44, 0x11, 0x14, 0x63],
        // VOS + VO + UserData + VOL + VOP-I.
        vec![
            0x00, 0x00, 0x01, 0xB0, 0xF5, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0xB2, b'X', b'v', b'i', b'D', 0x00,
            0x00, 0x01, 0x20, 0x00, 0xC4, 0x88, 0x80, 0x0F, 0x50, 0x80, 0x44, 0x11, 0x14, 0x63, 0x00, 0x00, 0x01, 0xB6,
            0x00,
        ],
        // VOP seul (P-frame).
        vec![0x00, 0x00, 0x01, 0xB6, 0x40, 0x01, 0x02],
        // Trame vide et tronquee.
        vec![0x00, 0x00, 0x01, 0x20],
        // Codes de debut qui se chevauchent : VO (00) partage le 00 initial du VOL (20).
        vec![
            0x00, 0x00, 0x01, 0x00, 0x00, 0x01, 0x20, 0x00, 0xC4, 0x88, 0x80, 0x0F, 0x50, 0x80, 0x44, 0x11, 0x14, 0x63,
        ],
        // Suite de codes de debut chevauchants sans panique.
        vec![0x00, 0x00, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x01],
        // B5(verid=2) suivi d'un VOL sans is_object_layer_identifier (reinterpretation verid/QPel).
        vec![
            0x00, 0x00, 0x01, 0xB5, 0x91, 0x13, 0x00, 0x00, 0x01, 0x20, 0x00, 0xC4, 0x88, 0x80, 0x0F, 0x50, 0x80, 0x44,
            0x11, 0x14, 0x63,
        ],
        // VOL(verid=1) suivi d'un B5(verid=2) dans codec_private (refuse des l'ouverture).
        vec![
            0x00, 0x00, 0x01, 0x20, 0x00, 0xC4, 0x88, 0x80, 0x0F, 0x50, 0x80, 0x44, 0x11, 0x14, 0x63, 0x00, 0x00, 0x01,
            0xB5, 0x91, 0x13,
        ],
    ]
}

/// Aucune panique sur VOL ni VOP ; invariants :
/// - un VOL accepte par `validate_supported()` respecte toutes les bornes F.6b (dimensions, 4:2:0, 8 bits, ni QPel ni GMC ni entrelace) ;
/// - un paquet contenant uniquement ce VOL valide ne peut pas echouer a `validate_packet_vols` ;
/// - une image cle (`VopHeader::is_keyframe()`) implique toujours type `I` ET `coded == true`.
pub fn mpeg4_vol_check(bytes: &[u8]) -> Result<(), String> {
    if let Ok(vol) = utsushi_ipc::mpeg4::find_and_parse_vol(bytes) {
        if let Some(vop) = utsushi_ipc::mpeg4::parse_vop_header(&vol, bytes)
            && vop.is_keyframe()
            && !(vop.coding_type == utsushi_ipc::mpeg4::VopType::I && vop.coded)
        {
            return Err("is_keyframe sans type I code".to_owned());
        }
        if vol.validate_supported().is_ok() {
            if vol.shape != 0
                || vol.width == 0
                || vol.height == 0
                || vol.width > utsushi_ipc::limits::MAX_DIMENSION
                || vol.height > utsushi_ipc::limits::MAX_DIMENSION
                || !vol.width.is_multiple_of(2)
                || !vol.height.is_multiple_of(2)
                || vol.chroma_format_idc != 1
                || vol.bits_per_pixel != 8
                || vol.interlaced
                || vol.quarter_sample
                || vol.gmc
                || vol.sprite_enable != 0
            {
                return Err("VOL accepte hors bornes F.6b".to_owned());
            }
            let prefix = &bytes[..bytes.len().min(utsushi_ipc::mpeg4::MAX_VOL_SCAN_BYTES)];
            // `find_and_parse_vol` et `validate_packet_vols` appliquent la meme regle sur tout B5
            // apres le premier VOL (`b5_verid != vol.visual_object_verid`). Le seul cas justifie ou
            // `validate_packet_vols(&vol, prefix)` peut renvoyer `Changed` est la presence de >= 2 B5
            // de `verid` differents AVANT le premier VOL (seul le dernier fixe `visual_object_verid`
            // a l'ouverture ; la revalidation stricte rejette le B5 anterieur). Dans ce cas, la tranche
            // a partir du premier VOL doit tout de meme passer `validate_packet_vols` sans erreur.
            if let Err(e) = utsushi_ipc::mpeg4::validate_packet_vols(&vol, prefix) {
                let first_vol = prefix
                    .windows(4)
                    .position(|w| w[0] == 0 && w[1] == 0 && w[2] == 1 && (0x20..=0x2F).contains(&w[3]));
                let b5_before_vol = first_vol
                    .map(|pos| prefix[..pos].windows(4).filter(|w| *w == [0, 0, 1, 0xB5]).count())
                    .unwrap_or(0);
                let justified = e == utsushi_ipc::mpeg4::VolError::Changed
                    && b5_before_vol >= 2
                    && first_vol
                        .is_some_and(|pos| utsushi_ipc::mpeg4::validate_packet_vols(&vol, &prefix[pos..]).is_ok());
                if !justified {
                    return Err(format!("validate_packet_vols a echoue sur son propre VOL valide : {e:?}"));
                }
            }
            let _ = utsushi_ipc::mpeg4::validate_packet_vols(&vol, bytes);
        }
    }
    Ok(())
}

// --- Adaptation resync_marker B-VOP MPEG-4 Part 2 (mp4sdecd.dll) ------------------------------------

/// VOL valide 320x240 progressif 4:2:0 8 bits, `resync_marker_disable = 0`, `res = 25`.
const MPEG4_RESYNC_FALLBACK_VOL: &[u8] =
    &[0x00, 0x00, 0x01, 0x20, 0x00, 0xC8, 0x88, 0x80, 0x0C, 0xD0, 0xA0, 0x41, 0xE1, 0x41, 0x00];

fn mpeg4_resync_seeds() -> Vec<Vec<u8>> {
    // B-VOP fcode=(1,1) effectivement reecrit (mb=40, q=5, hec=0) pour le VOL 320x240 res=25.
    let bvop_18 = vec![0x00, 0x00, 0x01, 0xB6, 0x90, 0xE0, 0x84, 0xBF, 0x00, 0x00, 0x45, 0x05, 0x5F];
    let mut vol_and_bvop = MPEG4_RESYNC_FALLBACK_VOL.to_vec();
    vol_and_bvop.extend_from_slice(&bvop_18);
    vec![
        vol_and_bvop,
        bvop_18,
        // Faux positif precede de 0xFF.
        vec![0x00, 0x00, 0x01, 0xB6, 0x90, 0xE0, 0x84, 0xFF, 0x00, 0x00, 0x45, 0x05, 0x5F],
        // Paquet tronque en plein marqueur.
        vec![0x00, 0x00, 0x01, 0xB6, 0x90, 0xE0, 0x84, 0xBF, 0x00, 0x00, 0x40],
        // Paquet vide.
        Vec::new(),
    ]
}

/// Aucune panique sur `adapt_bvop_resync_markers` ; invariants :
/// - la sortie ne depasse jamais la taille d'entree (`out.len() <= bytes.len()`) ;
/// - meme nombre exact de codes de debut `00 00 01` avant et apres reecriture ;
/// - si `vol.resync_marker_disable` est vrai, le paquet est toujours renvoye emprunte et inchange ;
/// - la re-application sur la sortie ne panique jamais et respecte les memes invariants.
pub fn mpeg4_resync_check(bytes: &[u8]) -> Result<(), String> {
    let vol = utsushi_ipc::mpeg4::find_and_parse_vol(bytes)
        .or_else(|_| utsushi_ipc::mpeg4::find_and_parse_vol(MPEG4_RESYNC_FALLBACK_VOL))
        .map_err(|e| format!("VOL de secours invalide : {e:?}"))?;

    let start_codes_in = bytes.windows(3).filter(|w| *w == [0x00, 0x00, 0x01]).count();
    let out = utsushi_ipc::mpeg4::adapt_bvop_resync_markers(&vol, bytes);
    if out.len() > bytes.len() {
        return Err(format!("adapt_bvop_resync_markers a grandi le paquet : {} > {}", out.len(), bytes.len()));
    }
    let start_codes_out = out.windows(3).filter(|w| *w == [0x00, 0x00, 0x01]).count();
    if start_codes_out != start_codes_in {
        return Err(format!(
            "nombre de codes de debut 00 00 01 modifie par la reecriture : {start_codes_in} -> {start_codes_out}"
        ));
    }
    if vol.resync_marker_disable && (out.as_ref() != bytes || matches!(out, std::borrow::Cow::Owned(_))) {
        return Err("paquet modifie malgre resync_marker_disable = 1".to_owned());
    }
    let out2 = utsushi_ipc::mpeg4::adapt_bvop_resync_markers(&vol, out.as_ref());
    if out2.len() > out.len() {
        return Err(format!("seconde passe a grandi le paquet : {} > {}", out2.len(), out.len()));
    }
    let start_codes_out2 = out2.windows(3).filter(|w| *w == [0x00, 0x00, 0x01]).count();
    if start_codes_out2 != start_codes_out {
        return Err(format!(
            "nombre de codes de debut 00 00 01 modifie par la seconde passe : {start_codes_out} -> {start_codes_out2}"
        ));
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
    // Un MP4 est lu avec d'autres bornes et accepte plus de listes d'édition.
    mov_check(MovDemuxer::open_mp4(Cursor::new(bytes)))?;
    mov_check(MovDemuxer::open(Cursor::new(bytes)))
}

fn mov_check(opened: Result<MovDemuxer<Cursor<&[u8]>>, utsushi_analyze::DemuxError>) -> Result<(), String> {
    match opened {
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

// --- Démultiplexeur AVI (M.5, processus d'analyse) -------------------------------------------------

fn demux_avi_seeds() -> Vec<Vec<u8>> {
    let mut seeds = vec![reference_avi_file()];
    for index in [AviIndex::FromMovi, AviIndex::FromFile, AviIndex::Wrong, AviIndex::OpenDml, AviIndex::Missing] {
        for (records, segment) in [(false, None), (true, Some(5))] {
            let sound_first = records;
            seeds.push(build_synth_avi(&SynthAviSpec { index, records, sound_first, segment, ..Default::default() }));
        }
    }
    seeds.push(synth_avi_mpeg4_seed(true));
    seeds.push(synth_avi_mpeg4_seed(false));
    seeds.push(synth_avi_mpeg4_opendml_2seg_seed());
    seeds
}

/// Construit une graine AVI OpenDML 2 segments (`RIFF AVI ` + `RIFF AVIX`, `indx` + `ix00`, `dmlh`,
/// MPEG-4 Part 2 Xvid 320x240, donnees fictives `ZZ-TEST-*`).
fn synth_avi_mpeg4_opendml_2seg_seed() -> Vec<u8> {
    let push_chunk = |dst: &mut Vec<u8>, id: &[u8; 4], payload: &[u8]| {
        dst.extend_from_slice(id);
        dst.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        dst.extend_from_slice(payload);
        if payload.len() % 2 == 1 {
            dst.push(0);
        }
    };
    let make_list = |kind: &[u8; 4], body: &[u8]| {
        let mut p = Vec::with_capacity(4 + body.len());
        p.extend_from_slice(kind);
        p.extend_from_slice(body);
        let mut out = Vec::new();
        push_chunk(&mut out, b"LIST", &p);
        out
    };
    let pack_bits = |pairs: &[(u32, u8)]| -> Vec<u8> {
        let mut out = Vec::new();
        let (mut cur, mut bits) = (0u8, 0u8);
        for &(val, count) in pairs {
            for i in (0..count).rev() {
                cur = (cur << 1) | (((val >> i) & 1) as u8);
                bits += 1;
                if bits == 8 {
                    out.push(cur);
                    cur = 0;
                    bits = 0;
                }
            }
        }
        if bits > 0 {
            out.push(cur << (8 - bits));
        }
        out
    };
    let mut vol = vec![0x00, 0x00, 0x01, 0x20];
    vol.extend_from_slice(&pack_bits(&[
        (0, 1),
        (1, 8),
        (1, 1),
        (2, 4),
        (1, 3),
        (1, 4),
        (1, 1),
        (1, 2),
        (0, 1),
        (0, 1),
        (0, 2),
        (1, 1),
        (25, 16),
        (1, 1),
        (0, 1),
        (1, 1),
        (320, 13),
        (1, 1),
        (240, 13),
        (1, 1),
        (0, 1),
        (1, 1),
        (0, 2),
        (0, 1),
        (0, 1),
        (0, 1),
        (1, 1),
        (1, 1),
        (0, 1),
        (0, 1),
        (0, 1),
        (0, 1),
    ]));
    let make_vop = |is_key: bool, tag: &[u8]| {
        let mut v = vec![0x00, 0x00, 0x01, 0xB6];
        v.extend_from_slice(&pack_bits(&[(if is_key { 0 } else { 1 }, 2), (0, 1), (1, 1), (0, 5), (1, 1), (1, 1)]));
        v.extend_from_slice(tag);
        v
    };
    let k0 = make_vop(true, b"ZZ-TEST-odml-s0-k0");
    let k1 = make_vop(true, b"ZZ-TEST-odml-s1-k1");
    let dml_hdr = |longs: u16, idx_type: u8, count: u32, base: u64| {
        let mut h = Vec::with_capacity(24);
        h.extend_from_slice(&longs.to_le_bytes());
        h.extend_from_slice(&[0u8, idx_type]);
        h.extend_from_slice(&count.to_le_bytes());
        h.extend_from_slice(b"00dc");
        h.extend_from_slice(&base.to_le_bytes());
        h.extend_from_slice(&0u32.to_le_bytes());
        h
    };

    let mut avih = [0u8; 56];
    avih[0..4].copy_from_slice(&40_000u32.to_le_bytes());
    avih[16..20].copy_from_slice(&1u32.to_le_bytes());
    avih[24..28].copy_from_slice(&1u32.to_le_bytes());
    avih[32..36].copy_from_slice(&320u32.to_le_bytes());
    avih[36..40].copy_from_slice(&240u32.to_le_bytes());
    let mut strh = [0u8; 56];
    strh[0..4].copy_from_slice(b"vids");
    strh[4..8].copy_from_slice(b"XVID");
    strh[20..24].copy_from_slice(&1u32.to_le_bytes());
    strh[24..28].copy_from_slice(&25u32.to_le_bytes());
    strh[32..36].copy_from_slice(&2u32.to_le_bytes());
    let mut strf = vec![0u8; 40];
    strf[0..4].copy_from_slice(&40u32.to_le_bytes());
    strf[4..8].copy_from_slice(&320i32.to_le_bytes());
    strf[8..12].copy_from_slice(&240i32.to_le_bytes());
    strf[12..14].copy_from_slice(&1u16.to_le_bytes());
    strf[14..16].copy_from_slice(&24u16.to_le_bytes());
    strf[16..20].copy_from_slice(b"XVID");
    strf.extend_from_slice(&vol);
    let mut strl = Vec::new();
    push_chunk(&mut strl, b"strh", &strh);
    push_chunk(&mut strl, b"strf", &strf);
    push_chunk(&mut strl, b"indx", &[0u8; 24 + 32]);
    let mut odml = Vec::new();
    push_chunk(&mut odml, b"dmlh", &2u32.to_le_bytes());
    let mut hdrl = Vec::new();
    push_chunk(&mut hdrl, b"avih", &avih);
    hdrl.extend_from_slice(&make_list(b"strl", &strl));
    hdrl.extend_from_slice(&make_list(b"odml", &odml));
    let hdrl_list = make_list(b"hdrl", &hdrl);

    let mut file = Vec::new();
    let mut super_entries = Vec::new();
    for (seg, frame) in [(&k0, 0usize), (&k1, 1usize)].iter().map(|&(f, i)| (i, f)) {
        let mut body = if seg == 0 { b"AVI ".to_vec() } else { b"AVIX".to_vec() };
        if seg == 0 {
            body.extend_from_slice(&hdrl_list);
        }
        let movi_pos = (file.len() + 8 + body.len()) as u64;
        let mut movi_body = Vec::new();
        push_chunk(&mut movi_body, b"00dc", frame);
        let ix_pos = movi_pos + 12 + movi_body.len() as u64;
        let mut ix_payload = dml_hdr(2, 1, 1, movi_pos + 8);
        ix_payload.extend_from_slice(&12u32.to_le_bytes());
        ix_payload.extend_from_slice(&(frame.len() as u32).to_le_bytes());
        push_chunk(&mut movi_body, b"ix00", &ix_payload);
        super_entries.extend_from_slice(&ix_pos.to_le_bytes());
        super_entries.extend_from_slice(&((ix_payload.len() + 8) as u32).to_le_bytes());
        super_entries.extend_from_slice(&1u32.to_le_bytes());
        body.extend_from_slice(&make_list(b"movi", &movi_body));
        push_chunk(&mut file, b"RIFF", &body);
    }
    let mut super_idx = dml_hdr(4, 0, 2, 0);
    super_idx.extend_from_slice(&super_entries);
    if let Some(at) = file.windows(4).position(|w| w == b"indx") {
        file[at + 8..at + 8 + super_idx.len()].copy_from_slice(&super_idx);
    }
    file
}

/// Construit une graine AVI MPEG-4 Part 2 (Xvid, 320x240, VOL + I-VOP + N-VOP, donnees fictives `ZZ-TEST-*`).
fn synth_avi_mpeg4_seed(with_idx1: bool) -> Vec<u8> {
    let push_chunk = |dst: &mut Vec<u8>, id: &[u8; 4], payload: &[u8]| {
        dst.extend_from_slice(id);
        dst.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        dst.extend_from_slice(payload);
        if payload.len() % 2 == 1 {
            dst.push(0);
        }
    };
    let make_list = |kind: &[u8; 4], body: &[u8]| {
        let mut p = Vec::with_capacity(4 + body.len());
        p.extend_from_slice(kind);
        p.extend_from_slice(body);
        let mut out = Vec::new();
        push_chunk(&mut out, b"LIST", &p);
        out
    };
    let pack_bits = |pairs: &[(u32, u8)]| -> Vec<u8> {
        let mut out = Vec::new();
        let (mut cur, mut bits) = (0u8, 0u8);
        for &(val, count) in pairs {
            for i in (0..count).rev() {
                cur = (cur << 1) | (((val >> i) & 1) as u8);
                bits += 1;
                if bits == 8 {
                    out.push(cur);
                    cur = 0;
                    bits = 0;
                }
            }
        }
        if bits > 0 {
            out.push(cur << (8 - bits));
        }
        out
    };
    // VOL 320x240 4:2:0 8-bit progressif sans QPel ni GMC (vop_time_increment_resolution = 25).
    let mut vol = vec![0x00, 0x00, 0x01, 0x20];
    vol.extend_from_slice(&pack_bits(&[
        (0, 1),
        (1, 8),
        (1, 1),
        (2, 4),
        (1, 3),
        (1, 4),
        (1, 1),
        (1, 2),
        (0, 1),
        (0, 1),
        (0, 2),
        (1, 1),
        (25, 16),
        (1, 1),
        (0, 1),
        (1, 1),
        (320, 13),
        (1, 1),
        (240, 13),
        (1, 1),
        (0, 1),
        (1, 1),
        (0, 2),
        (0, 1),
        (0, 1),
        (0, 1),
        (1, 1),
        (1, 1),
        (0, 1),
        (0, 1),
        (0, 1),
        (0, 1),
    ]));
    // I-VOP + N-VOP fictifs (vop_time_increment sur 5 bits pour res = 25).
    let mut k0 = vol;
    k0.extend_from_slice(&[0x00, 0x00, 0x01, 0xB6]);
    k0.extend_from_slice(&pack_bits(&[(0, 2), (0, 1), (1, 1), (0, 5), (1, 1), (1, 1)]));
    k0.extend_from_slice(b"ZZ-TEST-avi-mpeg4-I");
    let mut nvop = vec![0x00, 0x00, 0x01, 0xB6];
    nvop.extend_from_slice(&pack_bits(&[(1, 2), (0, 1), (1, 1), (0, 5), (1, 1), (0, 1)]));

    let mut avih = [0u8; 56];
    avih[0..4].copy_from_slice(&40_000u32.to_le_bytes());
    avih[16..20].copy_from_slice(&2u32.to_le_bytes());
    avih[24..28].copy_from_slice(&1u32.to_le_bytes());
    avih[32..36].copy_from_slice(&320u32.to_le_bytes());
    avih[36..40].copy_from_slice(&240u32.to_le_bytes());
    let mut strh = [0u8; 56];
    strh[0..4].copy_from_slice(b"vids");
    strh[4..8].copy_from_slice(b"XVID");
    strh[20..24].copy_from_slice(&1u32.to_le_bytes());
    strh[24..28].copy_from_slice(&25u32.to_le_bytes());
    strh[32..36].copy_from_slice(&2u32.to_le_bytes());
    let mut strf = vec![0u8; 40];
    strf[0..4].copy_from_slice(&40u32.to_le_bytes());
    strf[4..8].copy_from_slice(&320i32.to_le_bytes());
    strf[8..12].copy_from_slice(&240i32.to_le_bytes());
    strf[12..14].copy_from_slice(&1u16.to_le_bytes());
    strf[14..16].copy_from_slice(&24u16.to_le_bytes());
    strf[16..20].copy_from_slice(b"XVID");
    let mut strl = Vec::new();
    push_chunk(&mut strl, b"strh", &strh);
    push_chunk(&mut strl, b"strf", &strf);
    let mut hdrl = Vec::new();
    push_chunk(&mut hdrl, b"avih", &avih);
    hdrl.extend_from_slice(&make_list(b"strl", &strl));

    let mut movi = Vec::new();
    let mut idx1 = Vec::new();
    for (data, key) in [(&k0, true), (&nvop, false)] {
        let off = 4u32 + movi.len() as u32;
        push_chunk(&mut movi, b"00dc", data);
        idx1.extend_from_slice(b"00dc");
        idx1.extend_from_slice(&(if key { 0x10u32 } else { 0u32 }).to_le_bytes());
        idx1.extend_from_slice(&off.to_le_bytes());
        idx1.extend_from_slice(&(data.len() as u32).to_le_bytes());
    }
    let mut riff = b"AVI ".to_vec();
    riff.extend_from_slice(&make_list(b"hdrl", &hdrl));
    riff.extend_from_slice(&make_list(b"movi", &movi));
    if with_idx1 {
        push_chunk(&mut riff, b"idx1", &idx1);
    }
    let mut out = b"RIFF".to_vec();
    out.extend_from_slice(&(riff.len() as u32).to_le_bytes());
    out.extend_from_slice(&riff);
    out
}

pub fn demux_avi_check(bytes: &[u8]) -> Result<(), String> {
    let mut demux = match AviDemuxer::open(Cursor::new(bytes)) {
        Ok(demux) => demux,
        Err(error) => {
            let _ = (error.code(), error.to_string());
            return Ok(());
        }
    };
    let config = demux.video_config();
    if !matches!(config.codec, Codec::H264 | Codec::Mpeg4Part2) || config.width == 0 || config.height == 0 {
        return Err("piste AVI acceptée avec métadonnées invalides".to_owned());
    }
    if config.codec_private.is_empty() || config.codec_private.len() > MAX_CODEC_PRIVATE_BYTES {
        return Err("paramètres AVI hors bornes".to_owned());
    }
    for target_us in [None, Some(5_000_000), Some(0)] {
        if let Some(target_us) = target_us {
            let _ = demux.seek(target_us);
        }
        for _ in 0..8 {
            match demux.next_packet() {
                Ok(Some(packet)) if packet.data.is_empty() || packet.data.len() > MAX_VIDEO_PACKET_BYTES => {
                    return Err(format!("paquet AVI de {} octets", packet.data.len()));
                }
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => break,
            }
        }
    }
    Ok(())
}

// --- Démultiplexeur MKV (F.2c, processus d'analyse) ------------------------------------------------

fn demux_mkv_seeds() -> Vec<Vec<u8>> {
    const MAX_SEED_LEN: usize = 64 * 1024;
    let mut seeds =
        vec![reference_mkv_h264(), reference_mkv_hevc(), reference_mkv_header_strip(), reference_mkv_with_chapters()];
    seeds.push(utsushi_analyze::corpus_subtitles::reference_mkv_all_subtitles());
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
    // Lecture des sous-titres en un passage (v10) : la piste choisie puis les autres, sous les plafonds d'ensemble.
    let numbers: Vec<u64> = demux.subtitle_tracks().iter().map(|track| track.track_number).take(4).collect();
    for number in numbers {
        let Ok(tracks) = demux.read_subtitle_blocks_with_others(number) else { continue };
        let blocks = tracks.iter().flat_map(|(_, scan)| &scan.blocks);
        let (count, size) = blocks.fold((0usize, 0usize), |(count, size), block| (count + 1, size + block.data.len()));
        if tracks.first().is_none_or(|(first, _)| *first != number)
            || tracks.len() > 1 + utsushi_ipc::limits::MAX_SUBTITLE_EXTRA_TRACKS
            || (tracks.len() > 1
                && (count > utsushi_ipc::limits::MAX_SUBTITLE_SET_CUES
                    || size > utsushi_ipc::limits::MAX_SUBTITLE_SET_BYTES))
        {
            return Err("lecture des pistes de sous-titres hors bornes".to_owned());
        }
        // Le chemin du fils sur le même fichier.
        let Ok(track_id) = u32::try_from(number) else { continue };
        let Ok(set) = utsushi_analyze::read_container_subtitle_tracks(Cursor::new(bytes), track_id) else {
            return Err("piste lue directement mais refusée par le chemin du fils".to_owned());
        };
        let direct = tracks.iter().map(|(_, scan)| scan.blocks.len()).sum::<usize>();
        let served = set.primary.blocks.len() + set.others.iter().map(|(_, data)| data.blocks.len()).sum::<usize>();
        // Un horodatage négatif est écarté à la conversion : jamais plus de blocs qu'en lecture directe.
        if set.others.len() + 1 != tracks.len() || served > direct {
            return Err("le chemin du fils diffère de la lecture directe".to_owned());
        }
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

fn minimal_avi_mp3_seed() -> Vec<u8> {
    let push_chunk = |dst: &mut Vec<u8>, id: &[u8; 4], payload: &[u8]| {
        dst.extend_from_slice(id);
        dst.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        dst.extend_from_slice(payload);
        if payload.len() % 2 == 1 {
            dst.push(0);
        }
    };
    let make_list = |list_type: &[u8; 4], body: &[u8]| -> Vec<u8> {
        let mut p = Vec::with_capacity(4 + body.len());
        p.extend_from_slice(list_type);
        p.extend_from_slice(body);
        let mut out = Vec::new();
        push_chunk(&mut out, b"LIST", &p);
        out
    };

    let frame = minimal_mp3_frame();
    let mut avih = [0u8; 56];
    avih[0..4].copy_from_slice(&33_333u32.to_le_bytes());
    avih[16..20].copy_from_slice(&1u32.to_le_bytes());
    avih[24..28].copy_from_slice(&2u32.to_le_bytes());
    avih[32..36].copy_from_slice(&320u32.to_le_bytes());
    avih[36..40].copy_from_slice(&240u32.to_le_bytes());

    let mut vid_strh = [0u8; 56];
    vid_strh[0..4].copy_from_slice(b"vids");
    vid_strh[4..8].copy_from_slice(b"XVID");
    vid_strh[20..24].copy_from_slice(&1u32.to_le_bytes());
    vid_strh[24..28].copy_from_slice(&30u32.to_le_bytes());
    let mut vid_strf = [0u8; 40];
    vid_strf[0..4].copy_from_slice(&40u32.to_le_bytes());
    vid_strf[4..8].copy_from_slice(&320i32.to_le_bytes());
    vid_strf[8..12].copy_from_slice(&240i32.to_le_bytes());
    vid_strf[16..20].copy_from_slice(b"XVID");
    let mut vid_strl = Vec::new();
    push_chunk(&mut vid_strl, b"strh", &vid_strh);
    push_chunk(&mut vid_strl, b"strf", &vid_strf);

    let mut aud_strh = [0u8; 56];
    aud_strh[0..4].copy_from_slice(b"auds");
    aud_strh[20..24].copy_from_slice(&1152u32.to_le_bytes());
    aud_strh[24..28].copy_from_slice(&44_100u32.to_le_bytes());
    aud_strh[32..36].copy_from_slice(&3u32.to_le_bytes());
    let mut aud_strf = [0u8; 30];
    aud_strf[0..2].copy_from_slice(&0x0055u16.to_le_bytes());
    aud_strf[2..4].copy_from_slice(&2u16.to_le_bytes());
    aud_strf[4..8].copy_from_slice(&44_100u32.to_le_bytes());
    aud_strf[8..12].copy_from_slice(&16_000u32.to_le_bytes());
    aud_strf[12..14].copy_from_slice(&1152u16.to_le_bytes());
    aud_strf[16..18].copy_from_slice(&12u16.to_le_bytes());
    aud_strf[18..20].copy_from_slice(&1u16.to_le_bytes());
    let mut aud_strl = Vec::new();
    push_chunk(&mut aud_strl, b"strh", &aud_strh);
    push_chunk(&mut aud_strl, b"strf", &aud_strf);

    let mut hdrl_body = Vec::new();
    push_chunk(&mut hdrl_body, b"avih", &avih);
    hdrl_body.extend_from_slice(&make_list(b"strl", &vid_strl));
    hdrl_body.extend_from_slice(&make_list(b"strl", &aud_strl));

    let mut movi_body = Vec::new();
    let mut idx1_body = Vec::new();
    let dummy_vid = b"ZZ-TEST-avi-mp3";
    let vid_off = 4u32 + movi_body.len() as u32;
    push_chunk(&mut movi_body, b"00dc", dummy_vid);
    idx1_body.extend_from_slice(b"00dc");
    idx1_body.extend_from_slice(&0x10u32.to_le_bytes());
    idx1_body.extend_from_slice(&vid_off.to_le_bytes());
    idx1_body.extend_from_slice(&(dummy_vid.len() as u32).to_le_bytes());
    for _ in 0..3 {
        let off = 4u32 + movi_body.len() as u32;
        push_chunk(&mut movi_body, b"01wb", &frame);
        idx1_body.extend_from_slice(b"01wb");
        idx1_body.extend_from_slice(&0x10u32.to_le_bytes());
        idx1_body.extend_from_slice(&off.to_le_bytes());
        idx1_body.extend_from_slice(&(frame.len() as u32).to_le_bytes());
    }

    let mut riff_payload = b"AVI ".to_vec();
    riff_payload.extend_from_slice(&make_list(b"hdrl", &hdrl_body));
    riff_payload.extend_from_slice(&make_list(b"movi", &movi_body));
    push_chunk(&mut riff_payload, b"idx1", &idx1_body);

    let mut avi = b"RIFF".to_vec();
    avi.extend_from_slice(&(riff_payload.len() as u32).to_le_bytes());
    avi.extend_from_slice(&riff_payload);
    avi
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

    // 6. Conteneur AVI fictif (ZZ-TEST-avi-mp3) avec piste audio MP3 0x0055 et idx1 (F.6b.1).
    let avi_mp3 = minimal_avi_mp3_seed();

    // 7 et 8. AVI à une piste AAC, brut puis ADTS.
    let avi_aac_raw = minimal_avi_aac_seed(false);
    let avi_aac_adts = minimal_avi_aac_seed(true);

    // 9. MP3 avec ReplayGain en TXXX ID3v2.3 (exerce le lecteur ID3v2 de la sonde de mesure).
    let mut id3v2_txxx_rg =
        build_id3v23_txxx_seed(&[("REPLAYGAIN_TRACK_GAIN", "-6.00 dB"), ("REPLAYGAIN_TRACK_PEAK", "0.80")]);
    id3v2_txxx_rg.extend_from_slice(&frame);
    id3v2_txxx_rg.extend_from_slice(&frame);

    // 10. MP3 avec ReplayGain en APEv2 (exerce le lecteur APEv2 de la sonde de mesure).
    let mut apev2_rg = Vec::with_capacity(frame.len() * 2 + 128);
    apev2_rg.extend_from_slice(&frame);
    apev2_rg.extend_from_slice(&frame);
    apev2_rg.extend_from_slice(&build_apev2_seed(&[
        ("REPLAYGAIN_TRACK_GAIN", "-4.00 dB"),
        ("REPLAYGAIN_TRACK_PEAK", "0.50"),
    ]));

    // 11. MP3 avec trailer ID3v1 (exerce le lecteur ID3v1 de la sonde de mesure).
    let mut id3v1 = Vec::with_capacity(frame.len() * 2 + 128);
    id3v1.extend_from_slice(&frame);
    id3v1.extend_from_slice(&frame);
    let mut tag = [0u8; 128];
    tag[0..3].copy_from_slice(b"TAG");
    tag[3..16].copy_from_slice(b"ZZ-TEST-id3v1");
    tag[127] = 255;
    id3v1.extend_from_slice(&tag);

    // 12. MP3 precede de deux balises ID3v2 consecutives dont une v2.4 avec footer (exerce le saut ID3v2).
    let mut id3v2_footer_multi = Vec::new();
    let cover_body = [0xFF, 0xFB, 0x90, 0x00, 0x00, 0x00, 0x00, 0x00];
    id3v2_footer_multi.extend_from_slice(b"ID3\x03\x00\x00");
    id3v2_footer_multi.extend_from_slice(&encode_synchsafe(cover_body.len()));
    id3v2_footer_multi.extend_from_slice(&cover_body);
    let second_body = b"ZZ-TEST-footer";
    id3v2_footer_multi.extend_from_slice(b"ID3\x04\x00\x10");
    id3v2_footer_multi.extend_from_slice(&encode_synchsafe(second_body.len()));
    id3v2_footer_multi.extend_from_slice(second_body);
    id3v2_footer_multi.extend_from_slice(b"3DI\x04\x00\x10");
    id3v2_footer_multi.extend_from_slice(&encode_synchsafe(second_body.len()));
    id3v2_footer_multi.extend_from_slice(&frame);
    id3v2_footer_multi.extend_from_slice(&frame);

    vec![
        valid,
        nested_id3,
        complex_id3,
        fake_headers,
        giant_id3,
        avi_mp3,
        avi_aac_raw,
        avi_aac_adts,
        id3v2_txxx_rg,
        apev2_rg,
        id3v1,
        id3v2_footer_multi,
    ]
}

fn build_id3v23_txxx_seed(txxx: &[(&str, &str)]) -> Vec<u8> {
    let mut frames = Vec::new();
    for (desc, val) in txxx {
        let mut payload = Vec::new();
        payload.push(0x00);
        payload.extend_from_slice(desc.as_bytes());
        payload.push(0x00);
        payload.extend_from_slice(val.as_bytes());
        frames.extend_from_slice(b"TXXX");
        frames.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        frames.extend_from_slice(&[0x00, 0x00]);
        frames.extend_from_slice(&payload);
    }
    let mut out = Vec::with_capacity(10 + frames.len());
    out.extend_from_slice(b"ID3\x03\x00\x00");
    out.extend_from_slice(&encode_synchsafe(frames.len()));
    out.extend_from_slice(&frames);
    out
}

fn build_apev2_seed(items: &[(&str, &str)]) -> Vec<u8> {
    let mut body = Vec::new();
    for (k, v) in items {
        body.extend_from_slice(&(v.len() as u32).to_le_bytes());
        body.extend_from_slice(&0u32.to_le_bytes());
        body.extend_from_slice(k.as_bytes());
        body.push(0x00);
        body.extend_from_slice(v.as_bytes());
    }
    let tag_size = (body.len() + 32) as u32;
    let item_count = items.len() as u32;
    let mut out = Vec::with_capacity(64 + body.len());
    out.extend_from_slice(b"APETAGEX");
    out.extend_from_slice(&2000u32.to_le_bytes());
    out.extend_from_slice(&tag_size.to_le_bytes());
    out.extend_from_slice(&item_count.to_le_bytes());
    out.extend_from_slice(&0xA000_0000u32.to_le_bytes());
    out.extend_from_slice(&[0u8; 8]);
    out.extend_from_slice(&body);
    out.extend_from_slice(b"APETAGEX");
    out.extend_from_slice(&2000u32.to_le_bytes());
    out.extend_from_slice(&tag_size.to_le_bytes());
    out.extend_from_slice(&item_count.to_le_bytes());
    out.extend_from_slice(&0x8000_0000u32.to_le_bytes());
    out.extend_from_slice(&[0u8; 8]);
    out
}

/// AVI à une piste AAC-LC 48 kHz stéréo de trois chunks fictifs (`ZZ-TEST`), sans index.
fn minimal_avi_aac_seed(adts: bool) -> Vec<u8> {
    let chunk = |dst: &mut Vec<u8>, id: &[u8; 4], payload: &[u8]| {
        dst.extend_from_slice(id);
        dst.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        dst.extend_from_slice(payload);
        if payload.len() % 2 == 1 {
            dst.push(0);
        }
    };
    let list = |kind: &[u8; 4], body: &[u8]| {
        let mut out = Vec::new();
        chunk(&mut out, b"LIST", &[kind.as_slice(), body].concat());
        out
    };

    let mut strh = [0u8; 56];
    strh[0..4].copy_from_slice(b"auds");
    strh[20..24].copy_from_slice(&1024u32.to_le_bytes());
    strh[24..28].copy_from_slice(&48_000u32.to_le_bytes());
    // `WAVEFORMATEX` : étiquette 0x1600 (ADTS) ou 0x00FF avec `AudioSpecificConfig`.
    let mut strf = vec![0u8; 18];
    strf[0..2].copy_from_slice(&(if adts { 0x1600u16 } else { 0x00FF }).to_le_bytes());
    strf[2..4].copy_from_slice(&2u16.to_le_bytes());
    strf[4..8].copy_from_slice(&48_000u32.to_le_bytes());
    if !adts {
        strf[16..18].copy_from_slice(&2u16.to_le_bytes());
        strf.extend_from_slice(&[0x11, 0x90]);
    }
    let mut strl = Vec::new();
    chunk(&mut strl, b"strh", &strh);
    chunk(&mut strl, b"strf", &strf);
    let mut hdrl = Vec::new();
    chunk(&mut hdrl, b"avih", &[0u8; 56]);
    hdrl.extend(list(b"strl", &strl));

    let body = b"ZZ-TEST-aac";
    let mut frame = Vec::new();
    if adts {
        let len = body.len() + 7;
        frame.extend_from_slice(&[0xFF, 0xF1, 0x4C, 0x80, (len >> 3) as u8, ((len & 7) << 5) as u8 | 0x1F, 0xFC]);
    }
    frame.extend_from_slice(body);
    let mut movi = Vec::new();
    for _ in 0..3 {
        chunk(&mut movi, b"00wb", &frame);
    }

    let mut payload = b"AVI ".to_vec();
    payload.extend(list(b"hdrl", &hdrl));
    payload.extend(list(b"movi", &movi));
    let mut out = Vec::new();
    chunk(&mut out, b"RIFF", &payload);
    out
}

pub fn decode_mp3_check(bytes: &[u8]) -> Result<(), String> {
    // Le démultiplexeur AVI est parcouru sans décodeur : sous Linux, la session refuse l'AAC avant tout paquet.
    if utsushi_audio::avi::is_avi_header(bytes) {
        utsushi_audio::avi::walk_for_fuzz(bytes.to_vec(), 64)?;
    }
    // Chemin de la sonde de mesure : exerce les vrais lecteurs ID3v2, APEv2 et ID3v1 de Symphonia.
    if let Ok(mut measure_session) = AudioDecoderSession::open_bytes_for_measure(bytes.to_vec(), Some("mp3"))
        && let Some(m) = measure_session.read_loudness_tags()
        && utsushi_audio::revalidate_measure(m.integrated_lufs, m.true_peak_dbtp).is_none()
    {
        return Err(format!("mesure balise MP3 hors bornes dans decode_mp3 : {m:?}"));
    }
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
    for target_us in [26_000i64, 0] {
        if session.seek(target_us).is_ok() {
            for _ in 0..4 {
                match session.next_block(&mut block) {
                    Ok(Some((_frames, _pts_us))) => {
                        ValidatedPcmBlock::validate(format, &block)
                            .map_err(|e| format!("bloc PCM invalide après seek dans decode_mp3 : {e}"))?;
                    }
                    Ok(None) | Err(_) => break,
                }
            }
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
        Message::OpenSubtitles {
            epoch: 1,
            file_handle: 0x1C8,
            aux_handle: 0x1D0,
            track_id: 3,
            format_hint: Codec::VobSub,
        },
        Message::SubtitleWindow { epoch: 1, from_ms: 0, to_ms: 30_000 },
        Message::SubtitleImage(SubtitleImageHeader {
            epoch: 1,
            start_ms: 1_000,
            end_ms: 3_000,
            x: 100,
            y: 900,
            width: 8,
            height: 4,
            canvas_width: 1920,
            canvas_height: 1080,
            palette_len: 2,
            data_len: 40,
        }),
        Message::SubtitleImageData { epoch: 1, index: 0, bytes: vec![0xAB; 40] },
        Message::SubtitleWindowDone { epoch: 1, from_ms: 0 },
        Message::SubtitleNextTrack { track_id: 4 },
        Message::SubtitleTracksDone,
    ];
    if let Ok(info) = utsushi_analyze::probe(Cursor::new(reference_file())) {
        messages.push(Message::Probe(info));
    }
    // Cues de sous-titres (protocole v7, lot T.2a) : un lot courant et un lot final vide.
    let cue = |start_ms: i64, end_ms: i64, texte: &str| SubtitleCue {
        start_ms,
        end_ms,
        alignment: 0,
        truncated: false,
        lines: vec![SubtitleLine { spans: vec![SubtitleSpan::plain(texte)] }],
    };
    messages.push(Message::SubtitleCues {
        last: false,
        cues: vec![cue(0, 2_000, "Bonjour"), cue(2_000, 4_000, "Au revoir")],
    });
    messages.push(Message::SubtitleCues { last: true, cues: vec![] });
    // Sonde avec drapeaux forced/SDH (protocole v7) : une piste de sous-titres forcés et une piste audio SDH.
    let piste = |kind: TrackKind, track_id: u32, forced: bool, hearing_impaired: bool| TrackInfo {
        kind,
        language: Some(*b"fre"),
        title: Title::sanitized("Piste"),
        codec: Codec::Unknown,
        channels: 0,
        sample_rate: 0,
        default: false,
        track_id,
        forced,
        hearing_impaired,
    };
    messages.push(Message::Probe(ProbeInfo {
        container: Container::Mkv,
        duration_ms: 120_000,
        video: None,
        tracks: vec![piste(TrackKind::Subtitle, 3, true, true), piste(TrackKind::Audio, 2, false, true)],
        chapters: vec![],
    }));
    // Sonde AVI MPEG-4 Part 2 (protocole v9, lot F.6b).
    messages.push(Message::Probe(ProbeInfo {
        container: Container::Avi,
        duration_ms: 3_000,
        video: Some(utsushi_ipc::VideoInfo {
            width: 512,
            height: 272,
            codec: Codec::Mpeg4Part2,
            pixel_format: PixelFormat::Unknown,
            sar: None,
            rotation: Rotation::Deg0,
        }),
        tracks: vec![TrackInfo {
            kind: TrackKind::Video,
            language: None,
            title: Title::sanitized("ZZ-TEST"),
            codec: Codec::Mpeg4Part2,
            channels: 0,
            sample_rate: 0,
            default: true,
            track_id: 1,
            forced: false,
            hearing_impaired: false,
        }],
        chapters: vec![],
    }));
    // Mesure de volume EBU R128 (protocole v12, #7).
    messages.push(Message::MeasureAudio { epoch: 1, file_handle: 12, track_id: 0 });
    messages.push(Message::MeasureAudio { epoch: 2, file_handle: 34, track_id: 3 });
    messages.push(Message::AudioLoudness { epoch: 1, integrated_lufs: -18.0, true_peak_dbtp: -1.2 });
    messages.push(Message::AudioLoudness { epoch: 2, integrated_lufs: -70.0, true_peak_dbtp: 20.0 });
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

// --- IPC mesure de volume EBU R128 (v12, #7) -------------------------------------------------------

fn ipc_loudness_seeds() -> Vec<Vec<u8>> {
    let valid = [
        Message::MeasureAudio { epoch: 1, file_handle: 10, track_id: 0 },
        Message::MeasureAudio { epoch: 4, file_handle: 99, track_id: 2 },
        Message::AudioLoudness { epoch: 1, integrated_lufs: -18.0, true_peak_dbtp: -1.5 },
        Message::AudioLoudness { epoch: 2, integrated_lufs: -70.0, true_peak_dbtp: -90.0 },
        Message::AudioLoudness { epoch: 3, integrated_lufs: 0.0, true_peak_dbtp: 20.0 },
    ];
    let mut seeds: Vec<Vec<u8>> = valid
        .iter()
        .filter_map(|msg| {
            let mut frame = Vec::new();
            encode_frame(msg, &mut frame).ok()?;
            Some(frame[4..].to_vec())
        })
        .collect();
    // Graines hostiles (NaN, +/-Inf, hors bornes) pour guider les mutations sur les flottants IEEE 754.
    let tag = utsushi_ipc::Kind::AudioLoudness as u8;
    for (lufs, peak) in [
        (f32::NAN, -1.0f32),
        (f32::INFINITY, -1.0),
        (f32::NEG_INFINITY, -1.0),
        (-18.0, f32::NAN),
        (-70.1, -1.0),
        (0.1, -1.0),
        (-18.0, -90.1),
        (-18.0, 20.1),
    ] {
        let mut raw = Vec::with_capacity(13);
        raw.push(tag);
        raw.extend_from_slice(&1u32.to_le_bytes());
        raw.extend_from_slice(&lufs.to_le_bytes());
        raw.extend_from_slice(&peak.to_le_bytes());
        seeds.push(raw);
    }
    seeds
}

pub fn ipc_loudness_check(bytes: &[u8]) -> Result<(), String> {
    ipc_check(bytes)?;

    // Préfixe forcé sur `AudioLoudness` et `MeasureAudio` afin que toute entrée brute exerce les champs flottants et bornes.
    let check_tagged = |tag: utsushi_ipc::Kind| -> Result<(), String> {
        let mut buf = Vec::with_capacity(1 + bytes.len().min(64));
        buf.push(tag as u8);
        buf.extend_from_slice(&bytes[..bytes.len().min(64)]);
        let Ok(msg) = decode_frame(&buf) else { return Ok(()) };
        msg.validate().map_err(|e| format!("trame {tag:?} acceptée mais hors contrat : {e}"))?;
        if let Message::AudioLoudness { epoch, integrated_lufs, true_peak_dbtp } = msg {
            if !integrated_lufs.is_finite() || !(-70.0..=0.0).contains(&integrated_lufs) {
                return Err(format!("sonie acceptée hors bornes : {integrated_lufs}"));
            }
            if !true_peak_dbtp.is_finite() || !(-90.0..=20.0).contains(&true_peak_dbtp) {
                return Err(format!("crête acceptée hors bornes : {true_peak_dbtp}"));
            }
            let revalidated = utsushi_audio::revalidate_measure(integrated_lufs, true_peak_dbtp)
                .ok_or_else(|| "revalidate_measure a refusé un AudioLoudness valide".to_owned())?;
            let gain = utsushi_audio::normalization_gain_db(revalidated, utsushi_audio::DEFAULT_TARGET_LUFS);
            if !gain.is_finite() || !(-15.0..=12.0).contains(&gain) {
                return Err(format!("gain hors bornes : {gain}"));
            }
            let mut session = utsushi_ipc::Session::new(utsushi_ipc::Peer::AudioMeasure);
            session.send(&Message::Hello { role: Role::Main }).map_err(|e| format!("hello main : {e}"))?;
            session.receive(&Message::Hello { role: Role::Audio }).map_err(|e| format!("hello audio : {e}"))?;
            session
                .send(&Message::MeasureAudio { epoch, file_handle: 1, track_id: 0 })
                .map_err(|e| format!("measure send : {e}"))?;
            session.receive(&msg).map_err(|e| format!("measure receive : {e}"))?;
            if session.state() != utsushi_ipc::State::Done {
                return Err("la session AudioMeasure n'est pas Done après AudioLoudness".to_owned());
            }
            if session.receive(&msg).is_ok() {
                return Err("doublon AudioLoudness accepté".to_owned());
            }
        }
        let mut again = Vec::new();
        encode_frame(&msg, &mut again).map_err(|e| format!("réencodage {tag:?} impossible : {e}"))?;
        match decode_frame(&again[4..]) {
            Ok(back) if back == msg => Ok(()),
            _ => Err(format!("aller-retour {tag:?} non identique")),
        }
    };

    check_tagged(utsushi_ipc::Kind::AudioLoudness)?;
    check_tagged(utsushi_ipc::Kind::MeasureAudio)?;
    Ok(())
}

// --- Balises ReplayGain / R128 (#7, PR 4) -----------------------------------------------------------

fn replaygain_tags_seeds() -> Vec<Vec<u8>> {
    vec![
        b"0\tREPLAYGAIN_TRACK_GAIN=-6.50 dB\n0\tREPLAYGAIN_TRACK_PEAK=0.891251\n".to_vec(),
        b"0\tR128_TRACK_GAIN=-2560\n".to_vec(),
        b"0\tR128_TRACK_GAIN=+1280\n".to_vec(),
        b"0\tREPLAYGAIN_TRACK_GAIN=-4.0 dB\n0\tREPLAYGAIN_REFERENCE_LOUDNESS=89.0 dB\n0\tREPLAYGAIN_TRACK_PEAK=0.5\n"
            .to_vec(),
        b"1\tREPLAYGAIN_GAIN=-5.0 dB\n1\tREPLAYGAIN_PEAK=0.75\n".to_vec(),
        b"0\tTRACK@REPLAYGAIN_GAIN=-3.2 dB\n0\tTRACK@REPLAYGAIN_PEAK=0.9\n".to_vec(),
        b"0\tALBUM@REPLAYGAIN_GAIN=-6.0 dB\n0\tREPLAYGAIN_TRACK_GAIN=NaN\n".to_vec(),
        b"0\tREPLAYGAIN_TRACK_GAIN=-6.0 dB\n0\tREPLAYGAIN_TRACK_GAIN=-6.2 dB\n0\tREPLAYGAIN_TRACK_PEAK=0.8\n".to_vec(),
    ]
}

/// L'analyseur pur de balises ReplayGain / R128 ne panique jamais et respecte strictement les bornes.
pub fn replaygain_tags_check(bytes: &[u8]) -> Result<(), String> {
    let text = String::from_utf8_lossy(bytes);
    let mut entries = Vec::new();
    for line in text.lines().take(64) {
        let (per_track, rest) = match line.split_once('\t') {
            Some((flag, r)) => (flag == "1", r),
            None => (false, line),
        };
        if let Some((key, val)) = rest.split_once('=') {
            entries.push((key, val, per_track));
        }
    }
    if let Some(m) = utsushi_audio::replaygain::parse_loudness_from_raw_entries(entries) {
        if !m.integrated_lufs.is_finite() || !(-70.0..=0.0).contains(&m.integrated_lufs) {
            return Err(format!("sonie balise hors bornes : {}", m.integrated_lufs));
        }
        if !m.true_peak_dbtp.is_finite() || !(-90.0..=20.0).contains(&m.true_peak_dbtp) {
            return Err(format!("crete balise hors bornes : {}", m.true_peak_dbtp));
        }
        if utsushi_audio::revalidate_measure(m.integrated_lufs, m.true_peak_dbtp).is_none() {
            return Err(format!("mesure balise refusee par revalidate_measure : {m:?}"));
        }
        let gain = utsushi_audio::normalization_gain_db(m, utsushi_audio::DEFAULT_TARGET_LUFS);
        if !gain.is_finite() || !(-15.0..=12.0).contains(&gain) {
            return Err(format!("gain issu de balise hors bornes : {gain}"));
        }
    }
    Ok(())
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
    // Style des sous-titres et langue préférée (v3, ST.12) : tous les champs réglés.
    let styled = Preferences {
        subtitle: prefs::SubtitleStyle {
            size: 75,
            color: prefs::SubtitleTextColor::Yellow,
            fill: prefs::SubtitleFill::Opaque,
            back: prefs::SubtitleBackColor::Navy,
            position: prefs::SubtitlePosition::Top,
            margin: 12,
            respect_file_style: true,
        },
        subtitle_language: Some(prefs::SubtitleLanguage::JAPANESE),
        remember_subtitles: true,
        subtitle_choice: Some(prefs::SubtitleChoice { kind: prefs::SubtitleKind::Sdh, shown: true }),
        ..Preferences::default()
    };
    let mut seeds: Vec<Vec<u8>> =
        [Preferences::default(), custom, styled].iter().map(|p| prefs::render(p).into_bytes()).collect();
    // Fichiers v2 et hostiles : migration, valeurs hors bornes, couleur invalide, langue mal formée ou démesurée.
    seeds.push(
        b"version = 2
theme = \"light\"
volume = 40
"
        .to_vec(),
    );
    seeds.push(
        b"version = 3
subtitle_size = 9999
subtitle_color = #GGGGGG
subtitle_margin = -3
"
        .to_vec(),
    );
    seeds.push(
        b"version = 3
subtitle_language = \"FR\"
subtitle_position = \"middle\"
subtitle_respect_file_style = 7
"
        .to_vec(),
    );
    let mut long_language = b"version = 3
subtitle_language = \""
        .to_vec();
    long_language.extend(std::iter::repeat_n(b'a', 4_000));
    long_language.extend_from_slice(
        b"\"
",
    );
    seeds.push(long_language);
    // Sous-titres retenus (v4) : langue à normaliser, case et choix mal formés.
    seeds.push(
        b"version = 4
subtitle_language = \"fre\"
subtitle_remember = 3
subtitle_kind = \"tout\"
subtitle_shown = false
"
        .to_vec(),
    );
    seeds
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

// --- Débuts par dossier ----------------------------------------------------------------------------

#[cfg(any(windows, target_os = "macos"))]
fn intro_seeds() -> Vec<Vec<u8>> {
    let id = "ab".repeat(32);
    let filled = format!("utsushi-intro 1\n{id} 42 1800000000\n");
    vec![filled.into_bytes(), IntroCache::default().render().into_bytes()]
}

#[cfg(any(windows, target_os = "macos"))]
pub fn intro_check(bytes: &[u8]) -> Result<(), String> {
    let Ok(parsed) = IntroCache::parse(bytes) else { return Ok(()) };
    match IntroCache::parse(parsed.render().as_bytes()) {
        Ok(back) if back == parsed => Ok(()),
        _ => Err("des débuts acceptés ne se relisent pas à l'identique".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_graine_avi_mpeg4_valide_when_ouverte_then_demux_produit_codec_mpeg4_part2() {
        for with_idx1 in [true, false] {
            let seed = synth_avi_mpeg4_seed(with_idx1);
            let mut demux = AviDemuxer::open(Cursor::new(seed)).expect("graine AVI MPEG-4 valide");
            assert_eq!(demux.video_config().codec, Codec::Mpeg4Part2);
            let mut count = 0usize;
            while let Some(pkt) = demux.next_packet().expect("paquet valide") {
                assert!(!pkt.data.is_empty());
                count += 1;
            }
            assert_eq!(count, 2, "I-VOP + N-VOP attendus (with_idx1={with_idx1})");
        }
    }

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
            assert_eq!(demux_avi_check(input), Ok(()));
            assert_eq!(decode_mp3_check(input), Ok(()));
            assert_eq!(decode_ac3_check(input), Ok(()));
            assert_eq!(ipc_check(input), Ok(()));
            assert_eq!(prefs_check(input), Ok(()));
            assert_eq!(recent_check(input), Ok(()));
            #[cfg(any(windows, target_os = "macos"))]
            assert_eq!(intro_check(input), Ok(()));
            assert_eq!(hvcc_check(input), Ok(()));
            assert_eq!(srt_check(input), Ok(()));
            assert_eq!(webvtt_check(input), Ok(()));
            assert_eq!(ass_check(input), Ok(()));
            assert_eq!(ass_scene_check(input), Ok(()));
            assert_eq!(tx3g_check(input), Ok(()));
            assert_eq!(pgs_check(input), Ok(()));
            assert_eq!(vobsub_check(input), Ok(()));
        }
    }

    #[test]
    fn given_cibles_sous_titres_decoupees_when_listees_then_les_six_formats_sont_decouverts() {
        let names: Vec<&str> = ALL.iter().map(|t| t.name).collect();
        for expected in ["srt", "webvtt", "ass", "tx3g", "pgs", "vobsub"] {
            assert!(names.contains(&expected), "cible sous-titre manquante : {expected}");
        }
        for active in ["srt", "webvtt", "pgs", "vobsub"] {
            let target = ALL.iter().find(|t| t.name == active).expect("cible active presente");
            assert!(!target.skeleton, "{active} ne doit pas etre marquee squelette");
            let seeds = (target.seeds)();
            assert!(seeds.len() >= 6, "{active} doit exposer au moins 6 graines");
            for (idx, seed) in seeds.iter().enumerate() {
                assert!(!seed.is_empty(), "{active} : graine #{idx} vide");
                assert_eq!((target.check)(seed), Ok(()), "{active} : graine #{idx} en echec");
            }
        }
        let ass = ALL.iter().find(|t| t.name == "ass").expect("cible ass presente");
        assert!(!ass.skeleton);
        let ass_seeds = (ass.seeds)();
        assert_eq!(ass_seeds.len(), 3);
        for seed in &ass_seeds {
            assert!(!seed.is_empty());
            assert_eq!((ass.check)(seed), Ok(()));
        }
        let tx3g = ALL.iter().find(|t| t.name == "tx3g").expect("cible tx3g presente");
        assert!(!tx3g.skeleton);
        let tx3g_seeds = (tx3g.seeds)();
        assert!(tx3g_seeds.len() >= 6, "tx3g doit avoir au moins 6 graines");
        assert!(tx3g_seeds.iter().all(|seed| !seed.is_empty()), "tx3g ne doit pas avoir de graine vide");
        for seed in &tx3g_seeds {
            assert_eq!((tx3g.check)(seed), Ok(()), "graine tx3g rejetee");
        }
        let ass_scene = ALL.iter().find(|t| t.name == "ass_scene").expect("cible ass_scene presente");
        assert!(!ass_scene.skeleton);
        let ass_scene_seeds = (ass_scene.seeds)();
        assert_eq!(ass_scene_seeds.len(), 3);
        for seed in &ass_scene_seeds {
            assert!(!seed.is_empty());
            assert_eq!((ass_scene.check)(seed), Ok(()));
        }
        assert!(ALL.iter().all(|t| !t.skeleton), "plus aucune cible squelette ne doit subsister");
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
    fn given_graines_avi_aac_when_parcourues_then_trois_paquets_avant_et_apres_saut() {
        let seeds = decode_mp3_seeds();
        for seed in &seeds[6..8] {
            // Trois paquets, puis trois de nouveau après le saut (pré-roll depuis le début).
            assert_eq!(utsushi_audio::avi::walk_for_fuzz(seed.clone(), 64), Ok(6));
        }
        assert_eq!(utsushi_audio::avi::walk_for_fuzz(seeds[6].clone(), 1), Ok(2), "plafond d'itérations");
    }

    #[test]
    fn given_graines_mp3_balises_when_sonde_mesure_then_lecteurs_id3_et_ape_atteints() {
        let seeds = decode_mp3_seeds();
        let mut s_id3v2 = AudioDecoderSession::open_bytes_for_measure(seeds[8].clone(), Some("mp3"))
            .expect("graine ID3v2 TXXX ReplayGain");
        assert!(s_id3v2.read_loudness_tags().is_some(), "ID3v2 TXXX doit produire une mesure");

        let mut s_apev2 = AudioDecoderSession::open_bytes_for_measure(seeds[9].clone(), Some("mp3"))
            .expect("graine APEv2 ReplayGain");
        assert!(s_apev2.read_loudness_tags().is_some(), "APEv2 doit produire une mesure");

        let mut s_id3v1 =
            AudioDecoderSession::open_bytes_for_measure(seeds[10].clone(), Some("mp3")).expect("graine ID3v1");
        assert!(s_id3v1.read_loudness_tags().is_none(), "ID3v1 sans ReplayGain ne doit pas inventer de mesure");
    }

    #[test]
    fn given_graines_mp3_when_comparees_au_corpus_libfuzzer_then_identiques_octet_a_octet() {
        let seeds = decode_mp3_seeds();
        let names = [
            "01-valid.bin",
            "02-nested-id3.bin",
            "03-complex-id3.bin",
            "04-fake-headers.bin",
            "05-giant-id3.bin",
            "06-avi-mp3.bin",
            "07-avi-aac-brut.bin",
            "08-avi-aac-adts.bin",
            "09-id3v2-txxx-rg.bin",
            "10-apev2-rg.bin",
            "11-id3v1.bin",
            "12-id3v2-footer-multi.bin",
        ];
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
    fn given_graines_replaygain_tags_when_comparees_au_corpus_libfuzzer_then_identiques_octet_a_octet() {
        let seeds = replaygain_tags_seeds();
        let names = [
            "01-rg-track.bin",
            "02-r128-neg.bin",
            "03-r128-pos.bin",
            "04-rg-ref-spl.bin",
            "05-per-track-rg.bin",
            "06-mkv-track-rg.bin",
            "07-album-and-nan.bin",
            "08-conflict.bin",
        ];
        assert_eq!(seeds.len(), names.len(), "nombre de graines replaygain_tags different des fichiers attendus");
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fuzz/seeds/replaygain_tags");
        for (name, expected) in names.iter().zip(seeds.iter()) {
            let path = dir.join(name);
            let actual = std::fs::read(&path)
                .unwrap_or_else(|e| panic!("graine libFuzzer manquante ({}) : {e}", path.display()));
            assert_eq!(&actual, expected, "graine libFuzzer desynchronisee : {name}");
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

    #[test]
    fn given_graine_avi_opendml_2_segments_when_verifiee_then_probe_et_demux_passent() {
        let seed = synth_avi_mpeg4_opendml_2seg_seed();
        assert_eq!(probe_check(&seed), Ok(()));
        assert_eq!(demux_avi_check(&seed), Ok(()));
    }

    #[test]
    fn given_graines_mpeg4_resync_when_adaptees_then_au_moins_une_est_effectivement_reecrite() {
        let fallback_vol =
            utsushi_ipc::mpeg4::find_and_parse_vol(MPEG4_RESYNC_FALLBACK_VOL).expect("VOL de secours valide");
        let rewritten = mpeg4_resync_seeds().iter().any(|seed| {
            let vol = utsushi_ipc::mpeg4::find_and_parse_vol(seed).unwrap_or_else(|_| fallback_vol.clone());
            let out = utsushi_ipc::mpeg4::adapt_bvop_resync_markers(&vol, seed);
            matches!(out, std::borrow::Cow::Owned(_)) && out.as_ref() != seed.as_slice()
        });
        assert!(rewritten, "au moins une graine mpeg4_resync doit declencher une reecriture effective");
    }
}
