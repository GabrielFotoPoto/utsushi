//! Tests TDD du budget de sonde pour MKV long (10 181 / 16 384 / 16 385 Clusters).
//! Fichier virtuel creux en mémoire (`ZZ-TEST-*`, zéro octet sur disque pour 12 Go simulés).

use std::io::{self, Read, Seek, SeekFrom};
use std::time::Instant;

use utsushi_analyze::demux::DemuxError;
use utsushi_analyze::demux::mkv::MkvDemuxer;
use utsushi_analyze::{ProbeError, probe};
use utsushi_ipc::Container;
use utsushi_ipc::limits::MAX_CHAPTERS;

fn ebml_vint_size(len: u64) -> Vec<u8> {
    if len < (1u64 << 7) - 1 {
        vec![0x80 | len as u8]
    } else if len < (1u64 << 14) - 1 {
        let v = 0x4000u16 | len as u16;
        v.to_be_bytes().to_vec()
    } else if len < (1u64 << 21) - 1 {
        let v = 0x20_0000u32 | len as u32;
        v.to_be_bytes()[1..].to_vec()
    } else if len < (1u64 << 28) - 1 {
        let v = 0x1000_0000u32 | len as u32;
        v.to_be_bytes().to_vec()
    } else {
        let v = 0x0100_0000_0000_0000u64 | len;
        v.to_be_bytes().to_vec()
    }
}

fn ebml_elem(id: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let be = id.to_be_bytes();
    let first = be.iter().position(|&b| b != 0).unwrap_or(3);
    out.extend_from_slice(&be[first..]);
    out.extend_from_slice(&ebml_vint_size(payload.len() as u64));
    out.extend_from_slice(payload);
    out
}

fn ebml_elem_header(id: u32, size: u64) -> Vec<u8> {
    let mut out = Vec::new();
    let be = id.to_be_bytes();
    let first = be.iter().position(|&b| b != 0).unwrap_or(3);
    out.extend_from_slice(&be[first..]);
    out.extend_from_slice(&ebml_vint_size(size));
    out
}

fn ebml_uint(id: u32, val: u64) -> Vec<u8> {
    let be = val.to_be_bytes();
    let first = be.iter().position(|&b| b != 0).unwrap_or(7);
    ebml_elem(id, &be[first..])
}

fn ebml_str(id: u32, s: &str) -> Vec<u8> {
    ebml_elem(id, s.as_bytes())
}

fn ebml_header() -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&ebml_uint(0x4286, 1));
    body.extend_from_slice(&ebml_uint(0x42F7, 1));
    body.extend_from_slice(&ebml_uint(0x42F2, 4));
    body.extend_from_slice(&ebml_uint(0x42F3, 8));
    body.extend_from_slice(&ebml_str(0x4282, "matroska"));
    body.extend_from_slice(&ebml_uint(0x4287, 4));
    body.extend_from_slice(&ebml_uint(0x4285, 2));
    ebml_elem(0x1A45_DFA3, &body)
}

fn make_minimal_avcc() -> Vec<u8> {
    // SPS minimal 1920x1080 High 8 bits (valide pour la sonde).
    let sps: [u8; 25] = [
        0x67, 0x64, 0x00, 0x28, 0xAC, 0xD9, 0x40, 0x78, 0x02, 0x27, 0xE5, 0xC0, 0x44, 0x00, 0x00, 0x03, 0x00, 0x04,
        0x00, 0x00, 0x03, 0x00, 0xF0, 0x3C, 0x60,
    ];
    let mut avcc = vec![1, 0x64, 0x00, 0x28, 0xFF, 0xE1];
    avcc.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    avcc.extend_from_slice(&sps);
    avcc.push(0); // 0 PPS
    avcc
}

