//! Tests TDD (rouge puis vert) pour les performances d'ouverture et de balayage sous-titres d'un MKV long.

use std::cell::Cell;
use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::rc::Rc;

use utsushi_analyze::corpus_subtitles::{MkvSubtitleTrack, build_mkv_subtitles};
use utsushi_analyze::demux::mkv::MkvDemuxer;

#[derive(Default, Clone, Copy)]
struct IoStats {
    reads: u64,
    seeks: u64,
}

struct CountingCursor {
    inner: Cursor<Vec<u8>>,
    stats: Rc<Cell<IoStats>>,
}

impl CountingCursor {
    fn new(bytes: Vec<u8>, stats: Rc<Cell<IoStats>>) -> Self {
        Self { inner: Cursor::new(bytes), stats }
    }
}

impl Read for CountingCursor {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        let mut s = self.stats.get();
        s.reads += 1;
        self.stats.set(s);
        Ok(n)
    }
}

impl Seek for CountingCursor {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let p = self.inner.seek(pos)?;
        let mut s = self.stats.get();
        s.seeks += 1;
        self.stats.set(s);
        Ok(p)
    }
}

fn ebml_vint_size(len: u64) -> Vec<u8> {
    if len < (1u64 << 7) - 1 {
        vec![0x80 | len as u8]
    } else if len < (1u64 << 14) - 1 {
        (0x4000u16 | len as u16).to_be_bytes().to_vec()
    } else if len < (1u64 << 21) - 1 {
        (0x20_0000u32 | len as u32).to_be_bytes()[1..].to_vec()
    } else if len < (1u64 << 28) - 1 {
        (0x1000_0000u32 | len as u32).to_be_bytes().to_vec()
    } else {
        (0x0100_0000_0000_0000u64 | len).to_be_bytes().to_vec()
    }
}

fn element(id: &[u8], body: &[u8]) -> Vec<u8> {
    let mut out = id.to_vec();
    out.extend_from_slice(&ebml_vint_size(body.len() as u64));
    out.extend_from_slice(body);
    out
}

fn simple_block(track: u8, rel_ms: i16, payload: &[u8]) -> Vec<u8> {
    let mut body = vec![0x80 | track];
    body.extend_from_slice(&rel_ms.to_be_bytes());
    body.push(0x80);
    body.extend_from_slice(payload);
    element(&[0xA3], &body)
}

fn build_zz_test_mkv(clusters: u32, blocks_per_cluster: u16) -> Vec<u8> {
    let mut out = build_mkv_subtitles(&[MkvSubtitleTrack::srt(2, "fra", "ZZ-TEST")]);
    let at = out.windows(4).position(|w| w == [0x18, 0x53, 0x80, 0x67]).expect("Segment") + 4;
    let width = out[at].leading_zeros() as usize + 1;
    out.splice(at..at + width, [0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);

    let mut video = vec![0u8; 256];
    video[..4].copy_from_slice(&(256u32 - 4).to_be_bytes());
    video[4] = 0x65;

    for c in 0..clusters {
        let mut body = element(&[0xE7], &(10_000 + c * 1000).to_be_bytes());
        for b in 0..blocks_per_cluster {
            body.extend(simple_block(1, (b as i16) * 20, &video));
        }
        let mut group = element(&[0xA1], &[0x82, 0, 0, 0, b'Z', b'Z', b'-', (b'0' + (c % 10) as u8)]);
        group.extend(element(&[0x9B], &500u32.to_be_bytes()));
        body.extend(element(&[0xA0], &group));
        out.extend(element(&[0x1F, 0x43, 0xB6, 0x75], &body));
    }
    out
}

#[test]
fn given_long_mkv_when_opened_then_ebml_headers_are_not_read_byte_by_byte() {
    let clusters = 200u32;
    let bytes = build_zz_test_mkv(clusters, 1);
    let stats = Rc::new(Cell::new(IoStats::default()));
    let _demux = MkvDemuxer::open(CountingCursor::new(bytes, Rc::clone(&stats))).expect("open ok");
    let s = stats.get();
    // Avant correctif : ~7 read() par cluster (~1500 reads).
    // Apres read_vint groupe (first + width-1) : au plus 4 read() par en-tete de cluster (~900 max).
    assert!(
        s.reads <= u64::from(clusters) * 4 + 250,
        "trop de lectures a l'ouverture : {} reads pour {clusters} clusters",
        s.reads
    );
}

#[test]
fn given_long_mkv_when_scanning_subtitles_then_blocks_are_skipped_without_per_block_seek() {
    let clusters = 100u32;
    let blocks_per_cluster = 20u16;
    let bytes = build_zz_test_mkv(clusters, blocks_per_cluster);
    let stats = Rc::new(Cell::new(IoStats::default()));
    let mut demux = MkvDemuxer::open(CountingCursor::new(bytes, Rc::clone(&stats))).expect("open ok");
    stats.set(IoStats::default());
    let scan = demux.read_subtitle_blocks(2).expect("scan ok");
    let s = stats.get();
    assert_eq!(scan.blocks.len(), (clusters + 2) as usize);
    assert!(!scan.partial);
    // Avant correctif : ~2000 seeks et ~4000 reads.
    // Apres tampon de balayage 64 Kio : quelques dizaines de reads et < 10 seeks.
    assert!(s.seeks <= 10, "trop de seeks pendant le balayage sous-titres : {}", s.seeks);
    assert!(s.reads <= 200, "trop de reads pendant le balayage sous-titres : {}", s.reads);
}
