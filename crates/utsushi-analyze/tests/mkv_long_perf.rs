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

#[derive(Default, Clone, Copy)]
struct ByteStats {
    reads: u64,
    bytes: u64,
    seeks: u64,
    tags_bytes: u64,
    tags_range: Option<(u64, u64)>,
}

struct RangeCountingCursor {
    inner: Cursor<Vec<u8>>,
    stats: Rc<Cell<ByteStats>>,
}

impl RangeCountingCursor {
    fn new(bytes: Vec<u8>, stats: Rc<Cell<ByteStats>>) -> Self {
        Self { inner: Cursor::new(bytes), stats }
    }
}

impl Read for RangeCountingCursor {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let start = self.inner.position();
        let n = self.inner.read(buf)?;
        let end = start + n as u64;
        let mut s = self.stats.get();
        s.reads += 1;
        s.bytes += n as u64;
        if let Some((rs, re)) = s.tags_range {
            let ov_start = start.max(rs);
            let ov_end = end.min(re);
            if ov_end > ov_start {
                s.tags_bytes += ov_end - ov_start;
            }
        }
        self.stats.set(s);
        Ok(n)
    }
}

impl Seek for RangeCountingCursor {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let p = self.inner.seek(pos)?;
        let mut s = self.stats.get();
        s.seeks += 1;
        self.stats.set(s);
        Ok(p)
    }
}

fn find_elem_range(bytes: &[u8], id: &[u8]) -> (u64, u64) {
    let pos = bytes.windows(id.len()).position(|w| w == id).expect("element present");
    let sz_off = pos + id.len();
    let w = bytes[sz_off].leading_zeros() as usize + 1;
    let mut sz = u64::from(bytes[sz_off] & (0xFFu8.checked_shr(w as u32).unwrap_or(0)));
    for &b in &bytes[sz_off + 1..sz_off + w] {
        sz = (sz << 8) | u64::from(b);
    }
    (pos as u64, (sz_off + w) as u64 + sz)
}

fn inject_tags_after_rest(base: &[u8], tags_elems: &[Vec<u8>]) -> (Vec<u8>, (u64, u64)) {
    let seg_pos = base.windows(4).position(|w| w == [0x18, 0x53, 0x80, 0x67]).expect("Segment");
    let seg_data_start = {
        let at = seg_pos + 4;
        let w = base[at].leading_zeros() as usize + 1;
        at + w
    };
    let ebml_hdr = base[..seg_pos].to_vec();
    let rest = base[seg_data_start..].to_vec();

    let mut seg_body = rest;
    let tags_rel_start = seg_body.len() as u64;
    for t in tags_elems {
        seg_body.extend_from_slice(t);
    }
    let tags_rel_end = seg_body.len() as u64;

    let seg = element(&[0x18, 0x53, 0x80, 0x67], &seg_body);
    let new_seg_data_start = {
        let at = ebml_hdr.len() + 4;
        let w = seg[4].leading_zeros() as usize + 1;
        at + w
    };
    let mut out = ebml_hdr;
    out.extend(seg);
    let tags_start = new_seg_data_start as u64 + tags_rel_start;
    let tags_end = new_seg_data_start as u64 + tags_rel_end;
    (out, (tags_start, tags_end))
}

#[test]
fn given_tags_60k_when_probed_and_opened_then_no_tags_body_read_and_subtitles_complete() {
    let base = build_zz_test_mkv_with_cues(10, &[2, 8], &[2, 8]);
    let pad = element(&[0xEC], &vec![0u8; 58 * 1024]);
    let tags = element(&[0x12, 0x54, 0xC3, 0x67], &pad);
    let (bytes, (ts, te)) = inject_tags_after_rest(&base, &[tags]);

    let stats = Rc::new(Cell::new(ByteStats { tags_range: Some((ts, te)), ..ByteStats::default() }));
    let info = utsushi_analyze::probe(RangeCountingCursor::new(bytes.clone(), Rc::clone(&stats)))
        .expect("probe doit accepter un Tags de 60 Kio");
    assert_eq!(info.tracks.len(), 2);
    // Seulement les en-tetes EBML (<= 11 octets dans probe_ebml + 7 octets dans scan_segment_top_level = 18 octets),
    // jamais le corps de Tags.
    assert!(stats.get().tags_bytes <= 18, "probe a lu {} octets dans Tags (attendu <= 18)", stats.get().tags_bytes);

    let stats2 = Rc::new(Cell::new(ByteStats { tags_range: Some((ts, te)), ..ByteStats::default() }));
    let mut demux = MkvDemuxer::open(RangeCountingCursor::new(bytes, Rc::clone(&stats2))).expect("open ok");
    assert!(stats2.get().tags_bytes <= 16, "open a lu {} octets dans Tags (attendu <= 16)", stats2.get().tags_bytes);
    stats2.set(ByteStats { tags_range: Some((ts, te)), ..ByteStats::default() });
    let scan = demux.read_subtitle_blocks(2).expect("scan ok");
    assert!(!scan.partial);
    assert_eq!(scan.blocks.len(), 2);
    // Au plus 64 Kio lus par ensure_subtitle_expected_frames (+ 1 tampon de balayage 64 Kio de scan_segment qui deborde).
    assert!(stats2.get().tags_bytes <= 64 * 1024 + 64 * 1024, "trop d'octets Tags lus : {}", stats2.get().tags_bytes);
}