fn make_tracks_7() -> Vec<u8> {
    let mut body = Vec::new();
    // Piste 1 : vidéo H.264 1920x1080
    let mut vid = Vec::new();
    vid.extend_from_slice(&ebml_uint(0xB0, 1920));
    vid.extend_from_slice(&ebml_uint(0xBA, 1080));
    let mut te = Vec::new();
    te.extend_from_slice(&ebml_uint(0xD7, 1));
    te.extend_from_slice(&ebml_uint(0x83, 1));
    te.extend_from_slice(&ebml_str(0x86, "V_MPEG4/ISO/AVC"));
    te.extend_from_slice(&ebml_elem(0x63A2, &make_minimal_avcc()));
    te.extend_from_slice(&ebml_elem(0xE0, &vid));
    body.extend_from_slice(&ebml_elem(0xAE, &te));
    // 3 pistes audio (E-AC-3, E-AC-3, AAC)
    for (num, codec, ch, def) in
        [(2u64, "A_EAC3", 6u64, 0u64), (3u64, "A_EAC3", 8u64, 1u64), (4u64, "A_AAC", 2u64, 0u64)]
    {
        let mut aud = Vec::new();
        let sr = 48_000.0f64.to_be_bytes();
        aud.extend_from_slice(&ebml_elem(0xB5, &sr));
        aud.extend_from_slice(&ebml_uint(0x9F, ch));
        let mut t = Vec::new();
        t.extend_from_slice(&ebml_uint(0xD7, num));
        t.extend_from_slice(&ebml_uint(0x83, 2));
        t.extend_from_slice(&ebml_uint(0x88, def));
        t.extend_from_slice(&ebml_str(0x86, codec));
        t.extend_from_slice(&ebml_elem(0xE1, &aud));
        body.extend_from_slice(&ebml_elem(0xAE, &t));
    }
    // 3 pistes sous-titres SubRip
    for (num, def, forced) in [(5u64, 1u64, 1u64), (6u64, 0u64, 0u64), (7u64, 0u64, 0u64)] {
        let mut t = Vec::new();
        t.extend_from_slice(&ebml_uint(0xD7, num));
        t.extend_from_slice(&ebml_uint(0x83, 17));
        t.extend_from_slice(&ebml_uint(0x88, def));
        t.extend_from_slice(&ebml_uint(0x55AA, forced));
        t.extend_from_slice(&ebml_str(0x86, "S_TEXT/UTF8"));
        body.extend_from_slice(&ebml_elem(0xAE, &t));
    }
    ebml_elem(0x1654_AE6B, &body)
}

fn make_chapters(count: usize) -> Vec<u8> {
    let mut ed = Vec::new();
    for i in 0..count {
        let mut disp = Vec::new();
        disp.extend_from_slice(&ebml_str(0x85, &format!("ZZ-TEST Ch {}", i + 1)));
        let mut atom = Vec::new();
        atom.extend_from_slice(&ebml_uint(0x91, (i as u64) * 10_000_000_000));
        atom.extend_from_slice(&ebml_elem(0x80, &disp));
        ed.extend_from_slice(&ebml_elem(0xB6, &atom));
    }
    let ed_elem = ebml_elem(0x45B9, &ed);
    ebml_elem(0x1043_A770, &ed_elem)
}

/// Lecteur creux représentant un MKV de ~12 Go avec `cluster_count` Clusters de taille réaliste
/// (~1,2 Mo chacun, donc en-tête de 7 octets) sans allouer les corps de Clusters.
struct SparseMkv {
    prefix: Vec<u8>,
    clusters_start: u64,
    cluster_count: usize,
    cluster_stride: u64,
    first_cluster: Vec<u8>,
    cluster_header: Vec<u8>,
    suffix: Vec<u8>,
    total_len: u64,
    pos: u64,
}

