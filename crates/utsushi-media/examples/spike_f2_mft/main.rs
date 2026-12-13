//! Prototype isole du micro-spike F.2 :
//! Demultiplexage Rust (MKV / MOV) -> conversion Annex B -> MFT Media Foundation D3D11 (sans retour CPU, D2).
//! Headless (aucune fenetre). Usage :
//!   cargo run --package utsushi-media --example spike_f2_mft -- <fichier.mkv|fichier.mov> [...]

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod annexb;
mod ebml;
mod isobmff;
mod mft;

use std::fs::File;
use std::io::{BufReader, Cursor};
use std::path::Path;
use std::time::Instant;

use utsushi_media::Runtime;
use utsushi_media::gpu::Gpu;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory4};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};

use crate::annexb::packet_to_annexb;
use crate::ebml::{DemuxPacket, MkvDemuxer, VideoTrackInfo, validate_ebml_depth_and_sizes};
use crate::isobmff::MovDemuxer;
use crate::mft::MftDecoder;

enum ContainerDemuxer<R> {
    Mkv(MkvDemuxer<R>),
    Mov(MovDemuxer<R>),
}

impl<R: std::io::Read + std::io::Seek> ContainerDemuxer<R> {
    fn open(path: &Path, reader: R) -> Result<Self, String> {
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        match ext.as_str() {
            "mkv" => Ok(Self::Mkv(MkvDemuxer::open(reader)?)),
            "mov" | "mp4" => Ok(Self::Mov(MovDemuxer::open(reader)?)),
            other => Err(format!("extension non geree par le spike: {other}")),
        }
    }

    fn kind_name(&self) -> &'static str {
        match self {
            Self::Mkv(_) => "MKV",
            Self::Mov(_) => "MOV",
        }
    }

    fn track(&self) -> &VideoTrackInfo {
        match self {
            Self::Mkv(d) => &d.track,
            Self::Mov(d) => &d.track,
        }
    }

    fn next_packet(&mut self) -> Result<Option<DemuxPacket>, String> {
        match self {
            Self::Mkv(d) => d.next_packet(),
            Self::Mov(d) => d.next_packet(),
        }
    }

    fn seek(&mut self, target_us: i64) -> Result<(), String> {
        match self {
            Self::Mkv(d) => d.seek(target_us),
            Self::Mov(d) => d.seek(target_us),
        }
    }

    fn index_summary(&self) -> String {
        match self {
            Self::Mkv(d) => format!("cues={}, attachments_sautes={}", d.cue_count(), d.skipped_attachments),
            Self::Mov(d) => format!("samples={}", d.sample_count()),
        }
    }
}

fn default_adapter_luid() -> Result<(u64, String), String> {
    // SAFETY : enumeration DXGI locale en lecture seule.
    #[allow(unsafe_code)]
    unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory1().map_err(|e| format!("CreateDXGIFactory1: {e}"))?;
        let adapter: IDXGIAdapter1 = factory.EnumAdapters1(0).map_err(|e| format!("EnumAdapters1: {e}"))?;
        let desc = adapter.GetDesc1().map_err(|e| format!("GetDesc1: {e}"))?;
        let luid = (u64::from(desc.AdapterLuid.HighPart as u32) << 32) | u64::from(desc.AdapterLuid.LowPart);
        let nul = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
        let name = String::from_utf16_lossy(desc.Description.get(..nul).unwrap_or(&[]));
        Ok((luid, name))
    }
}

fn process_stats() -> (u32, usize) {
    // SAFETY : lecture des compteurs du processus courant.
    #[allow(unsafe_code)]
    unsafe {
        let proc = GetCurrentProcess();
        let mut handles = 0u32;
        let _ = GetProcessHandleCount(proc, &mut handles);
        let mut mem = PROCESS_MEMORY_COUNTERS::default();
        let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        let _ = GetProcessMemoryInfo(proc, &mut mem, size);
        (handles, mem.WorkingSetSize)
    }
}

