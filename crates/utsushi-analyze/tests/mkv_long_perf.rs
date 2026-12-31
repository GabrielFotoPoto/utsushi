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

fn build_zz_test_mkv_with_cues_ext(
    clusters: u32,
    sub_clusters: &[u32],
    cue_clusters: &[u32],
    num_frames_tag: Option<u64>,
    with_rel_pos: bool,
) -> Vec<u8> {
    let head = build_mkv_subtitles(&[MkvSubtitleTrack::srt(2, "fra", "ZZ-TEST")]);
    let seg_pos = head.windows(4).position(|w| w == [0x18, 0x53, 0x80, 0x67]).expect("Segment");
    let seg_data_start = {
        let at = seg_pos + 4;
        let w = head[at].leading_zeros() as usize + 1;
        at + w
    };
    let first_cluster = head[seg_data_start..].windows(4).position(|w| w == [0x1F, 0x43, 0xB6, 0x75]).expect("Cluster")
        + seg_data_start;
    let mut meta = head[seg_data_start..first_cluster].to_vec();
    let ebml_hdr = head[..seg_pos].to_vec();

    // Injecte TrackUID=0x2222 dans la TrackEntry de la piste 2 si num_frames_tag est demande.
    let track_uid = 0x2222u64;
    if num_frames_tag.is_some()
        && let Some(tracks_off) = meta.windows(4).position(|w| w == [0x16, 0x54, 0xAE, 0x6B])
    {
        let sz_off = tracks_off + 4;
        let w = meta[sz_off].leading_zeros() as usize + 1;
        let tracks_end = sz_off + w + {
            let mut val = u64::from(meta[sz_off] & (0xFFu8.checked_shr(w as u32).unwrap_or(0)));
            for &b in &meta[sz_off + 1..sz_off + w] {
                val = (val << 8) | u64::from(b);
            }
            val as usize
        };
        let mut tpos = sz_off + w;
        let mut new_tracks_body = Vec::new();
        while tpos < tracks_end {
            let id = meta[tpos];
            if id != 0xAE {
                break;
            }
            let sw = meta[tpos + 1].leading_zeros() as usize + 1;
            let mut sz = u64::from(meta[tpos + 1] & (0xFFu8.checked_shr(sw as u32).unwrap_or(0)));
            for &b in &meta[tpos + 2..tpos + 1 + sw] {
                sz = (sz << 8) | u64::from(b);
            }
            let body_start = tpos + 1 + sw;
            let body_end = body_start + sz as usize;
            let mut entry_body = meta[body_start..body_end].to_vec();
            if entry_body.windows(3).any(|x| x == [0xD7, 0x81, 0x02]) {
                entry_body.extend(element(&[0x73, 0xC5], &track_uid.to_be_bytes()[6..]));
            }
            new_tracks_body.extend(element(&[0xAE], &entry_body));
            tpos = body_end;
        }
        let new_tracks = element(&[0x16, 0x54, 0xAE, 0x6B], &new_tracks_body);
        meta.splice(tracks_off..tracks_end, new_tracks);
    }

    // Construit les clusters (chaque cluster a ~16 Kio de video factice pour > 64 Kio au total).
    let mut video = vec![0u8; 4096];
    video[..4].copy_from_slice(&(4096u32 - 4).to_be_bytes());
    video[4] = 0x65;
    let mut clusters_buf = Vec::new();
    let mut rel_positions = Vec::new();
    let mut rel_in_cluster = vec![None::<u64>; clusters as usize];
    for c in 0..clusters {
        rel_positions.push((meta.len() + clusters_buf.len()) as u64);
        let mut body = element(&[0xE7], &(10_000 + c * 1000).to_be_bytes());
        for b in 0..4i16 {
            body.extend(simple_block(1, b * 20, &video));
        }
        if sub_clusters.contains(&c) {
            rel_in_cluster[c as usize] = Some(body.len() as u64);
            let mut group = element(&[0xA1], &[0x82, 0, 0, 0, b'Z', b'Z', b'-', b'O', b'K']);
            group.extend(element(&[0x9B], &500u32.to_be_bytes()));
            body.extend(element(&[0xA0], &group));
        }
        clusters_buf.extend(element(&[0x1F, 0x43, 0xB6, 0x75], &body));
    }

    let tags_elem = if let Some(nf) = num_frames_tag {
        let targets = element(&[0x63, 0xC0], &element(&[0x63, 0xC5], &track_uid.to_be_bytes()[6..]));
        let mut st = element(&[0x45, 0xA3], b"NUMBER_OF_FRAMES");
        st.extend(element(&[0x44, 0x87], nf.to_string().as_bytes()));
        let mut tag = targets;
        tag.extend(element(&[0x67, 0xC8], &st));
        element(&[0x12, 0x54, 0xC3, 0x67], &element(&[0x73, 0x73], &tag))
    } else {
        Vec::new()
    };

    let cues_for = |offset: u64| {
        let mut cues_body = Vec::new();
        for &c in cue_clusters {
            let mut pos_elem = Vec::new();
            pos_elem.extend(element(&[0xF7], &[2]));
            let rel = rel_positions[c as usize] + offset;
            let be = rel.to_be_bytes();
            let first = be.iter().position(|&b| b != 0).unwrap_or(7);
            pos_elem.extend(element(&[0xF1], &be[first..]));
            if with_rel_pos && let Some(rp) = rel_in_cluster[c as usize] {
                let rbe = rp.to_be_bytes();
                let rfirst = rbe.iter().position(|&b| b != 0).unwrap_or(7);
                pos_elem.extend(element(&[0xF0], &rbe[rfirst..]));
            }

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
    let base_off = tags_elem.len() as u64;
    let mut cues_len = cues_for(base_off).len() as u64;
    let mut cues_elem = cues_for(base_off + cues_len);
    if cues_elem.len() as u64 != cues_len {
        cues_len = cues_elem.len() as u64;
        cues_elem = cues_for(base_off + cues_len);
    }

    let mut seg_body = meta;
    seg_body.extend(tags_elem);
    seg_body.extend(cues_elem);
    seg_body.extend(clusters_buf);
    let mut out = ebml_hdr;
    out.extend(element(&[0x18, 0x53, 0x80, 0x67], &seg_body));
    out
}

fn build_zz_test_mkv_with_cues(clusters: u32, sub_clusters: &[u32], cue_clusters: &[u32]) -> Vec<u8> {
    build_zz_test_mkv_with_cues_ext(clusters, sub_clusters, cue_clusters, Some(cue_clusters.len() as u64), false)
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

#[test]
fn given_mkv_with_incomplete_cues_missing_one_block_when_scanned_then_falls_back_to_full_scan() {
    // 3 blocs reels (clusters 5, 25, 45), mais Cues n'en liste que 2 (5 et 45) ; NUMBER_OF_FRAMES=3.
    let bytes = build_zz_test_mkv_with_cues_ext(50, &[5, 25, 45], &[5, 45], Some(3), false);
    let mut demux = MkvDemuxer::open(Cursor::new(bytes)).expect("open ok");
    let scan = demux.read_subtitle_blocks(2).expect("scan ok");
    assert_eq!(scan.blocks.len(), 3, "une ligne manquante dans Cues ne doit jamais etre perdue en silence");
    assert!(!scan.partial);
}

#[test]
fn given_mkv_with_cues_without_number_of_frames_when_scanned_then_falls_back_to_full_scan() {
    // Sans NUMBER_OF_FRAMES dans Tags, impossible de prouver que Cues est complet -> repli complet.
    let bytes = build_zz_test_mkv_with_cues_ext(50, &[5, 25, 45], &[5, 45], None, false);
    let mut demux = MkvDemuxer::open(Cursor::new(bytes)).expect("open ok");
    let scan = demux.read_subtitle_blocks(2).expect("scan ok");
    assert_eq!(scan.blocks.len(), 3, "sans preuve NUMBER_OF_FRAMES, aucun bloc ne doit etre perdu");
    assert!(!scan.partial);
}

#[test]
fn given_mkv_with_cues_and_relative_position_when_scanned_then_reads_blocks_directly() {
    let bytes = build_zz_test_mkv_with_cues_ext(50, &[5, 45], &[5, 45], Some(2), true);
    let stats = Rc::new(Cell::new(IoStats::default()));
    let mut demux = MkvDemuxer::open(CountingCursor::new(bytes, Rc::clone(&stats))).expect("open ok");
    stats.set(IoStats::default());
    let scan = demux.read_subtitle_blocks(2).expect("scan ok");
    assert_eq!(scan.blocks.len(), 2);
    assert!(!scan.partial);
}

/// Construit un MKV avec un seul sous-titre dans le cluster 45, un `NUMBER_OF_FRAMES=1` dans `Tags`,
/// et un `CueRelativePosition` surchargeable (valeur brute en octets) dans `Cues`.
fn build_zz_test_mkv_with_custom_rel_pos(
    sub_cluster: u32,
    video_patch: impl FnOnce(&mut [u8]) -> u64,
    rel_pos_override: impl FnOnce(u64, u64) -> Vec<u8>,
) -> Vec<u8> {
    let head = build_mkv_subtitles(&[MkvSubtitleTrack::srt(2, "fra", "ZZ-TEST")]);
    let seg_pos = head.windows(4).position(|w| w == [0x18, 0x53, 0x80, 0x67]).expect("Segment");
    let seg_data_start = {
        let at = seg_pos + 4;
        let w = head[at].leading_zeros() as usize + 1;
        at + w
    };
    let first_cluster = head[seg_data_start..].windows(4).position(|w| w == [0x1F, 0x43, 0xB6, 0x75]).expect("Cluster")
        + seg_data_start;
    let mut meta = head[seg_data_start..first_cluster].to_vec();
    let ebml_hdr = head[..seg_pos].to_vec();

    let track_uid = 0x2222u64;
    if let Some(tracks_off) = meta.windows(4).position(|w| w == [0x16, 0x54, 0xAE, 0x6B]) {
        let sz_off = tracks_off + 4;
        let w = meta[sz_off].leading_zeros() as usize + 1;
        let tracks_end = sz_off + w + {
            let mut val = u64::from(meta[sz_off] & (0xFFu8.checked_shr(w as u32).unwrap_or(0)));
            for &b in &meta[sz_off + 1..sz_off + w] {
                val = (val << 8) | u64::from(b);
            }
            val as usize
        };
        let mut tpos = sz_off + w;
        let mut new_tracks_body = Vec::new();
        while tpos < tracks_end {
            let id = meta[tpos];
            if id != 0xAE {
                break;
            }
            let sw = meta[tpos + 1].leading_zeros() as usize + 1;
            let mut sz = u64::from(meta[tpos + 1] & (0xFFu8.checked_shr(sw as u32).unwrap_or(0)));
            for &b in &meta[tpos + 2..tpos + 1 + sw] {
                sz = (sz << 8) | u64::from(b);
            }
            let body_start = tpos + 1 + sw;
            let body_end = body_start + sz as usize;
            let mut entry_body = meta[body_start..body_end].to_vec();
            if entry_body.windows(3).any(|x| x == [0xD7, 0x81, 0x02]) {
                entry_body.extend(element(&[0x73, 0xC5], &track_uid.to_be_bytes()[6..]));
            }
            new_tracks_body.extend(element(&[0xAE], &entry_body));
            tpos = body_end;
        }
        let new_tracks = element(&[0x16, 0x54, 0xAE, 0x6B], &new_tracks_body);
        meta.splice(tracks_off..tracks_end, new_tracks);
    }

    let mut video_patch = Some(video_patch);
    let clusters = 50u32;
    let mut clusters_buf = Vec::new();
    let mut cluster_rel = 0u64;
    let mut video_block_rel = 0u64;
    let mut patch_rel_in_video = 0u64;
    for c in 0..clusters {
        if c == sub_cluster {
            cluster_rel = (meta.len() + clusters_buf.len()) as u64;
        }
        let mut body = element(&[0xE7], &(10_000 + c * 1000).to_be_bytes());
        let mut video = vec![0u8; 4096];
        video[..4].copy_from_slice(&(4096u32 - 4).to_be_bytes());
        video[4] = 0x65;
        if c == sub_cluster {
            video_block_rel = body.len() as u64;
            if let Some(patch) = video_patch.take() {
                patch_rel_in_video = patch(&mut video);
            }
        }
        body.extend(simple_block(1, 0, &video));
        for b in 1..4i16 {
            body.extend(simple_block(1, b * 20, &video));
        }
        if c == sub_cluster {
            let mut group = element(&[0xA1], &[0x82, 0, 0, 0, b'Z', b'Z', b'-', b'O', b'K']);
            group.extend(element(&[0x9B], &500u32.to_be_bytes()));
            body.extend(element(&[0xA0], &group));
        }
        clusters_buf.extend(element(&[0x1F, 0x43, 0xB6, 0x75], &body));
    }

    // Offset du payload video a l'interieur du SimpleBlock (1 octet id + 2 octets size + 4 octets entete).
    let patched_rel_in_cluster = video_block_rel + 1 + 2 + 4 + patch_rel_in_video;
    let rel_pos_bytes = rel_pos_override(video_block_rel, patched_rel_in_cluster);

    let targets = element(&[0x63, 0xC0], &element(&[0x63, 0xC5], &track_uid.to_be_bytes()[6..]));
    let mut st = element(&[0x45, 0xA3], b"NUMBER_OF_FRAMES");
    st.extend(element(&[0x44, 0x87], b"1"));
    let mut tag = targets;
    tag.extend(element(&[0x67, 0xC8], &st));
    let tags_elem = element(&[0x12, 0x54, 0xC3, 0x67], &element(&[0x73, 0x73], &tag));

    let cues_for = |offset: u64| {
        let mut pos_elem = Vec::new();
        pos_elem.extend(element(&[0xF7], &[2]));
        let rel = cluster_rel + offset;
        let be = rel.to_be_bytes();
        let first = be.iter().position(|&b| b != 0).unwrap_or(7);
        pos_elem.extend(element(&[0xF1], &be[first..]));
        pos_elem.extend(element(&[0xF0], &rel_pos_bytes));

        let mut cp = Vec::new();
        let t = 10_000 + sub_cluster * 1000;
        let tbe = t.to_be_bytes();
        let tfirst = tbe.iter().position(|&b| b != 0).unwrap_or(3);
        cp.extend(element(&[0xB3], &tbe[tfirst..]));
        cp.extend(element(&[0xB7], &pos_elem));
        element(&[0x1C, 0x53, 0xBB, 0x6B], &element(&[0xBB], &cp))
    };
    let base_off = tags_elem.len() as u64;
    let mut cues_len = cues_for(base_off).len() as u64;
    let mut cues_elem = cues_for(base_off + cues_len);
    if cues_elem.len() as u64 != cues_len {
        cues_len = cues_elem.len() as u64;
        cues_elem = cues_for(base_off + cues_len);
    }

    let mut seg_body = meta;
    seg_body.extend(tags_elem);
    seg_body.extend(cues_elem);
    seg_body.extend(clusters_buf);
    let mut out = ebml_hdr;
    out.extend(element(&[0x18, 0x53, 0x80, 0x67], &seg_body));
    out
}

fn uint_bytes(v: u64) -> Vec<u8> {
    let be = v.to_be_bytes();
    let first = be.iter().position(|&b| b != 0).unwrap_or(7);
    be[first..].to_vec()
}

#[test]
fn given_cue_relative_position_to_arbitrary_bytes_when_scanned_then_falls_back_to_full_scan() {
    // Pointage sur des octets 0x00 (ID EBML invalide -> MalformedData).
    let bytes = build_zz_test_mkv_with_custom_rel_pos(
        45,
        |video| {
            video[64..72].fill(0x00);
            64
        },
        |_video_block_rel, patched_rel| uint_bytes(patched_rel),
    );
    let mut demux = MkvDemuxer::open(Cursor::new(bytes)).expect("open ok");
    let scan = demux.read_subtitle_blocks(2).expect("scan ok");
    assert_eq!(scan.blocks.len(), 1, "repli sur parcours complet requis si CueRelativePosition vise du bruit");
    assert!(!scan.partial);
}

#[test]
fn given_cue_relative_position_to_overflowing_size_when_scanned_then_falls_back_to_full_scan() {
    // Pointage sur un faux SimpleBlock dont la taille deborde largement du Cluster.
    let bytes = build_zz_test_mkv_with_custom_rel_pos(
        45,
        |video| {
            video[64] = 0xA3;
            // Taille 0x0F_FF_FF_FF sur 4 octets.
            video[65..69].copy_from_slice(&[0x1F, 0xFF, 0xFF, 0xFF]);
            64
        },
        |_video_block_rel, patched_rel| uint_bytes(patched_rel),
    );
    let mut demux = MkvDemuxer::open(Cursor::new(bytes)).expect("open ok");
    let scan = demux.read_subtitle_blocks(2).expect("scan ok");
    assert_eq!(
        scan.blocks.len(),
        1,
        "repli sur parcours complet requis si la taille du bloc indexe deborde du cluster"
    );
    assert!(!scan.partial);
}

#[test]
fn given_cue_relative_position_to_other_track_block_when_scanned_then_falls_back_to_full_scan() {
    // Pointage sur le bloc video (piste 1) du meme cluster au lieu du sous-titre (piste 2).
    let bytes =
        build_zz_test_mkv_with_custom_rel_pos(45, |_video| 0, |video_block_rel, _patched| uint_bytes(video_block_rel));
    let mut demux = MkvDemuxer::open(Cursor::new(bytes)).expect("open ok");
    let scan = demux.read_subtitle_blocks(2).expect("scan ok");
    assert_eq!(scan.blocks.len(), 1, "repli sur parcours complet requis si CueRelativePosition vise une autre piste");
    assert!(!scan.partial);
}

#[test]
fn given_tags_under_64k_with_thousands_of_small_elements_when_opened_then_opens_successfully() {
    // Tags de ~34 Kio (< 64 Kio) contenant 17 000 petits elements Void (2 octets chacun),
    // place AVANT Tracks pour verifier qu'il ne consomme pas le budget de l'ouverture.
    let head = build_mkv_subtitles(&[MkvSubtitleTrack::srt(2, "fra", "ZZ-TEST")]);
    let seg_pos = head.windows(4).position(|w| w == [0x18, 0x53, 0x80, 0x67]).expect("Segment");
    let seg_data_start = {
        let at = seg_pos + 4;
        let w = head[at].leading_zeros() as usize + 1;
        at + w
    };
    let ebml_hdr = head[..seg_pos].to_vec();
    let rest = head[seg_data_start..].to_vec();

    let mut tags_body = Vec::with_capacity(17_000 * 2);
    for _ in 0..17_000 {
        tags_body.extend_from_slice(&[0xEC, 0x80]);
    }
    assert!(tags_body.len() < 64 * 1024);
    let tags_elem = element(&[0x12, 0x54, 0xC3, 0x67], &tags_body);

    let mut seg_body = tags_elem;
    seg_body.extend(rest);
    let mut out = ebml_hdr;
    out.extend(element(&[0x18, 0x53, 0x80, 0x67], &seg_body));

    let mut demux = MkvDemuxer::open(Cursor::new(out)).expect("Tags volumineux ne doit pas faire refuser l'ouverture");
    let scan = demux.read_subtitle_blocks(2).expect("scan ok");
    assert!(!scan.partial);
    assert_eq!(scan.blocks.len(), 2);
}

#[test]
fn given_corrupted_tags_when_opened_then_opens_without_proof() {
    let head = build_mkv_subtitles(&[MkvSubtitleTrack::srt(2, "fra", "ZZ-TEST")]);
    let seg_pos = head.windows(4).position(|w| w == [0x18, 0x53, 0x80, 0x67]).expect("Segment");
    let seg_data_start = {
        let at = seg_pos + 4;
        let w = head[at].leading_zeros() as usize + 1;
        at + w
    };
    let ebml_hdr = head[..seg_pos].to_vec();
    let rest = head[seg_data_start..].to_vec();

    // Tags abime : taille interne d'un Tag qui deborde et octets invalides.
    let corrupted_tags = element(&[0x12, 0x54, 0xC3, 0x67], &[0x73, 0x73, 0x40, 0xFF, 0x00, 0x00]);
    let mut seg_body = corrupted_tags;
    seg_body.extend(rest);
    let mut out = ebml_hdr;
    out.extend(element(&[0x18, 0x53, 0x80, 0x67], &seg_body));

    let mut demux = MkvDemuxer::open(Cursor::new(out)).expect("Tags abime ne doit pas faire refuser l'ouverture");
    let scan = demux.read_subtitle_blocks(2).expect("scan ok");
    assert!(!scan.partial);
    assert_eq!(scan.blocks.len(), 2);
}

#[test]
fn given_cue_relative_position_of_9_bytes_when_opened_then_opens_and_ignores_rel_pos() {
    // CueRelativePosition de 9 octets (> 8) : doit etre ignore (None), jamais une erreur d'ouverture.
    let bytes = build_zz_test_mkv_with_custom_rel_pos(
        45,
        |_video| 0,
        |_video_block_rel, _patched| vec![0, 0, 0, 0, 0, 0, 0, 0, 1],
    );
    let mut demux = MkvDemuxer::open(Cursor::new(bytes))
        .expect("CueRelativePosition de 9 octets ne doit pas faire refuser l'ouverture");
    let scan = demux.read_subtitle_blocks(2).expect("scan ok");
    assert_eq!(scan.blocks.len(), 1);
    assert!(!scan.partial);
}