impl SparseMkv {
    fn build(cluster_count: usize, chapter_count: usize, extra_before_clusters: &[u8]) -> Self {
        let info_body = [ebml_uint(0x2A_D7B1, 1_000_000), ebml_elem(0x4489, &11_820_000.0f64.to_be_bytes())].concat();
        let info = ebml_elem(0x1549_A966, &info_body);
        let tracks = make_tracks_7();
        let chapters = if chapter_count > 0 { make_chapters(chapter_count) } else { Vec::new() };
        let tags = ebml_elem(0x1254_C367, &ebml_elem(0xEC, &[0u8; 2_280]));

        // Premier cluster : vrai bloc vidéo simple (non-lacé) pour passer probe_first_video_block_lacing.
        let mut blk = vec![0x81, 0x00, 0x00, 0x80, 0x65, 0x00, 0x00, 0x00];
        let mut c0_body = Vec::new();
        c0_body.extend_from_slice(&ebml_uint(0xE7, 0));
        c0_body.extend_from_slice(&ebml_elem(0xA3, &blk));
        let first_cluster = ebml_elem(0x1F43_B675, &c0_body);
        blk.clear();

        // Clusters suivants : taille 1_200_000 octets -> en-tête 4 (ID) + 3 (VINT) = 7 octets.
        let cluster_payload_size: u64 = 1_200_000;
        let cluster_header = ebml_elem_header(0x1F43_B675, cluster_payload_size);
        assert_eq!(cluster_header.len(), 7, "en-tete cluster de 7 octets attendu");
        let cluster_stride = cluster_header.len() as u64 + cluster_payload_size;

        // Cues en fin de fichier (1 seul CuePoint vers le premier Cluster, suivi d'un Void borné).
        let first_cluster_rel =
            (info.len() + tracks.len() + chapters.len() + tags.len() + extra_before_clusters.len()) as u64;
        let mut tp = Vec::new();
        tp.extend_from_slice(&ebml_uint(0xF7, 1));
        tp.extend_from_slice(&ebml_uint(0xF1, first_cluster_rel));
        let mut cp = Vec::new();
        cp.extend_from_slice(&ebml_uint(0xB3, 0));
        cp.extend_from_slice(&ebml_elem(0xB7, &tp));
        let mut cues_body = ebml_elem(0xBB, &cp);
        // Aligner la taille des Cues sur ~1000 octets pour ne pas saturer le test.
        cues_body.extend_from_slice(&ebml_elem(0xEC, &[0u8; 512]));
        let suffix = ebml_elem(0x1C53_BB6B, &cues_body);

        let extra_clusters = cluster_count.saturating_sub(1) as u64;
        let seg_payload_len =
            first_cluster_rel + first_cluster.len() as u64 + extra_clusters * cluster_stride + suffix.len() as u64;

        let mut prefix = ebml_header();
        prefix.extend_from_slice(&ebml_elem_header(0x1853_8067, seg_payload_len));
        prefix.extend_from_slice(&info);
        prefix.extend_from_slice(&tracks);
        prefix.extend_from_slice(&chapters);
        prefix.extend_from_slice(&tags);
        prefix.extend_from_slice(extra_before_clusters);

        let clusters_start = prefix.len() as u64;
        let total_len =
            clusters_start + first_cluster.len() as u64 + extra_clusters * cluster_stride + suffix.len() as u64;

        Self {
            prefix,
            clusters_start,
            cluster_count,
            cluster_stride,
            first_cluster,
            cluster_header,
            suffix,
            total_len,
            pos: 0,
        }
    }

    fn byte_at(&self, offset: u64) -> u8 {
        if offset < self.clusters_start {
            return self.prefix[offset as usize];
        }
        let rel = offset - self.clusters_start;
        let first_len = self.first_cluster.len() as u64;
        if rel < first_len {
            return self.first_cluster[rel as usize];
        }
        let after_first = rel - first_len;
        let extra_len = self.cluster_count.saturating_sub(1) as u64 * self.cluster_stride;
        if after_first < extra_len {
            let in_cluster = after_first % self.cluster_stride;
            if in_cluster < self.cluster_header.len() as u64 {
                return self.cluster_header[in_cluster as usize];
            }
            return 0;
        }
        let in_suffix = after_first - extra_len;
        self.suffix[in_suffix as usize]
    }
}

impl Read for SparseMkv {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.total_len || buf.is_empty() {
            return Ok(0);
        }
        let avail = (self.total_len - self.pos).min(buf.len() as u64) as usize;
        for (i, b) in buf[..avail].iter_mut().enumerate() {
            *b = self.byte_at(self.pos + i as u64);
        }
        self.pos += avail as u64;
        Ok(avail)
    }
}

impl Seek for SparseMkv {
    fn seek(&mut self, style: SeekFrom) -> io::Result<u64> {
        let next = match style {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(d) => (self.total_len as i128).checked_add(i128::from(d)).and_then(|v| u64::try_from(v).ok()),
            SeekFrom::Current(d) => (self.pos as i128).checked_add(i128::from(d)).and_then(|v| u64::try_from(v).ok()),
        }
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek out of bounds"))?;
        self.pos = next;
        Ok(next)
    }
}

#[test]
fn given_mkv_10181_clusters_150_chapitres_cues_fin_when_sonde_then_accepte() {
    let mkv = SparseMkv::build(10_181, 150, &[]);
    let t0 = Instant::now();
    let info = probe(mkv).expect("MKV 10 181 clusters doit etre accepte");
    let elapsed = t0.elapsed();
    assert_eq!(info.container, Container::Mkv);
    assert_eq!(info.duration_ms, 11_820_000);
    assert_eq!(info.tracks.len(), 7);
    assert_eq!(info.chapters.len(), MAX_CHAPTERS);
    eprintln!("sonde 10 181 clusters OK en {elapsed:?}");
}

