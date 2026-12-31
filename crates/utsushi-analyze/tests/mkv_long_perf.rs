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

fn build_zz_test_mkv_with_cues(clusters: u32, sub_clusters: &[u32], cue_clusters: &[u32]) -> Vec<u8> {
    let head = build_mkv_subtitles(&[MkvSubtitleTrack::srt(2, "fra", "ZZ-TEST")]);
    // Garde uniquement l'en-tete EBML + Segment + Metadata (avant le 1er Cluster).
    let seg_pos = head.windows(4).position(|w| w == [0x18, 0x53, 0x80, 0x67]).expect("Segment");
    let seg_data_start = {
        let at = seg_pos + 4;
        let w = head[at].leading_zeros() as usize + 1;
        at + w
    };
    let first_cluster = head[seg_data_start..].windows(4).position(|w| w == [0x1F, 0x43, 0xB6, 0x75]).expect("Cluster")
        + seg_data_start;
    let meta = head[seg_data_start..first_cluster].to_vec();
    let ebml_hdr = head[..seg_pos].to_vec();

    // Construit les clusters (chaque cluster a ~16 Kio de video factice pour > 64 Kio au total).
    let mut video = vec![0u8; 4096];
    video[..4].copy_from_slice(&(4096u32 - 4).to_be_bytes());
    video[4] = 0x65;
    let mut clusters_buf = Vec::new();
    let mut rel_positions = Vec::new();
    for c in 0..clusters {
        rel_positions.push((meta.len() + clusters_buf.len()) as u64);
        let mut body = element(&[0xE7], &(10_000 + c * 1000).to_be_bytes());
        for b in 0..4i16 {
            body.extend(simple_block(1, b * 20, &video));
        }
        if sub_clusters.contains(&c) {
            let mut group = element(&[0xA1], &[0x82, 0, 0, 0, b'Z', b'Z', b'-', b'O', b'K']);
            group.extend(element(&[0x9B], &500u32.to_be_bytes()));
            body.extend(element(&[0xA0], &group));
        }
        clusters_buf.extend(element(&[0x1F, 0x43, 0xB6, 0x75], &body));
    }

    // Construit Cues avec une taille connue pour pouvoir le placer avant les clusters.
    let cues_for = |offset: u64| {
        let mut cues_body = Vec::new();
        for &c in cue_clusters {
            let mut pos_elem = Vec::new();
            pos_elem.extend(element(&[0xF7], &[2]));
            let rel = rel_positions[c as usize] + offset;
            let be = rel.to_be_bytes();
            let first = be.iter().position(|&b| b != 0).unwrap_or(7);
            pos_elem.extend(element(&[0xF1], &be[first..]));

            let mut cp = Vec::new();
            let t = 10_000 + c * 1000;
            let tbe = t.to_be_bytes();
            let tfirst = tbe.iter().position(|&b| b != 0).unwrap_or(3);
            cp.extend(element(&[0xB3], &tbe[tfirst..]));
            cp.extend(element(&[0xB7], &pos_elem));
            cues_body.extend(element(&[0xBB], &cp));
        }
        element(&[0x1C, 0x53, 0xBB, 0x6B], &cues_body)
    };
    let mut cues_len = cues_for(0).len() as u64;
    let mut cues_elem = cues_for(cues_len);
    if cues_elem.len() as u64 != cues_len {
        cues_len = cues_elem.len() as u64;
        cues_elem = cues_for(cues_len);
    }

    let mut seg_body = meta;
    seg_body.extend(cues_elem);
    seg_body.extend(clusters_buf);
    let mut out = ebml_hdr;
    out.extend(element(&[0x18, 0x53, 0x80, 0x67], &seg_body));
    out
}

#[test]
fn given_mkv_with_cues_covering_subtitles_when_scanned_then_only_indexed_clusters_are_visited() {
    let bytes = build_zz_test_mkv_with_cues(50, &[5, 45], &[5, 45]);
    let stats = Rc::new(Cell::new(IoStats::default()));
    let mut demux = MkvDemuxer::open(CountingCursor::new(bytes, Rc::clone(&stats))).expect("open ok");
    stats.set(IoStats::default());
    let scan = demux.read_subtitle_blocks(2).expect("scan ok");
    let s = stats.get();
    assert_eq!(scan.blocks.len(), 2);
    assert!(!scan.partial);
    // Sans Cues : parcourt les 50 clusters (~800+ Kio lus).
    // Avec Cues : ne visite que 2 clusters (~10 reads, <= 5 seeks).
    assert!(s.reads <= 20, "trop de reads alors que Cues couvre les 2 clusters : {}", s.reads);
    assert!(s.seeks <= 10, "trop de seeks alors que Cues couvre les 2 clusters : {}", s.seeks);
}

#[test]
fn given_mkv_with_lying_cues_when_scanned_then_falls_back_to_full_scan_without_losing_blocks() {
    // Cues pointe vers le cluster 1 (vide de sous-titre), le vrai bloc est au cluster 40.
    let bytes = build_zz_test_mkv_with_cues(50, &[40], &[1]);
    let mut demux = MkvDemuxer::open(Cursor::new(bytes)).expect("open ok");
    let scan = demux.read_subtitle_blocks(2).expect("scan ok");
    assert_eq!(scan.blocks.len(), 1, "repli sur parcours complet requis si Cues ment");
    assert!(!scan.partial);
}