#[test]
fn given_tags_33k_without_number_of_frames_when_probed_and_opened_then_no_tags_body_read() {
    let base = build_zz_test_mkv_with_cues(10, &[2, 8], &[2, 8]);
    let pad = element(&[0xEC], &vec![0u8; 33 * 1024]);
    let tags = element(&[0x12, 0x54, 0xC3, 0x67], &pad);
    let (bytes, (ts, te)) = inject_tags_after_rest(&base, &[tags]);

    let stats = Rc::new(Cell::new(ByteStats { tags_range: Some((ts, te)), ..ByteStats::default() }));
    utsushi_analyze::probe(RangeCountingCursor::new(bytes.clone(), Rc::clone(&stats)))
        .expect("probe doit accepter un Tags de 33 Kio");
    assert!(stats.get().tags_bytes <= 18, "probe a lu {} octets dans Tags", stats.get().tags_bytes);

    let stats2 = Rc::new(Cell::new(ByteStats { tags_range: Some((ts, te)), ..ByteStats::default() }));
    let mut demux = MkvDemuxer::open(RangeCountingCursor::new(bytes, Rc::clone(&stats2))).expect("open ok");
    assert!(stats2.get().tags_bytes <= 16, "open a lu {} octets dans Tags", stats2.get().tags_bytes);
    stats2.set(ByteStats { tags_range: Some((ts, te)), ..ByteStats::default() });
    let scan = demux.read_subtitle_blocks(2).expect("scan ok");
    assert!(!scan.partial);
    assert_eq!(scan.blocks.len(), 2);
    // Au plus 64 Kio lus par ensure_subtitle_expected_frames (+ 1 tampon de balayage 64 Kio de scan_segment).
    assert!(stats2.get().tags_bytes <= 64 * 1024 + 64 * 1024);
}

#[test]
fn given_2048_tags_of_64k_when_opened_then_reads_at_most_64k_tags_on_subtitle_load() {
    // 2000 Tags de 60 Kio chacun (~120 Mo, sous le plafond top-level de 2048 elements) :
    // l'ouverture ne lit pas leur corps ; le chargement sous-titres est borne a 64 Kio.
    let base = build_zz_test_mkv_with_cues(10, &[2, 8], &[2, 8]);
    let one_body = element(&[0xEC], &vec![0u8; 60 * 1024]);
    let one_tags = element(&[0x12, 0x54, 0xC3, 0x67], &one_body);
    let tags_list: Vec<Vec<u8>> = (0..2000).map(|_| one_tags.clone()).collect();
    let (bytes, (ts, te)) = inject_tags_after_rest(&base, &tags_list);

    let stats = Rc::new(Cell::new(ByteStats { tags_range: Some((ts, te)), ..ByteStats::default() }));
    let mut demux = MkvDemuxer::open(RangeCountingCursor::new(bytes, Rc::clone(&stats))).expect("open ok");
    // Au plus l'en-tete de chaque Tags (<= 2048 * 16 octets), jamais les corps (qui feraient ~120 Mo).
    assert!(
        stats.get().tags_bytes <= 2048 * 16,
        "open a lu {} octets dans Tags (corps lu pendant open !)",
        stats.get().tags_bytes
    );

    stats.set(ByteStats { tags_range: Some((ts, te)), ..ByteStats::default() });
    let scan = demux.read_subtitle_blocks(2).expect("scan ok");
    assert!(!scan.partial);
    assert_eq!(scan.blocks.len(), 2);
    // Au plus 64 Kio lus par ensure_subtitle_expected_frames, + en-tetes top-level (2000 * 16),
    // + 1 tampon de balayage (64 Kio) de scan_segment ; tres loin des ~120 Mo de corps de Tags.
    assert!(
        stats.get().tags_bytes <= 64 * 1024 + 2000 * 16 + 64 * 1024,
        "chargement sous-titres a lu {} octets dans Tags (corps non borne !)",
        stats.get().tags_bytes
    );
}