#[test]
fn given_mkv_16384_clusters_accepte_et_16385_refuse() {
    let mkv_ok = SparseMkv::build(16_384, 150, &[]);
    let t0 = Instant::now();
    let info = probe(mkv_ok).expect("MKV 16 384 clusters doit etre accepte");
    let elapsed = t0.elapsed();
    assert_eq!(info.chapters.len(), MAX_CHAPTERS);
    eprintln!("sonde 16 384 clusters OK en {elapsed:?}");

    let mkv_ko = SparseMkv::build(16_385, 0, &[]);
    let err = probe(mkv_ko).expect_err("MKV 16 385 clusters doit etre refuse");
    assert_eq!(err, ProbeError::TooManyBoxes);
}

#[test]
fn given_voids_premier_niveau_en_masse_when_sonde_then_refuse() {
    // 2 050 elements Void de premier niveau (autres que Clusters) -> refuse par MAX_EBML_ELEMENTS (2 048).
    let mut voids = Vec::new();
    for _ in 0..2_050 {
        voids.extend_from_slice(&ebml_elem(0xEC, &[]));
    }
    let mkv = SparseMkv::build(1, 0, &voids);
    let err = probe(mkv).expect_err("2 050 Void doivent etre refuses");
    assert_eq!(err, ProbeError::TooManyBoxes);
}

#[test]
fn given_mkv_16384_clusters_entete_12_octets_et_cues_fin_when_sonde_then_accepte_et_16385_refuse() {
    // En-tête de 12 octets : ID 4 octets + taille VINT forcée sur 8 octets (0x01..).
    let build_12b = |cluster_count: usize| {
        let mut mkv = SparseMkv::build(cluster_count, 150, &[]);
        let cluster_payload_size: u64 = 1_200_000;
        let mut hdr12 = vec![0x1F, 0x43, 0xB6, 0x75];
        hdr12.extend_from_slice(&(0x0100_0000_0000_0000u64 | cluster_payload_size).to_be_bytes());
        assert_eq!(hdr12.len(), 12);
        let old_hdr_len = mkv.cluster_header.len() as u64;
        mkv.cluster_header = hdr12;
        mkv.cluster_stride = 12 + cluster_payload_size;
        let extra = cluster_count.saturating_sub(1) as u64;
        mkv.total_len += extra * (12 - old_hdr_len);
        // Mettre à jour la taille du Segment dans prefix (VINT 8 octets en fin de Segment header).
        let seg_payload_len =
            mkv.total_len - mkv.clusters_start + (mkv.clusters_start - (ebml_header().len() + 12) as u64);
        let seg_hdr = ebml_elem_header(0x1853_8067, seg_payload_len);
        assert_eq!(seg_hdr.len(), 12);
        let hlen = ebml_header().len();
        mkv.prefix[hlen..hlen + 12].copy_from_slice(&seg_hdr);
        mkv
    };

    let info = probe(build_12b(16_384)).expect("16 384 clusters a en-tete de 12 octets doivent passer");
    assert_eq!(info.chapters.len(), MAX_CHAPTERS);

    let err = probe(build_12b(16_385)).expect_err("16 385 clusters a en-tete de 12 octets doivent etre refuses");
    assert_eq!(err, ProbeError::TooManyBoxes);
}

#[test]
fn given_demuxer_direct_when_2048_non_clusters_passent_2049_et_16385_clusters_refuses() {
    // `SparseMkv::build` place deja 5 non-clusters (Info, Tracks, Chapters, Tags, Cues) avant/apres.
    let make_voids = |total_non_clusters: usize| {
        let count = total_non_clusters - 5;
        let mut v = Vec::with_capacity(count * 2);
        for _ in 0..count {
            v.extend_from_slice(&ebml_elem(0xEC, &[]));
        }
        v
    };

    // 2 048 non-clusters : accepte par MkvDemuxer::open direct.
    let ok = SparseMkv::build(1, 1, &make_voids(2_048));
    let demux = MkvDemuxer::open(ok).expect("2 048 non-clusters doivent passer dans MkvDemuxer::open");
    drop(demux);

    // 2 049 non-clusters : refuse par `other_budget` dans scan_segment_top_level.
    let ko_other = SparseMkv::build(1, 1, &make_voids(2_049));
    let err = MkvDemuxer::open(ko_other).err().expect("2 049 non-clusters doivent echouer");
    assert_eq!(err, DemuxError::LimitExceeded);

    // 16 385 Clusters : refuse par `cluster_budget` dans scan_segment_top_level.
    let ko_clusters = SparseMkv::build(16_385, 0, &[]);
    let err = MkvDemuxer::open(ko_clusters).err().expect("16 385 clusters doivent echouer");
    assert_eq!(err, DemuxError::LimitExceeded);
}

