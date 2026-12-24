//! Lot S-a : un MKV hostile (pistes énormes, tailles déclarées fausses) reste borné en mémoire et en temps quand le
//! fils lit toutes les pistes texte d'un coup. Pic du tas mesuré par un allocateur compteur ; données fictives.

use std::alloc::{GlobalAlloc, Layout, System};
use std::io::Cursor;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

use utsushi_analyze::corpus_mkv::{
    ebml_elem, ebml_elem_declared_size, ebml_header, ebml_uint, make_block_payload, make_info,
};
use utsushi_analyze::corpus_subtitles::{MkvSubtitleBlock, MkvSubtitleTrack, build_mkv_subtitles};
use utsushi_analyze::{read_container_subtitle_tracks, serve_subtitles_tracks};
use utsushi_ipc::{Codec, ErrorCode, Message, Role, encode_frame, read_message};

struct PeakAlloc;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY : délègue intégralement à `System` en tenant le compte des octets vivants.
unsafe impl GlobalAlloc for PeakAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let live = LIVE.fetch_add(layout.size(), Relaxed) + layout.size();
        PEAK.fetch_max(live, Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Relaxed);
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static GLOBAL: PeakAlloc = PeakAlloc;

/// Échéance du balayage dans le lecteur.
const DEADLINE: Duration = Duration::from_secs(10);

/// Piste SRT d'environ `mib` Mio, en blocs de 60 Kio.
fn big_track(num: u64, mib: usize) -> MkvSubtitleTrack {
    let mut track = MkvSubtitleTrack::srt(num, "fre", "ZZ-TEST");
    let data = "ZZ-TEST ".repeat(60 * 128).into_bytes();
    track.blocks = (0..mib * 1024 / 60)
        .map(|i| MkvSubtitleBlock { timestamp_ms: (i % 30_000) as i16, duration_ms: Some(1_000), data: data.clone() })
        .collect();
    track
}

/// MKV d'une piste SRT dont le segment, le cluster et le dernier bloc annoncent des tailles que le fichier n'a pas.
fn lying_sizes(declared: u64) -> Vec<u8> {
    let mut entry = ebml_uint(0xD7, 2);
    entry.extend_from_slice(&ebml_uint(0x83, 17));
    entry.extend_from_slice(&ebml_elem(0x86, b"S_TEXT/UTF8"));
    let mut cluster = ebml_uint(0xE7, 0);
    cluster.extend_from_slice(&ebml_elem(0xA3, &make_block_payload(2, 0, 0x80, b"ZZ-TEST-valide")));
    let lie = make_block_payload(2, 100, 0x80, b"ZZ-TEST-faux");
    cluster.extend_from_slice(&ebml_elem_declared_size(0xA3, declared, &lie));
    let mut segment = make_info(1_000_000, 1_000.0);
    segment.extend_from_slice(&ebml_elem(0x1654_AE6B, &ebml_elem(0xAE, &entry)));
    segment.extend_from_slice(&ebml_elem_declared_size(0x1F43_B675, declared, &cluster));
    let mut file = ebml_header("matroska");
    file.extend_from_slice(&ebml_elem_declared_size(0x1853_8067, declared, &segment));
    file
}

/// Sert la piste 2 de `file` comme le fils ; rend le dernier message, le pic du tas en Mio (fichier et sortie non
/// compris) et la durée.
fn serve(name: &str, file: &[u8]) -> (Message, f64, Duration) {
    let open = Message::OpenSubtitles { epoch: 1, file_handle: 7, aux_handle: 0, track_id: 2, format_hint: Codec::Srt };
    let mut input = Vec::new();
    encode_frame(&Message::Hello { role: Role::Main }, &mut input).unwrap();
    encode_frame(&open, &mut input).unwrap();
    let mut output = Vec::with_capacity(64 * 1024 * 1024);
    let before = LIVE.load(Relaxed);
    PEAK.store(before, Relaxed);
    let started = Instant::now();
    serve_subtitles_tracks(
        &mut input.as_slice(),
        &mut output,
        |_| Ok(Cursor::new(file)),
        read_container_subtitle_tracks,
    )
    .expect("session servie");
    let elapsed = started.elapsed();
    let peak = (PEAK.load(Relaxed) - before) as f64 / 1_048_576.0;
    let mut reader = output.as_slice();
    let mut last = None;
    while let Some(message) = read_message(&mut reader).expect("sortie lisible") {
        last = Some(message);
    }
    println!("{name} : fichier {} octets, pic {peak:.1} Mio, {} ms", file.len(), elapsed.as_millis());
    (last.expect("une réponse"), peak, elapsed)
}

/// Un seul test dans ce fichier : le compteur est celui du processus.
#[test]
fn given_a_hostile_mkv_when_all_text_tracks_are_read_then_memory_and_time_stay_bounded() {
    let done = Message::SubtitleTracksDone;
    let corrupt = Message::Error { code: ErrorCode::CorruptMedia };
    let too_large = Message::Error { code: ErrorCode::SubtitleTooLarge };
    let many: Vec<_> = (2..10).map(|number| big_track(number, 7)).collect();
    let cases = [
        ("huit pistes de 7 Mio", build_mkv_subtitles(&many), done.clone(), 64.0),
        ("piste choisie de 64 Mio", build_mkv_subtitles(&[big_track(2, 64)]), too_large, 32.0),
        ("autre piste de 64 Mio", build_mkv_subtitles(&[big_track(2, 1), big_track(3, 64)]), done, 32.0),
        ("tailles annoncées de 1 Tio", lying_sizes(1 << 40), corrupt, 2.0),
    ];
    for (name, file, expected, max_mib) in cases {
        let (last, peak, elapsed) = serve(name, &file);
        assert_eq!(last, expected, "{name}");
        assert!(peak < max_mib, "{name} : {peak:.1} Mio");
        assert!(elapsed < DEADLINE, "{name} : {elapsed:?}");
    }
}