#[test]
fn given_zero_or_shared_track_uid_when_scanned_then_no_proof_and_full_scan() {
    for (uid_video, uid_sub, label) in
        [(None, Some(0u64), "uid_zero"), (Some(0x2222u64), Some(0x2222u64), "uid_shared")]
    {
        let mut bytes = build_zz_test_mkv_with_cues(50, &[5, 45], &[5]);
        // Remplace la valeur TrackUID de la piste 2 (et ajoute TrackUID sur la piste 1 si demande).
        if let Some(sub_uid) = uid_sub {
            let needle = [0x73, 0xC5, 0x82, 0x22, 0x22];
            let pos = bytes.windows(needle.len()).position(|w| w == needle).expect("TrackUID sub");
            let repl = [0x73, 0xC5, 0x82, (sub_uid >> 8) as u8, sub_uid as u8];
            bytes[pos..pos + 5].copy_from_slice(&repl);
            let tag_needle = [0x63, 0xC5, 0x82, 0x22, 0x22];
            let tpos = bytes.windows(tag_needle.len()).position(|w| w == tag_needle).expect("TagTrackUID");
            let trepl = [0x63, 0xC5, 0x82, (sub_uid >> 8) as u8, sub_uid as u8];
            bytes[tpos..tpos + 5].copy_from_slice(&trepl);
        }
        if let Some(vid_uid) = uid_video {
            // Reconstruit Tracks avec TrackUID partage sur piste 1 (video).
            let mut base = build_zz_test_mkv_with_cues_ext(50, &[5, 45], &[5], Some(1), false);
            // Ajoute un TagTrackUID vide/duplique dans la piste 1 ? Non, testons le chemin par construction propre.
            let (ts0, te0) = find_elem_range(&base, &[0x16, 0x54, 0xAE, 0x6B]);
            let orig_tracks = base[ts0 as usize..te0 as usize].to_vec();
            let orig_sz_w = orig_tracks[4].leading_zeros() as usize + 1;
            let mut p = 4 + orig_sz_w;
            let mut rebuilt = Vec::new();
            while p < orig_tracks.len() {
                let ew = orig_tracks[p + 1].leading_zeros() as usize + 1;
                let mut esz = u64::from(orig_tracks[p + 1] & (0xFFu8.checked_shr(ew as u32).unwrap_or(0)));
                for &b in &orig_tracks[p + 2..p + 1 + ew] {
                    esz = (esz << 8) | u64::from(b);
                }
                let bs = p + 1 + ew;
                let be = bs + esz as usize;
                let mut body = orig_tracks[bs..be].to_vec();
                if body.windows(3).any(|x| x == [0xD7, 0x81, 0x01]) {
                    body.extend(element(&[0x73, 0xC5], &vid_uid.to_be_bytes()[6..]));
                }
                rebuilt.extend(element(&[0xAE], &body));
                p = be;
            }
            // Rebuild Segment with adjusted CueClusterPosition (+5 bytes for the extra TrackUID in TrackEntry 1).
            let rebuilt_tracks = element(&[0x16, 0x54, 0xAE, 0x6B], &rebuilt);
            let extra = (rebuilt_tracks.len() - orig_tracks.len()) as u64;
            let seg_pos = base.windows(4).position(|w| w == [0x18, 0x53, 0x80, 0x67]).expect("Segment");
            let seg_sw = base[seg_pos + 4].leading_zeros() as usize + 1;
            let seg_data_start = seg_pos + 4 + seg_sw;
            let ebml_hdr = base[..seg_pos].to_vec();
            let mut seg_body = base[seg_data_start..].to_vec();
            let rel_ts = ts0 as usize - seg_data_start;
            let rel_te = te0 as usize - seg_data_start;
            seg_body.splice(rel_ts..rel_te, rebuilt_tracks);
            // Patch CueClusterPosition (single cue entry F1).
            let f1 = seg_body.windows(2).position(|w| w == [0xF1, 0x83]).expect("F1 3-byte cue pos");
            let old_pos =
                ((seg_body[f1 + 2] as u64) << 16) | ((seg_body[f1 + 3] as u64) << 8) | seg_body[f1 + 4] as u64;
            let new_pos = old_pos + extra;
            seg_body[f1 + 2..f1 + 5].copy_from_slice(&new_pos.to_be_bytes()[5..]);
            base = ebml_hdr;
            base.extend(element(&[0x18, 0x53, 0x80, 0x67], &seg_body));
            bytes = base;
        }
        let stats = Rc::new(Cell::new(IoStats::default()));
        let mut demux = MkvDemuxer::open(CountingCursor::new(bytes, Rc::clone(&stats))).expect("open ok");
        stats.set(IoStats::default());
        let scan = demux.read_subtitle_blocks(2).expect("scan ok");
        assert!(!scan.partial);
        assert_eq!(
            scan.blocks.len(),
            2,
            "{label} : sans preuve valide, doit faire le parcours complet et trouver les 2 blocs"
        );
    }
}