#[test]
fn given_mkv_10181_clusters_et_corps_metadonnees_64kio_when_sonde_then_read_budget_exceeded() {
    // Un second TrackEntry video avec CodecPrivate de 64 Kio consomme MAX_BYTES_READ hors en-tetes de premier niveau.
    let mut big_avcc = make_minimal_avcc();
    big_avcc.resize(64 * 1024, 0);
    let mut vid = Vec::new();
    vid.extend_from_slice(&ebml_uint(0xB0, 1920));
    vid.extend_from_slice(&ebml_uint(0xBA, 1080));
    let mut te = Vec::new();
    te.extend_from_slice(&ebml_uint(0xD7, 9));
    te.extend_from_slice(&ebml_uint(0x83, 1));
    te.extend_from_slice(&ebml_str(0x86, "V_MPEG4/ISO/AVC"));
    te.extend_from_slice(&ebml_elem(0x63A2, &big_avcc));
    te.extend_from_slice(&ebml_elem(0xE0, &vid));
    let tracks_big = ebml_elem(0x1654_AE6B, &ebml_elem(0xAE, &te));

    // Utiliser un MKV de 10 181 clusters avec ces pistes volumineuses (via Void -> non, vrai Tracks de 64 Kio).
    let mut mkv = SparseMkv::build(10_181, 0, &[]);
    let hlen = ebml_header().len() + 12;
    let info_body = [ebml_uint(0x2A_D7B1, 1_000_000), ebml_elem(0x4489, &11_820_000.0f64.to_be_bytes())].concat();
    let info = ebml_elem(0x1549_A966, &info_body);
    let new_first_cluster_rel = (info.len() + tracks_big.len()) as u64;
    let extra = 10_180u64;
    let seg_payload_len =
        new_first_cluster_rel + mkv.first_cluster.len() as u64 + extra * mkv.cluster_stride + mkv.suffix.len() as u64;
    let mut prefix = ebml_header();
    prefix.extend_from_slice(&ebml_elem_header(0x1853_8067, seg_payload_len));
    prefix.extend_from_slice(&info);
    prefix.extend_from_slice(&tracks_big);
    assert!(prefix.len() > hlen);
    mkv.clusters_start = prefix.len() as u64;
    mkv.total_len =
        prefix.len() as u64 + mkv.first_cluster.len() as u64 + extra * mkv.cluster_stride + mkv.suffix.len() as u64;
    mkv.prefix = prefix;

    let err = probe(mkv).expect_err("corps Tracks > 64 Kio avec 10 181 Clusters doit depasser MAX_BYTES_READ");
    assert_eq!(err, ProbeError::ReadBudgetExceeded);
}

#[test]
fn given_16384_clusters_connus_et_cluster_final_taille_inconnue_when_sonde_then_refuse() {
    let build_with_trailing_unknown = |known_clusters: usize| {
        let mut mkv = SparseMkv::build(known_clusters, 0, &[]);
        // Remplace les Cues de fin par un Cluster de taille inconnue (ID + VINT 0xFF) qui termine le Segment.
        let unknown_cluster_hdr = vec![0x1F, 0x43, 0xB6, 0x75, 0xFF];
        let old_suffix_len = mkv.suffix.len() as u64;
        mkv.suffix = unknown_cluster_hdr;
        mkv.total_len = mkv.total_len - old_suffix_len + mkv.suffix.len() as u64;
        let hlen = ebml_header().len();
        let seg_payload_len = mkv.total_len - (hlen + 12) as u64;
        let seg_hdr = ebml_elem_header(0x1853_8067, seg_payload_len);
        assert_eq!(seg_hdr.len(), 12);
        mkv.prefix[hlen..hlen + 12].copy_from_slice(&seg_hdr);
        mkv
    };

    // 16 384 Clusters connus + 1 Cluster de taille inconnue en fin de Segment (pos == limit dans la 1re passe).
    let err_16385 = probe(build_with_trailing_unknown(16_384))
        .expect_err("16 384 Clusters connus + 1 Cluster final taille inconnue doivent etre refuses");
    assert_eq!(err_16385, ProbeError::ElementTooLarge);

    // 16 383 Clusters connus + 1 Cluster de taille inconnue en fin de Segment.
    let res_16384 = probe(build_with_trailing_unknown(16_383));
    assert!(res_16384.is_ok(), "16 383 + unknown-size final ne doit pas etre refuse: {res_16384:?}");
}
