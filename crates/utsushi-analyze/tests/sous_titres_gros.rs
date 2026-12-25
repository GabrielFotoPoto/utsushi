//! Gros MKV et pistes ASS chargées : appels système du balayage et plafonds d'une piste intégrée (`ZZ-TEST`).

use std::cell::Cell;
use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::rc::Rc;

use utsushi_analyze::corpus_subtitles::{MkvSubtitleBlock, MkvSubtitleTrack, build_mkv_subtitles};
use utsushi_analyze::read_container_subtitle_tracks;
use utsushi_analyze::subtitles::dispatch::{TrackBlock, TrackCues, TrackData, track_cues};
use utsushi_ipc::limits::{MAX_ASS_TRACK_TAGS, MAX_SUBTITLE_CUES};
use utsushi_ipc::{Codec, ErrorCode};

struct Counting {
    inner: Cursor<Vec<u8>>,
    calls: Rc<Cell<u64>>,
}

impl Read for Counting {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.calls.set(self.calls.get() + 1);
        self.inner.read(buf)
    }
}

impl Seek for Counting {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.calls.set(self.calls.get() + 1);
        self.inner.seek(pos)
    }
}

// GIVEN un MKV de nombreux blocs WHEN une piste est lue THEN au plus trois appels système par bloc.
#[test]
fn given_many_blocks_when_the_track_is_read_then_at_most_three_system_calls_per_block() {
    const BLOCKS: u64 = 2_000;
    let mut srt = MkvSubtitleTrack::srt(2, "fra", "ZZ-TEST");
    srt.blocks = (0..BLOCKS)
        .map(|n| MkvSubtitleBlock { timestamp_ms: n as i16, duration_ms: None, data: b"ZZ-TEST".to_vec() })
        .collect();
    let calls = Rc::new(Cell::new(0));
    let reader = Counting { inner: Cursor::new(build_mkv_subtitles(&[srt])), calls: Rc::clone(&calls) };
    let set = read_container_subtitle_tracks(reader, 2).expect("piste lue");
    assert_eq!(set.primary.blocks.len(), BLOCKS as usize);
    assert!(calls.get() <= 3 * BLOCKS + 200, "{} appels pour {BLOCKS} blocs", calls.get());
}

fn ass(events: usize, text: &str) -> TrackData {
    let header = b"[Script Info]\n\n[V4+ Styles]\nFormat: Name, Italic\nStyle: Default,0\n".to_vec();
    let data = format!("0,0,Default,,0,0,0,,{text}").into_bytes();
    let blocks =
        (0..events as u64).map(|n| TrackBlock { start_ms: n * 20, duration_ms: 500, data: data.clone() }).collect();
    TrackData { codec: Codec::Ass, codec_private: header, blocks }
}

fn shown(track: &TrackData) -> Result<usize, ErrorCode> {
    track_cues(track).map(|cues| match cues {
        TrackCues::Text(cues) => cues.len(),
        TrackCues::Images(_) => 0,
    })
}

// Panneaux animés image par image : plus de 20 000 événements.
#[test]
fn given_an_embedded_ass_track_with_thirty_thousand_events_when_read_then_it_is_shown() {
    assert_eq!(shown(&ass(30_000, r"{\pos(1,2)}ZZ-TEST")), Ok(30_000));
}

// Effets : plus de 100 000 barres obliques inverses cumulées.
#[test]
fn given_an_embedded_ass_track_with_many_effects_when_read_then_it_is_shown() {
    let text = r"{\an7\pos(1,2)\fs40\bord2\shad0\frz12\blur0.6\fscx90\fscy110\fax0.1\be1\fsp1}ZZ-TEST\Nsuite";
    assert_eq!(shown(&ass(15_000, text)), Ok(15_000));
}

// GIVEN une vraie limite dépassée WHEN la piste est lue THEN le code nomme le plafond.
#[test]
fn given_a_track_beyond_the_new_caps_when_read_then_the_code_names_the_cap() {
    assert_eq!(shown(&ass(MAX_SUBTITLE_CUES + 1, "ZZ-TEST")), Err(ErrorCode::SubtitleEventLimit));
    let per_event = 101;
    let text = format!("{{{}}}ZZ-TEST", "\\b1".repeat(per_event));
    assert_eq!(shown(&ass(MAX_ASS_TRACK_TAGS / per_event + 1, &text)), Err(ErrorCode::SubtitleTagLimit));
}

// Le balayage du MKV s'arrête au même plafond et le nomme aussi.
#[test]
fn given_an_mkv_ass_track_with_too_many_events_when_scanned_then_the_event_cap_is_named() {
    let mut track = MkvSubtitleTrack::ass(2, "fra", "ZZ-TEST");
    track.blocks = (0..=MAX_SUBTITLE_CUES)
        .map(|_| MkvSubtitleBlock { timestamp_ms: 0, duration_ms: Some(10), data: b"0,0,Default,,0,0,0,,x".to_vec() })
        .collect();
    let file = Cursor::new(build_mkv_subtitles(&[track]));
    assert_eq!(read_container_subtitle_tracks(file, 2).map(|_| ()), Err(ErrorCode::SubtitleEventLimit));
}