#[test]
fn given_ambiguous_tag_with_multiple_uids_or_frames_when_scanned_then_no_proof_and_full_scan() {
    for (label, extra_tag_body) in [
        ("two_track_uids", {
            // La bonne valeur (0x2222) vient EN DERNIER : un ecrasement donnerait une fausse preuve.
            let mut targets = element(&[0x63, 0xC5], &[0x33, 0x33]);
            targets.extend(element(&[0x63, 0xC5], &[0x22, 0x22]));
            let mut st = element(&[0x45, 0xA3], b"NUMBER_OF_FRAMES");
            st.extend(element(&[0x44, 0x87], b"1"));
            let mut tag = element(&[0x63, 0xC0], &targets);
            tag.extend(element(&[0x67, 0xC8], &st));
            element(&[0x12, 0x54, 0xC3, 0x67], &element(&[0x73, 0x73], &tag))
        }),
        ("two_number_of_frames", {
            // La bonne valeur ("1", qui correspond au seul bloc indexe) vient EN DERNIER :
            // un ecrasement donnerait une fausse preuve et manquerait le 2e bloc.
            let targets = element(&[0x63, 0xC0], &element(&[0x63, 0xC5], &[0x22, 0x22]));
            let mut st1 = element(&[0x45, 0xA3], b"NUMBER_OF_FRAMES");
            st1.extend(element(&[0x44, 0x87], b"2"));
            let mut st2 = element(&[0x45, 0xA3], b"NUMBER_OF_FRAMES");
            st2.extend(element(&[0x44, 0x87], b"1"));
            let mut tag = targets;
            tag.extend(element(&[0x67, 0xC8], &st1));
            tag.extend(element(&[0x67, 0xC8], &st2));
            element(&[0x12, 0x54, 0xC3, 0x67], &element(&[0x73, 0x73], &tag))
        }),
    ] {
        // Construit un MKV ou les Cues ne couvrent que le cluster 5 (alors que 5 et 45 ont des sous-titres)
        // et ou le Tags est ambigu : ne doit PAS se fier a l'index et doit trouver les 2 blocs.
        let base = build_zz_test_mkv_with_cues(50, &[5, 45], &[5]);
        let (ts, te) = find_elem_range(&base, &[0x12, 0x54, 0xC3, 0x67]);
        let seg_pos = base.windows(4).position(|w| w == [0x18, 0x53, 0x80, 0x67]).expect("Segment");
        let seg_sw = base[seg_pos + 4].leading_zeros() as usize + 1;
        let seg_data_start = seg_pos + 4 + seg_sw;
        let ebml_hdr = base[..seg_pos].to_vec();
        let mut seg_body = base[seg_data_start..].to_vec();
        let old_len = (te - ts) as usize;
        let extra = extra_tag_body.len() as i64 - old_len as i64;
        seg_body.splice(ts as usize - seg_data_start..te as usize - seg_data_start, extra_tag_body);
        let f1 = seg_body.windows(2).position(|w| w == [0xF1, 0x83]).expect("F1 3-byte cue pos");
        let old_pos = ((seg_body[f1 + 2] as u64) << 16) | ((seg_body[f1 + 3] as u64) << 8) | seg_body[f1 + 4] as u64;
        let new_pos = (old_pos as i64 + extra) as u64;
        seg_body[f1 + 2..f1 + 5].copy_from_slice(&new_pos.to_be_bytes()[5..]);
        let mut bytes = ebml_hdr;
        bytes.extend(element(&[0x18, 0x53, 0x80, 0x67], &seg_body));

        let mut demux = MkvDemuxer::open(Cursor::new(bytes)).expect("open ok");
        let scan = demux.read_subtitle_blocks(2).expect("scan ok");
        assert!(!scan.partial);
        assert_eq!(
            scan.blocks.len(),
            2,
            "{label} : Tag ambigu doit desactiver la preuve et lancer le parcours complet"
        );
    }
}

#[test]
fn given_cue_relative_position_on_unknown_size_cluster_when_scanned_then_scans_cluster_without_direct_jump() {
    // Cluster de taille inconnue contenant 2 sous-titres (A avant B), NUMBER_OF_FRAMES = 1,
    // et CueRelativePosition pointant sur B :
    // - sans controle size.is_some(), un saut direct vers B trouve 1 bloc == 1 et rate A ;
    // - avec size.is_some(), scan_cluster parcourt tout le cluster et trouve A et B (2 blocs).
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
            if meta[tpos] != 0xAE {
                break;
            }
            let sw = meta[tpos + 1].leading_zeros() as usize + 1;
            let mut sz = u64::from(meta[tpos + 1] & (0xFFu8.checked_shr(sw as u32).unwrap_or(0)));
            for &b in &meta[tpos + 2..tpos + 1 + sw] {
                sz = (sz << 8) | u64::from(b);
            }
            let bs = tpos + 1 + sw;
            let be = bs + sz as usize;
            let mut body = meta[bs..be].to_vec();
            if body.windows(3).any(|x| x == [0xD7, 0x81, 0x02]) {
                body.extend(element(&[0x73, 0xC5], &track_uid.to_be_bytes()[6..]));
            }
            new_tracks_body.extend(element(&[0xAE], &body));
            tpos = be;
        }
        let new_tracks = element(&[0x16, 0x54, 0xAE, 0x6B], &new_tracks_body);
        meta.splice(tracks_off..tracks_end, new_tracks);
    }

    let mut video = vec![0u8; 4096];
    video[..4].copy_from_slice(&(4096u32 - 4).to_be_bytes());
    video[4] = 0x65;
    let mut cbody = element(&[0xE7], &10_000u32.to_be_bytes());
    cbody.extend(simple_block(1, 0, &video));
    let mut group_a = element(&[0xA1], &[0x82, 0, 0, 0, b'Z', b'Z', b'-', b'A']);
    group_a.extend(element(&[0x9B], &500u32.to_be_bytes()));
    cbody.extend(element(&[0xA0], &group_a));
    let sub_b_rel = cbody.len() as u64;
    let mut group_b = element(&[0xA1], &[0x82, 0, 1, 0, b'Z', b'Z', b'-', b'B']);
    group_b.extend(element(&[0x9B], &500u32.to_be_bytes()));
    cbody.extend(element(&[0xA0], &group_b));
    let mut cluster = vec![0x1F, 0x43, 0xB6, 0x75, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF];
    cluster.extend(cbody);

    let targets = element(&[0x63, 0xC0], &element(&[0x63, 0xC5], &track_uid.to_be_bytes()[6..]));
    let mut st = element(&[0x45, 0xA3], b"NUMBER_OF_FRAMES");
    st.extend(element(&[0x44, 0x87], b"1"));
    let mut tag = targets;
    tag.extend(element(&[0x67, 0xC8], &st));
    let tags_elem = element(&[0x12, 0x54, 0xC3, 0x67], &element(&[0x73, 0x73], &tag));

    let base_off = (meta.len() + tags_elem.len()) as u64;
    let build_cues = |offset: u64| {
        let mut pe = element(&[0xF7], &[2]);
        pe.extend(element(&[0xF1], &uint_bytes(base_off + offset)));
        pe.extend(element(&[0xF0], &uint_bytes(sub_b_rel)));
        let mut cp = element(&[0xB3], &uint_bytes(10_000));
        cp.extend(element(&[0xB7], &pe));
        element(&[0x1C, 0x53, 0xBB, 0x6B], &element(&[0xBB], &cp))
    };
    let mut clen = build_cues(0).len() as u64;
    let mut cues_elem = build_cues(clen);
    if cues_elem.len() as u64 != clen {
        clen = cues_elem.len() as u64;
        cues_elem = build_cues(clen);
    }

    let mut seg_body = meta;
    seg_body.extend(tags_elem);
    seg_body.extend(cues_elem);
    seg_body.extend(cluster);
    let mut bytes = ebml_hdr;
    bytes.extend(element(&[0x18, 0x53, 0x80, 0x67], &seg_body));

    let mut demux = MkvDemuxer::open(Cursor::new(bytes)).expect("open ok");
    let scan = demux.read_subtitle_blocks(2).expect("scan ok");
    assert_eq!(scan.blocks.len(), 2, "sans saut direct, les deux blocs du cluster doivent etre lus");
    assert!(!scan.partial);
}

