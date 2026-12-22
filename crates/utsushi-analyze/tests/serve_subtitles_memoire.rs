//! Lot S-a : un fichier hostile refusé pour ses plafonds ne doit pas d'abord être recopié. Pic du tas mesuré par un
//! allocateur compteur ; données fictives.

use std::alloc::{GlobalAlloc, Layout, System};
use std::fmt::Write as _;
use std::io::Cursor;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use utsushi_analyze::serve_subtitles;
use utsushi_analyze::subtitles::dispatch::{SubtitleFormat, parse_text};
use utsushi_ipc::{ErrorCode, Message, Role, encode_frame, read_message};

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

/// 50 000 répliques de 10 lignes courtes : 500 000 fragments, au-delà du plafond de 200 000.
fn hostile_srt() -> Vec<u8> {
    let mut srt = String::new();
    for number in 1..=50_000 {
        let _ = write!(srt, "{number}\n00:00:01,000 --> 00:00:02,000\n{}\n", "a\n".repeat(10));
    }
    srt.into_bytes()
}

/// Pic du tas pendant `work`, en Mio.
fn peak_mib(work: impl FnOnce()) -> f64 {
    let before = LIVE.load(Relaxed);
    PEAK.store(before, Relaxed);
    work();
    (PEAK.load(Relaxed) - before) as f64 / 1_048_576.0
}

/// Un seul test dans ce fichier : le compteur est celui du processus.
#[test]
fn given_a_hostile_srt_over_the_wire_caps_when_served_then_it_is_refused_without_being_copied() {
    let file = hostile_srt();
    let mut input = Vec::new();
    encode_frame(&Message::Hello { role: Role::Main }, &mut input).unwrap();
    encode_frame(&Message::Open { epoch: 1, file_handle: 7, start_us: 0 }, &mut input).unwrap();
    let mut output = Vec::new();
    let parsing = peak_mib(|| {
        parse_text(SubtitleFormat::Srt, &file).expect("analysé");
    });
    let serving = peak_mib(|| {
        serve_subtitles(&mut input.as_slice(), &mut output, |_| Ok(Cursor::new(file.as_slice())))
            .expect("session servie");
    });
    println!("fichier {} octets : analyse seule {parsing:.1} Mio, service {serving:.1} Mio", file.len());
    let mut replies = output.as_slice();
    read_message(&mut replies).unwrap();
    assert_eq!(read_message(&mut replies).unwrap(), Some(Message::Error { code: ErrorCode::LimitExceeded }));
    // Le service ajoute à l'analyse la lecture du fichier (2,7 Mio), pas une copie des répliques (des dizaines de Mio).
    assert!(serving < parsing + 8.0, "{serving:.1} Mio contre {parsing:.1} : les répliques sont recopiées");
}