fn run_file(gpu: &Gpu, path: &Path) -> Result<(), String> {
    let (h_before, mem_before) = process_stats();
    let t0 = Instant::now();

    let file = File::open(path).map_err(|e| format!("ouverture fichier: {e}"))?;
    let mut demux = ContainerDemuxer::open(path, BufReader::new(file))?;
    let t_open = t0.elapsed();

    let track = demux.track().clone();
    let mut dec = MftDecoder::open(gpu, track.config.codec, track.width, track.height)?;
    let t_mft = t0.elapsed();

    let mut pkt_count = 0usize;
    let mut frames_decoded = 0usize;
    let mut first_frame_ms: Option<f64> = None;
    let mut first_pts_us: Option<i64> = None;
    let mut last_pts_us: Option<i64> = None;
    let mut non_monotonic = 0usize;
    let mut sent_first = false;

    while let Some(pkt) = demux.next_packet()? {
        pkt_count += 1;
        let prepend = !sent_first || pkt.keyframe;
        sent_first = true;
        let annexb = packet_to_annexb(&track.config, &pkt.data, prepend)?;
        let out = dec.push_packet(gpu, &annexb, pkt.pts_us)?;
        for f in out {
            if first_frame_ms.is_none() {
                first_frame_ms = Some(t0.elapsed().as_secs_f64() * 1000.0);
                first_pts_us = Some(f.pts_us);
            }
            if let Some(prev) = last_pts_us
                && f.pts_us < prev
            {
                non_monotonic += 1;
            }
            last_pts_us = Some(f.pts_us);
            frames_decoded += 1;
        }
    }

    let drained = dec.drain(gpu)?;
    for f in drained {
        if let Some(prev) = last_pts_us
            && f.pts_us < prev
        {
            non_monotonic += 1;
        }
        last_pts_us = Some(f.pts_us);
        frames_decoded += 1;
    }
    let t_decode_total = t0.elapsed();

    // Test de seek simple a 5 s (5_000_000 us) avec flush MFT.
    let seek_target_us = 5_000_000i64;
    let t_seek0 = Instant::now();
    demux.seek(seek_target_us)?;
    dec.flush()?;

    let mut seek_first_pts_us: Option<i64> = None;
    let mut seek_target_hit_pts_us: Option<i64> = None;
    let mut seek_pkts = 0usize;
    let mut need_params = true;

    while let Some(pkt) = demux.next_packet()? {
        seek_pkts += 1;
        let annexb = packet_to_annexb(&track.config, &pkt.data, need_params || pkt.keyframe)?;
        need_params = false;
        let out = dec.push_packet(gpu, &annexb, pkt.pts_us)?;
        for f in out {
            if seek_first_pts_us.is_none() {
                seek_first_pts_us = Some(f.pts_us);
            }
            if f.pts_us >= seek_target_us && seek_target_hit_pts_us.is_none() {
                seek_target_hit_pts_us = Some(f.pts_us);
            }
        }
        if seek_target_hit_pts_us.is_some() {
            break;
        }
    }
    if seek_target_hit_pts_us.is_none() {
        for f in dec.drain(gpu)? {
            if f.pts_us >= seek_target_us && seek_target_hit_pts_us.is_none() {
                seek_target_hit_pts_us = Some(f.pts_us);
            }
        }
    }
    let t_seek = t_seek0.elapsed();

    // Test de 10 seeks repetes pour detecter une fuite de poignees ou de memoire.
    let (h_before_10, mem_before_10) = process_stats();
    for _ in 0..10 {
        demux.seek(seek_target_us)?;
        dec.flush()?;
        let mut p = true;
        for _ in 0..5 {
            if let Some(pkt) = demux.next_packet()? {
                let annexb = packet_to_annexb(&track.config, &pkt.data, p || pkt.keyframe)?;
                p = false;
                let _ = dec.push_packet(gpu, &annexb, pkt.pts_us)?;
            }
        }
    }
    let (h_after_10, mem_after_10) = process_stats();
    let mft_name = dec.friendly_name.clone();
    let mft_d3d11 = dec.d3d11_aware;
    drop(dec);
    let (h_after, mem_after) = process_stats();

    let fps =
        if t_decode_total.as_secs_f64() > 0.0 { frames_decoded as f64 / t_decode_total.as_secs_f64() } else { 0.0 };

    println!(
        "=== {} {:?} {}x{} ({}) ===",
        demux.kind_name(),
        track.config.codec,
        track.width,
        track.height,
        demux.index_summary()
    );
    println!("  MFT: {} (D3D11_AWARE={})", mft_name, mft_d3d11);
    println!(
        "  Ouverture demux: {:.2} ms | Init MFT: {:.2} ms | 1re image GPU: {:.2} ms",
        t_open.as_secs_f64() * 1000.0,
        (t_mft - t_open).as_secs_f64() * 1000.0,
        first_frame_ms.unwrap_or(-1.0)
    );
    println!(
        "  Paquets: {} | Images GPU NV12: {} | Debit: {:.1} fps | Temps total: {:.2} ms",
        pkt_count,
        frames_decoded,
        fps,
        t_decode_total.as_secs_f64() * 1000.0
    );
    println!("  PTS: debut={:?} us, fin={:?} us, inversions={}", first_pts_us, last_pts_us, non_monotonic);
    println!(
        "  Seek 5s: latence={:.2} ms (pkts={}), 1re image post-flush={:?} us, cible atteinte={:?} us",
        t_seek.as_secs_f64() * 1000.0,
        seek_pkts,
        seek_first_pts_us,
        seek_target_hit_pts_us
    );
    println!(
        "  Ressources: poignees avant={}, apres 10 seeks={} (delta {:+}), apres drop={} | RAM delta 10 seeks={:+} Kio, delta total={:+} Kio",
        h_before,
        h_after_10,
        h_after_10 as i64 - h_before_10 as i64,
        h_after,
        (mem_after_10 as i64 - mem_before_10 as i64) / 1024,
        (mem_after as i64 - mem_before as i64) / 1024
    );

    Ok(())
}