#[test]
fn given_two_cues_in_same_cluster_where_one_misses_track_when_scanned_then_falls_back_to_full_scan() {
    // Cluster 5 contient 1 sous-titre valide et 1 bloc video ; Cues annonce 2 positions dans le cluster 5
    // pour la piste 2 : l'une pointe sur le vrai sous-titre, l'autre sur la video.
    // NUMBER_OF_FRAMES vaut 1 (pour pieger le controle final seul).
    // Comme la 2e position ne produit PAS un bloc de sa piste, il faut replier.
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
            if meta[tpos] != 0xAE {
                break;
            }
            let sw = meta[tpos + 1].leading_zeros() as usize + 1;
            let mut sz = u64::from(meta[tpos + 1] & (0xFFu8.checked_shr(sw as u32).unwrap_or(0)));
            for &b in &meta[tpos + 2..tpos + 1 + sw] {
                sz = (sz << 8) | u64::from(b);
            }
            let bs = tpos + 1 + sw;
            let be = bs + sz as usize;
            let mut body = meta[bs..be].to_vec();
            if body.windows(3).any(|x| x == [0xD7, 0x81, 0x02]) {
                body.extend(element(&[0x73, 0xC5], &track_uid.to_be_bytes()[6..]));
            }
            new_tracks_body.extend(element(&[0xAE], &body));
            tpos = be;
        }
        let new_tracks = element(&[0x16, 0x54, 0xAE, 0x6B], &new_tracks_body);
        meta.splice(tracks_off..tracks_end, new_tracks);
    }

    let mut video = vec![0u8; 4096];
    video[..4].copy_from_slice(&(4096u32 - 4).to_be_bytes());
    video[4] = 0x65;
    let mut cbody = element(&[0xE7], &10_000u32.to_be_bytes());
    let video_rel = cbody.len() as u64;
    cbody.extend(simple_block(1, 0, &video));
    let sub_rel = cbody.len() as u64;
    let mut group = element(&[0xA1], &[0x82, 0, 0, 0, b'Z', b'Z', b'-', b'O', b'K']);
    group.extend(element(&[0x9B], &500u32.to_be_bytes()));
    cbody.extend(element(&[0xA0], &group));
    let cluster = element(&[0x1F, 0x43, 0xB6, 0x75], &cbody);

    let targets = element(&[0x63, 0xC0], &element(&[0x63, 0xC5], &track_uid.to_be_bytes()[6..]));
    let mut st = element(&[0x45, 0xA3], b"NUMBER_OF_FRAMES");
    st.extend(element(&[0x44, 0x87], b"1"));
    let mut tag = targets;
    tag.extend(element(&[0x67, 0xC8], &st));
    let tags_elem = element(&[0x12, 0x54, 0xC3, 0x67], &element(&[0x73, 0x73], &tag));

    let base_off = (meta.len() + tags_elem.len()) as u64;
    let build_cues = |offset: u64| {
        let mut cb = Vec::new();
        for rel_pos in [video_rel, sub_rel] {
            let mut pe = element(&[0xF7], &[2]);
            pe.extend(element(&[0xF1], &uint_bytes(base_off + offset)));
            pe.extend(element(&[0xF0], &uint_bytes(rel_pos)));
            let mut cp = element(&[0xB3], &uint_bytes(10_000));
            cp.extend(element(&[0xB7], &pe));
            cb.extend(element(&[0xBB], &cp));
        }
        element(&[0x1C, 0x53, 0xBB, 0x6B], &cb)
    };
    let mut clen = build_cues(0).len() as u64;
    let mut cues_elem = build_cues(clen);
    if cues_elem.len() as u64 != clen {
        clen = cues_elem.len() as u64;
        cues_elem = build_cues(clen);
    }

    // Un 2e cluster non indexe contient un 2e bloc de sous-titres :
    // sans le controle par entree Cue (after_len <= before_len), NUMBER_OF_FRAMES=1 est satisfait
    // par la 2e entree du cluster 1 et le bloc non indexe est rate.
    let mut cbody2 = element(&[0xE7], &20_000u32.to_be_bytes());
    let mut group2 = element(&[0xA1], &[0x82, 0, 0, 0, b'Z', b'Z', b'-', b'U', b'N']);
    group2.extend(element(&[0x9B], &500u32.to_be_bytes()));
    cbody2.extend(element(&[0xA0], &group2));
    let cluster2 = element(&[0x1F, 0x43, 0xB6, 0x75], &cbody2);

    let mut seg_body = meta;
    seg_body.extend(tags_elem);
    seg_body.extend(cues_elem);
    seg_body.extend(cluster);
    seg_body.extend(cluster2);
    let mut out = ebml_hdr;
    out.extend(element(&[0x18, 0x53, 0x80, 0x67], &seg_body));

    // Verifie que la 1ere position (video) ne satisfait pas la piste 2 -> repli sur scan_segment -> 2 blocs ok.
    let mut demux = MkvDemuxer::open(Cursor::new(out)).expect("open ok");
    let scan = demux.read_subtitle_blocks(2).expect("scan ok");
    assert_eq!(scan.blocks.len(), 2, "le repli doit trouver aussi le bloc non indexe");
    assert!(!scan.partial);
}

#[test]
fn given_second_track_uid_over_8_bytes_then_counts_as_duplicate_and_full_scan() {
    // La piste 2 a un 1er TrackUID valide (0x2222) puis un 2e TrackUID de 9 octets (> 8) :
    // le 2e doit aussi marquer la piste comme dupliquee -> aucune preuve Tags -> parcours complet (2 blocs).
    let base = build_zz_test_mkv_with_cues_ext(50, &[5, 45], &[5], Some(1), false);
    let (ts0, te0) = find_elem_range(&base, &[0x16, 0x54, 0xAE, 0x6B]);
    let orig_tracks = base[ts0 as usize..te0 as usize].to_vec();
    let orig_sz_w = orig_tracks[4].leading_zeros() as usize + 1;
    let mut p = 4 + orig_sz_w;
    let mut rebuilt = Vec::new();
    while p < orig_tracks.len() {
        let ew = orig_tracks[p + 1].leading_zeros() as usize + 1;
        let mut esz = u64::from(orig_tracks[p + 1] & (0xFFu8.checked_shr(ew as u32).unwrap_or(0)));
        for &b in &orig_tracks[p + 2..p + 1 + ew] {
            esz = (esz << 8) | u64::from(b);
        }
        let bs = p + 1 + ew;
        let be = bs + esz as usize;
        let mut body = orig_tracks[bs..be].to_vec();
        if body.windows(3).any(|x| x == [0xD7, 0x81, 0x02]) {
            body.extend(element(&[0x73, 0xC5], &[0x01; 9]));
        }
        rebuilt.extend(element(&[0xAE], &body));
        p = be;
    }
    let rebuilt_tracks = element(&[0x16, 0x54, 0xAE, 0x6B], &rebuilt);
    let extra = (rebuilt_tracks.len() - orig_tracks.len()) as u64;
    let seg_pos = base.windows(4).position(|w| w == [0x18, 0x53, 0x80, 0x67]).expect("Segment");
    let seg_sw = base[seg_pos + 4].leading_zeros() as usize + 1;
    let seg_data_start = seg_pos + 4 + seg_sw;
    let ebml_hdr = base[..seg_pos].to_vec();
    let mut seg_body = base[seg_data_start..].to_vec();
    seg_body.splice(ts0 as usize - seg_data_start..te0 as usize - seg_data_start, rebuilt_tracks);
    let f1 = seg_body.windows(2).position(|w| w == [0xF1, 0x83]).expect("F1 3-byte cue pos");
    let old_pos = ((seg_body[f1 + 2] as u64) << 16) | ((seg_body[f1 + 3] as u64) << 8) | seg_body[f1 + 4] as u64;
    let new_pos = old_pos + extra;
    seg_body[f1 + 2..f1 + 5].copy_from_slice(&new_pos.to_be_bytes()[5..]);
    let mut bytes = ebml_hdr;
    bytes.extend(element(&[0x18, 0x53, 0x80, 0x67], &seg_body));

    let mut demux = MkvDemuxer::open(Cursor::new(bytes)).expect("open ok");
    let scan = demux.read_subtitle_blocks(2).expect("scan ok");
    assert!(!scan.partial);
    assert_eq!(scan.blocks.len(), 2, "un 2e TrackUID > 8 octets doit desactiver la preuve Tags");
}