fn run_security_checks() -> Result<(), String> {
    println!("=== Tests de bornes securite (entrees hostiles synthetiques) ===");

    // 1. Profondeur EBML > 32 (35 clusters exactement imbriques dans un tampon valide)
    let mut deep_ebml = Vec::new();
    let depth = 35usize;
    for i in 0..depth {
        deep_ebml.extend_from_slice(&[0x1F, 0x43, 0xB6, 0x75]); // ID_CLUSTER (4 octets)
        let inner = (depth - 1 - i) * 6;
        // Taille VINT sur 2 octets (0x4000 | inner) pour eviter tout depassement sur 1 octet.
        let vint = 0x4000u16 | (inner as u16);
        deep_ebml.extend_from_slice(&vint.to_be_bytes());
    }
    let len = deep_ebml.len() as u64;
    let mut cur = Cursor::new(deep_ebml.as_slice());
    let res = validate_ebml_depth_and_sizes(&mut cur, len, 0);
    if res.is_ok() {
        return Err("profondeur EBML > 32 aurait du etre rejetee".into());
    }
    println!("  [OK] Profondeur EBML 35 rejetee: {}", res.err().unwrap_or_default());

    // 2. Element EBML annoncant 10 Gio dans un tampon de 16 octets
    let huge_ebml: [u8; 16] = [
        0x1A, 0x45, 0xDF, 0xA3, // EBML
        0x01, 0x00, 0x00, 0x02, 0x80, 0x00, 0x00, 0x00, // taille ~10 Gio
        0x00, 0x00, 0x00, 0x00,
    ];
    let res2 = MkvDemuxer::open(Cursor::new(&huge_ebml[..]));
    if res2.is_ok() {
        return Err("element EBML 10 Gio aurait du etre rejete".into());
    }
    println!("  [OK] Element EBML 10 Gio rejete: {}", res2.err().unwrap_or_default());

    // 3. Boite MOV moov annoncant > 16 Mio
    let mut huge_moov = Vec::new();
    huge_moov.extend_from_slice(&16u32.to_be_bytes());
    huge_moov.extend_from_slice(b"ftyp");
    huge_moov.extend_from_slice(b"qt  \0\0\0\0");
    huge_moov.extend_from_slice(&(20u32 * 1024 * 1024).to_be_bytes());
    huge_moov.extend_from_slice(b"moov");
    let res3 = MovDemuxer::open(Cursor::new(huge_moov.as_slice()));
    if res3.is_ok() {
        return Err("moov > 16 Mio aurait du etre rejete".into());
    }
    println!("  [OK] MOV moov > 16 Mio rejete: {}", res3.err().unwrap_or_default());

    Ok(())
}

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    run_security_checks()?;

    if args.is_empty() {
        println!("Aucun fichier passe en argument (tests de bornes uniquement executes).");
        return Ok(());
    }

    let _rt = Runtime::start().map_err(|e| format!("Runtime::start: {e:?}"))?;
    let (luid, gpu_name) = default_adapter_luid()?;
    println!("GPU: {} (LUID={:016x})", gpu_name, luid);
    let gpu = Gpu::new(luid).map_err(|e| format!("Gpu::new: {e:?}"))?;

    for arg in &args {
        run_file(&gpu, Path::new(arg))?;
    }
    Ok(())
}