#[test]
fn given_first_track_uid_over_8_bytes_then_counts_as_duplicate_and_full_scan() {
    // La piste 2 a un 1er TrackUID de 9 octets (> 8) suivi d'un 2e TrackUID valide (0x2222) :
    // le 1er doit deja marquer la piste comme dupliquee -> aucune preuve Tags -> parcours complet (2 blocs).
    let base = build_zz_test_mkv_with_cues_ext(50, &[5, 45], &[5], Some(1), false);
    let (ts0, te0) = find_elem_range(&base, &[0x16, 0x54, 0xAE, 0x6B]);
    let orig_tracks = base[ts0 as usize..te0 as usize].to_vec();
    let orig_sz_w = orig_tracks[4].leading_zeros() as usize + 1;
    let mut p = 4 + orig_sz_w;
    let mut rebuilt = Vec::new();
    while p < orig_tracks.len() {
        let ew = orig_tracks[p + 1].leading_zeros() as usize + 1;
        let mut esz = u64::from(orig_tracks[p + 1] & (0xFFu8.checked_shr(ew as u32).unwrap_or(0)));
        for &b in &orig_tracks[p + 2..p + 1 + ew] {
            esz = (esz << 8) | u64::from(b);
        }
        let bs = p + 1 + ew;
        let be = bs + esz as usize;
        let mut body = orig_tracks[bs..be].to_vec();
        if body.windows(3).any(|x| x == [0xD7, 0x81, 0x02]) {
            let mut prefixed = element(&[0x73, 0xC5], &[0x01; 9]);
            prefixed.extend(body);
            body = prefixed;
        }
        rebuilt.extend(element(&[0xAE], &body));
        p = be;
    }
    let rebuilt_tracks = element(&[0x16, 0x54, 0xAE, 0x6B], &rebuilt);
    let extra = (rebuilt_tracks.len() - orig_tracks.len()) as u64;
    let seg_pos = base.windows(4).position(|w| w == [0x18, 0x53, 0x80, 0x67]).expect("Segment");
    let seg_sw = base[seg_pos + 4].leading_zeros() as usize + 1;
    let seg_data_start = seg_pos + 4 + seg_sw;
    let ebml_hdr = base[..seg_pos].to_vec();
    let mut seg_body = base[seg_data_start..].to_vec();
    seg_body.splice(ts0 as usize - seg_data_start..te0 as usize - seg_data_start, rebuilt_tracks);
    let f1 = seg_body.windows(2).position(|w| w == [0xF1, 0x83]).expect("F1 3-byte cue pos");
    let old_pos = ((seg_body[f1 + 2] as u64) << 16) | ((seg_body[f1 + 3] as u64) << 8) | seg_body[f1 + 4] as u64;
    let new_pos = old_pos + extra;
    seg_body[f1 + 2..f1 + 5].copy_from_slice(&new_pos.to_be_bytes()[5..]);
    let mut bytes = ebml_hdr;
    bytes.extend(element(&[0x18, 0x53, 0x80, 0x67], &seg_body));

    let mut demux = MkvDemuxer::open(Cursor::new(bytes)).expect("open ok");
    let scan = demux.read_subtitle_blocks(2).expect("scan ok");
    assert!(!scan.partial);
    assert_eq!(scan.blocks.len(), 2, "un 1er TrackUID > 8 octets doit desactiver la preuve Tags");
}

#[test]
fn given_discarded_track_duplicate_uid_then_uid_remains_in_all_uids() {
    // Une 3e piste "autre" (TrackType = 0x10) numero 3, distincte de la piste 2, a deux fois le meme TrackUID (0x2222) :
    // son UID est ecarte pour elle (duplicate_track_uid), mais DOIT rester dans all_uids pour que la piste 2
    // (UID 0x2222) ne paraisse pas unique.
    let base = build_zz_test_mkv_with_cues_ext(50, &[5, 45], &[5], Some(1), false);
    let (ts0, te0) = find_elem_range(&base, &[0x16, 0x54, 0xAE, 0x6B]);
    let orig_tracks = base[ts0 as usize..te0 as usize].to_vec();
    let orig_sz_w = orig_tracks[4].leading_zeros() as usize + 1;
    let mut p = 4 + orig_sz_w;
    let mut rebuilt = Vec::new();
    while p < orig_tracks.len() {
        let ew = orig_tracks[p + 1].leading_zeros() as usize + 1;
        let mut esz = u64::from(orig_tracks[p + 1] & (0xFFu8.checked_shr(ew as u32).unwrap_or(0)));
        for &b in &orig_tracks[p + 2..p + 1 + ew] {
            esz = (esz << 8) | u64::from(b);
        }
        let bs = p + 1 + ew;
        let be = bs + esz as usize;
        rebuilt.extend_from_slice(&orig_tracks[p..be]);
        p = be;
    }
    // Ajoute une piste "autre" (TrackType = 0x10) numero 3 avec TrackUID 0x2222 repete deux fois.
    let mut extra_entry = element(&[0xD7], &[3]);
    extra_entry.extend(element(&[0x83], &[0x10]));
    extra_entry.extend(element(&[0x73, 0xC5], &[0x22, 0x22]));
    extra_entry.extend(element(&[0x73, 0xC5], &[0x22, 0x22]));
    rebuilt.extend(element(&[0xAE], &extra_entry));

    let rebuilt_tracks = element(&[0x16, 0x54, 0xAE, 0x6B], &rebuilt);
    let extra = (rebuilt_tracks.len() - orig_tracks.len()) as u64;
    let seg_pos = base.windows(4).position(|w| w == [0x18, 0x53, 0x80, 0x67]).expect("Segment");
    let seg_sw = base[seg_pos + 4].leading_zeros() as usize + 1;
    let seg_data_start = seg_pos + 4 + seg_sw;
    let ebml_hdr = base[..seg_pos].to_vec();
    let mut seg_body = base[seg_data_start..].to_vec();
    seg_body.splice(ts0 as usize - seg_data_start..te0 as usize - seg_data_start, rebuilt_tracks);
    let f1 = seg_body.windows(2).position(|w| w == [0xF1, 0x83]).expect("F1 3-byte cue pos");
    let old_pos = ((seg_body[f1 + 2] as u64) << 16) | ((seg_body[f1 + 3] as u64) << 8) | seg_body[f1 + 4] as u64;
    let new_pos = old_pos + extra;
    seg_body[f1 + 2..f1 + 5].copy_from_slice(&new_pos.to_be_bytes()[5..]);
    let mut bytes = ebml_hdr;
    bytes.extend(element(&[0x18, 0x53, 0x80, 0x67], &seg_body));

    let mut demux = MkvDemuxer::open(Cursor::new(bytes)).expect("open ok");
    let scan = demux.read_subtitle_blocks(2).expect("scan ok");
    assert!(!scan.partial);
    assert_eq!(scan.blocks.len(), 2, "l'UID d'une piste ecartee doit rester dans all_uids");
}

#[test]
fn given_cancelled_during_ensure_subtitle_expected_frames_then_rewinds_to_first_cluster() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let base = build_zz_test_mkv_with_cues(10, &[2, 8], &[2, 8]);
    let (ts, te) = find_elem_range(&base, &[0x12, 0x54, 0xC3, 0x67]);
    let first_cluster_pos = base.windows(4).position(|w| w == [0x1F, 0x43, 0xB6, 0x75]).expect("first cluster") as u64;
    let armed = Arc::new(AtomicBool::new(false));
    let cancelled = Arc::new(AtomicBool::new(false));
    let rewound = Arc::new(AtomicBool::new(false));

    struct TrackingCancelReader {
        inner: Cursor<Vec<u8>>,
        tags_range: (u64, u64),
        first_cluster_pos: u64,
        armed: Arc<AtomicBool>,
        cancelled: Arc<AtomicBool>,
        rewound: Arc<AtomicBool>,
    }

    impl Read for TrackingCancelReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let pos = self.inner.position();
            if self.armed.load(Ordering::SeqCst)
                && !self.cancelled.load(Ordering::SeqCst)
                && pos >= self.tags_range.0
                && pos < self.tags_range.1
            {
                self.cancelled.store(true, Ordering::SeqCst);
                return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "cancelled"));
            }
            self.inner.read(buf)
        }
    }

    impl Seek for TrackingCancelReader {
        fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
            let new_pos = self.inner.seek(pos)?;
            if self.cancelled.load(Ordering::SeqCst) && new_pos == self.first_cluster_pos {
                self.rewound.store(true, Ordering::SeqCst);
            }
            Ok(new_pos)
        }
    }

    let reader = TrackingCancelReader {
        inner: Cursor::new(base),
        tags_range: (ts, te),
        first_cluster_pos,
        armed: Arc::clone(&armed),
        cancelled: Arc::clone(&cancelled),
        rewound: Arc::clone(&rewound),
    };
    let mut demux = MkvDemuxer::open(reader).expect("open ok");
    armed.store(true, Ordering::SeqCst);

    // io::ErrorKind::Interrupted -> DemuxError::Cancelled dans ensure_subtitle_expected_frames.
    let err = demux.read_subtitle_blocks(2).expect_err("doit propager DemuxError::Cancelled");
    assert_eq!(err, utsushi_analyze::demux::DemuxError::Cancelled);
    assert!(cancelled.load(Ordering::SeqCst), "la lecture Tags doit avoir ete atteinte");
    assert!(rewound.load(Ordering::SeqCst), "rewind_to_first_cluster doit etre appele avant de sortir");
    let pkt = demux.next_packet().expect("next_packet apres annulation Tags ne doit pas echouer");
    assert!(pkt.is_some(), "le curseur doit etre rembobine au premier cluster");
}
