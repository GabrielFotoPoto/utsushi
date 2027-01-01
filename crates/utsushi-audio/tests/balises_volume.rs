//! Tests des balises ReplayGain et R128 (#7, PR 4).
//!
//! Tous les fichiers sont fabriqués en mémoire à partir des fixtures du dépôt (aucun son joué, aucune fenêtre).
#![allow(unsafe_code)]

use std::path::PathBuf;

use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::AudioCodecParameters;
use symphonia::core::codecs::video::VideoCodecParameters;
use symphonia::core::formats::Track;
use utsushi_audio::replaygain::{MAX_TAG_VALUE_BYTES, has_single_audio_track, parse_loudness_from_raw_entries};
use utsushi_audio::{AudioDecoderSession, MeasureSource, measure_session_with_source};

fn fixture(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("fixture manquante {} : {e}", path.display()))
}

// --- Helpers de fabrication de conteneurs avec balises -----------------------------------------------

/// Construit un bloc VorbisComment (sans le bit de framing Ogg) contenant `comments`.
fn build_vorbis_comment_payload(comments: &[(&str, &str)]) -> Vec<u8> {
    let vendor = b"utsushi-test";
    let mut out = Vec::new();
    out.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    out.extend_from_slice(vendor);
    out.extend_from_slice(&(comments.len() as u32).to_le_bytes());
    for (k, v) in comments {
        let entry = format!("{k}={v}");
        out.extend_from_slice(&(entry.len() as u32).to_le_bytes());
        out.extend_from_slice(entry.as_bytes());
    }
    out
}

/// Injecte un bloc VORBIS_COMMENT (et optionnellement un bloc PICTURE factice de `picture_bytes`) dans un FLAC.
fn flac_with_comments_and_picture(base: &[u8], comments: &[(&str, &str)], picture_bytes: usize) -> Vec<u8> {
    assert!(base.starts_with(b"fLaC"), "fixture FLAC invalide");
    let mut pos = 4usize;
    let mut blocks: Vec<(u8, Vec<u8>)> = Vec::new();
    loop {
        let hdr = base[pos];
        let is_last = (hdr & 0x80) != 0;
        let kind = hdr & 0x7F;
        let len = ((base[pos + 1] as usize) << 16) | ((base[pos + 2] as usize) << 8) | (base[pos + 3] as usize);
        pos += 4;
        let data = base[pos..pos + len].to_vec();
        pos += len;
        if kind != 4 {
            blocks.push((kind, data));
        }
        if is_last {
            break;
        }
    }
    let audio_frames = &base[pos..];
    if !comments.is_empty() {
        blocks.push((4, build_vorbis_comment_payload(comments)));
    }
    if picture_bytes > 0 {
        // Bloc FLAC PICTURE (type 6) valide : type=3 (front cover), mime="image/png", desc="", 0x0x0x0, data.
        let mut pic = Vec::with_capacity(32 + 9 + picture_bytes);
        pic.extend_from_slice(&3u32.to_be_bytes());
        pic.extend_from_slice(&9u32.to_be_bytes());
        pic.extend_from_slice(b"image/png");
        pic.extend_from_slice(&0u32.to_be_bytes()); // description
        pic.extend_from_slice(&[0u8; 16]); // w, h, depth, colors
        pic.extend_from_slice(&(picture_bytes as u32).to_be_bytes());
        pic.resize(pic.len() + picture_bytes, 0xAB);
        // Un bloc FLAC est borné à 2^24 - 1 octets (~16 Mio) : découper si nécessaire.
        let mut rem = picture_bytes;
        if pic.len() <= 0xFF_FFFF {
            blocks.push((6, pic));
        } else {
            while rem > 0 {
                let chunk = rem.min(12 * 1024 * 1024);
                let mut part = Vec::with_capacity(41 + chunk);
                part.extend_from_slice(&3u32.to_be_bytes());
                part.extend_from_slice(&9u32.to_be_bytes());
                part.extend_from_slice(b"image/png");
                part.extend_from_slice(&0u32.to_be_bytes());
                part.extend_from_slice(&[0u8; 16]);
                part.extend_from_slice(&(chunk as u32).to_be_bytes());
                part.resize(part.len() + chunk, 0xAB);
                blocks.push((6, part));
                rem -= chunk;
            }
        }
    }

    let mut out = Vec::with_capacity(base.len() + picture_bytes + 512);
    out.extend_from_slice(b"fLaC");
    let last_idx = blocks.len() - 1;
    for (idx, (kind, data)) in blocks.into_iter().enumerate() {
        let len = data.len();
        assert!(len <= 0xFF_FFFF);
        let hdr = kind | if idx == last_idx { 0x80 } else { 0x00 };
        out.push(hdr);
        out.push(((len >> 16) & 0xFF) as u8);
        out.push(((len >> 8) & 0xFF) as u8);
        out.push((len & 0xFF) as u8);
        out.extend_from_slice(&data);
    }
    out.extend_from_slice(audio_frames);
    out
}

fn ogg_crc32(page: &[u8]) -> u32 {
    let mut crc = 0u32;
    for &b in page {
        crc ^= u32::from(b) << 24;
        for _ in 0..8 {
            if (crc & 0x8000_0000) != 0 {
                crc = (crc << 1) ^ 0x04C1_1DB7;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

/// Remplace le paquet VorbisComment (page 2) dans un flux Ogg Vorbis simple.
fn ogg_vorbis_with_comments(base: &[u8], comments: &[(&str, &str)]) -> Vec<u8> {
    // Parse les pages Ogg : page 0 = ID header, page 1 = comment + setup headers.
    let mut pages: Vec<(Vec<u8>, Vec<Vec<u8>>)> = Vec::new();
    let mut pos = 0usize;
    while pos + 27 <= base.len() && &base[pos..pos + 4] == b"OggS" {
        let seg_count = usize::from(base[pos + 26]);
        let seg_table = &base[pos + 27..pos + 27 + seg_count];
        let body_start = pos + 27 + seg_count;
        let body_len: usize = seg_table.iter().map(|&s| usize::from(s)).sum();
        let header = base[pos..pos + 27].to_vec();
        // Découper en paquets complets sur cette page.
        let mut pkts = Vec::new();
        let mut cur = Vec::new();
        let mut off = body_start;
        for &lace in seg_table {
            cur.extend_from_slice(&base[off..off + usize::from(lace)]);
            off += usize::from(lace);
            if lace < 255 {
                pkts.push(std::mem::take(&mut cur));
            }
        }
        if !cur.is_empty() {
            pkts.push(cur);
        }
        pages.push((header, pkts));
        pos = body_start + body_len;
    }
    assert!(pages.len() >= 2, "fixture Ogg trop courte");
    // Remplacer le 1er paquet de la page 1 (`\x03vorbis...`).
    let mut new_comment = Vec::new();
    new_comment.push(0x03);
    new_comment.extend_from_slice(b"vorbis");
    new_comment.extend_from_slice(&build_vorbis_comment_payload(comments));
    new_comment.push(0x01); // framing bit
    assert!(pages[1].1[0].starts_with(b"\x03vorbis"), "paquet commentaire Vorbis introuvable");
    pages[1].1[0] = new_comment;

    // Réassembler la page 1 avec nouvelle table de segments et nouveau CRC-32.
    let mut out = Vec::with_capacity(base.len() + 256);
    // Page 0 inchangée.
    let p0_seg_count = usize::from(base[26]);
    let p0_body_len: usize = base[27..27 + p0_seg_count].iter().map(|&s| usize::from(s)).sum();
    let p0_end = 27 + p0_seg_count + p0_body_len;
    out.extend_from_slice(&base[..p0_end]);

    // Page 1 reconstruite.
    let mut segs = Vec::new();
    let mut body = Vec::new();
    for pkt in &pages[1].1 {
        let mut rem = pkt.len();
        while rem >= 255 {
            segs.push(255u8);
            rem -= 255;
        }
        segs.push(rem as u8);
        body.extend_from_slice(pkt);
    }
    let mut p1 = pages[1].0.clone();
    p1[22..26].copy_from_slice(&[0, 0, 0, 0]);
    p1[26] = segs.len() as u8;
    p1.extend_from_slice(&segs);
    p1.extend_from_slice(&body);
    let crc = ogg_crc32(&p1);
    p1[22..26].copy_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&p1);

    // Reste du fichier inchangé (après l'ancienne page 1).
    let p1_old_seg_count = usize::from(base[p0_end + 26]);
    let p1_old_body_len: usize =
        base[p0_end + 27..p0_end + 27 + p1_old_seg_count].iter().map(|&s| usize::from(s)).sum();
    let p1_old_end = p0_end + 27 + p1_old_seg_count + p1_old_body_len;
    out.extend_from_slice(&base[p1_old_end..]);
    out
}

fn mp3_strip_id3v2(base: &[u8]) -> &[u8] {
    if base.len() >= 10 && &base[..3] == b"ID3" {
        let size = ((usize::from(base[6]) & 0x7F) << 21)
            | ((usize::from(base[7]) & 0x7F) << 14)
            | ((usize::from(base[8]) & 0x7F) << 7)
            | (usize::from(base[9]) & 0x7F);
        &base[10 + size..]
    } else {
        base
    }
}

fn build_id3v23_txxx(txxx: &[(&str, &str)]) -> Vec<u8> {
    let mut frames = Vec::new();
    for (desc, val) in txxx {
        let mut payload = Vec::new();
        payload.push(0x00); // ISO-8859-1
        payload.extend_from_slice(desc.as_bytes());
        payload.push(0x00);
        payload.extend_from_slice(val.as_bytes());
        frames.extend_from_slice(b"TXXX");
        frames.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        frames.extend_from_slice(&[0x00, 0x00]); // flags
        frames.extend_from_slice(&payload);
    }
    let size = frames.len();
    let synchsafe =
        [((size >> 21) & 0x7F) as u8, ((size >> 14) & 0x7F) as u8, ((size >> 7) & 0x7F) as u8, (size & 0x7F) as u8];
    let mut out = Vec::with_capacity(10 + size);
    out.extend_from_slice(b"ID3");
    out.extend_from_slice(&[3, 0, 0]); // v2.3.0, flags=0
    out.extend_from_slice(&synchsafe);
    out.extend_from_slice(&frames);
    out
}

fn build_id3v1_trailer(title: &str) -> [u8; 128] {
    let mut tag = [0u8; 128];
    tag[0..3].copy_from_slice(b"TAG");
    let bytes = title.as_bytes();
    let n = bytes.len().min(30);
    tag[3..3 + n].copy_from_slice(&bytes[..n]);
    tag[127] = 255; // genre inconnu
    tag
}

fn build_apev2_trailer(items: &[(&str, &str)]) -> Vec<u8> {
    let mut body = Vec::new();
    for (k, v) in items {
        body.extend_from_slice(&(v.len() as u32).to_le_bytes());
        body.extend_from_slice(&0u32.to_le_bytes()); // flags UTF-8
        body.extend_from_slice(k.as_bytes());
        body.push(0x00);
        body.extend_from_slice(v.as_bytes());
    }
    let tag_size = (body.len() + 32) as u32; // inclut le footer
    let item_count = items.len() as u32;
    let mut header = Vec::with_capacity(32);
    header.extend_from_slice(b"APETAGEX");
    header.extend_from_slice(&2000u32.to_le_bytes());
    header.extend_from_slice(&tag_size.to_le_bytes());
    header.extend_from_slice(&item_count.to_le_bytes());
    header.extend_from_slice(&(0xA000_0000u32).to_le_bytes()); // has header + is header
    header.extend_from_slice(&[0u8; 8]);

    let mut footer = Vec::with_capacity(32);
    footer.extend_from_slice(b"APETAGEX");
    footer.extend_from_slice(&2000u32.to_le_bytes());
    footer.extend_from_slice(&tag_size.to_le_bytes());
    footer.extend_from_slice(&item_count.to_le_bytes());
    footer.extend_from_slice(&(0x8000_0000u32).to_le_bytes()); // has header + is footer
    footer.extend_from_slice(&[0u8; 8]);

    let mut out = Vec::with_capacity(64 + body.len());
    out.extend_from_slice(&header);
    out.extend_from_slice(&body);
    out.extend_from_slice(&footer);
    out
}

fn mp4_box(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let size = (8 + payload.len()) as u32;
    let mut out = Vec::with_capacity(size as usize);
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(fourcc);
    out.extend_from_slice(payload);
    out
}

/// Injecte des balises iTunes freeform (`----`) dans `moov/udta/meta/ilst` d'un MP4 où `moov` est en fin de fichier
/// (ou décale `stco` si `moov` précède `mdat`).
fn mp4_with_itunes_tags(base: &[u8], tags: &[(&str, &str)]) -> Vec<u8> {
    let mut ilst_body = Vec::new();
    for (name, val) in tags {
        let mut mean_payload = vec![0u8; 4];
        mean_payload.extend_from_slice(b"com.apple.iTunes");
        let mut name_payload = vec![0u8; 4];
        name_payload.extend_from_slice(name.as_bytes());
        let mut data_payload = vec![0u8, 0, 0, 1, 0, 0, 0, 0]; // type 1 = UTF-8
        data_payload.extend_from_slice(val.as_bytes());

        let mut freeform = Vec::new();
        freeform.extend_from_slice(&mp4_box(b"mean", &mean_payload));
        freeform.extend_from_slice(&mp4_box(b"name", &name_payload));
        freeform.extend_from_slice(&mp4_box(b"data", &data_payload));
        ilst_body.extend_from_slice(&mp4_box(b"----", &freeform));
    }
    let ilst = mp4_box(b"ilst", &ilst_body);
    let mut hdlr_payload = vec![0u8; 4]; // version/flags
    hdlr_payload.extend_from_slice(&[0u8; 4]); // pre_defined
    hdlr_payload.extend_from_slice(b"mdir");
    hdlr_payload.extend_from_slice(b"appl");
    hdlr_payload.extend_from_slice(&[0u8; 12]);
    hdlr_payload.push(0);
    let hdlr = mp4_box(b"hdlr", &hdlr_payload);

    let mut meta_payload = vec![0u8; 4]; // full box version/flags
    meta_payload.extend_from_slice(&hdlr);
    meta_payload.extend_from_slice(&ilst);
    let meta = mp4_box(b"meta", &meta_payload);
    let udta = mp4_box(b"udta", &meta);

    // Localiser les boîtes top-level pour trouver `moov` et vérifier s'il précède `mdat`.
    let mut pos = 0usize;
    let mut moov_range = None;
    let mut mdat_pos = None;
    while pos + 8 <= base.len() {
        let size = u32::from_be_bytes(base[pos..pos + 4].try_into().unwrap()) as usize;
        let fourcc = &base[pos + 4..pos + 8];
        if fourcc == b"moov" {
            moov_range = Some((pos, pos + size));
        } else if fourcc == b"mdat" {
            mdat_pos = Some(pos);
        }
        pos += size;
    }
    let (moov_start, moov_end) = moov_range.expect("boite moov introuvable");
    let moov_before_mdat = mdat_pos.is_some_and(|m| moov_start < m);
    let delta = udta.len() as u32;

    let mut new_moov = base[moov_start..moov_end].to_vec();
    // Si moov précède mdat, décaler chaque entrée de stco dans moov.
    if moov_before_mdat {
        patch_stco_offsets(&mut new_moov, delta);
    }
    new_moov.extend_from_slice(&udta);
    let new_moov_len = new_moov.len() as u32;
    new_moov[0..4].copy_from_slice(&new_moov_len.to_be_bytes());

    let mut out = Vec::with_capacity(base.len() + udta.len());
    out.extend_from_slice(&base[..moov_start]);
    out.extend_from_slice(&new_moov);
    out.extend_from_slice(&base[moov_end..]);
    out
}

fn patch_stco_offsets(buf: &mut [u8], delta: u32) {
    // Recherche simple de l'atome `stco` (taille + "stco" + version/flags + entry_count + u32[]).
    let mut i = 0usize;
    while i + 16 <= buf.len() {
        if &buf[i + 4..i + 8] == b"stco" {
            let box_size = u32::from_be_bytes(buf[i..i + 4].try_into().unwrap()) as usize;
            let count = u32::from_be_bytes(buf[i + 12..i + 16].try_into().unwrap()) as usize;
            if box_size == 16 + count * 4 && i + box_size <= buf.len() {
                for c in 0..count {
                    let off = i + 16 + c * 4;
                    let cur = u32::from_be_bytes(buf[off..off + 4].try_into().unwrap());
                    buf[off..off + 4].copy_from_slice(&(cur + delta).to_be_bytes());
                }
                i += box_size;
                continue;
            }
        }
        i += 1;
    }
}

// --- Helpers EBML / Matroska -------------------------------------------------------------------------

fn ebml_vint_size(len: usize) -> Vec<u8> {
    if len < 0x7F {
        vec![0x80 | (len as u8)]
    } else if len < 0x3FFF {
        vec![0x40 | ((len >> 8) as u8), (len & 0xFF) as u8]
    } else {
        vec![0x20 | ((len >> 16) as u8), ((len >> 8) & 0xFF) as u8, (len & 0xFF) as u8]
    }
}

fn ebml_element(id: &[u8], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(id.len() + 4 + body.len());
    out.extend_from_slice(id);
    out.extend_from_slice(&ebml_vint_size(body.len()));
    out.extend_from_slice(body);
    out
}

fn build_mkv_tag_block(target_type: Option<&str>, track_uid: Option<u64>, simple_tags: &[(&str, &str)]) -> Vec<u8> {
    let mut tag_body = Vec::new();
    if target_type.is_some() || track_uid.is_some() {
        // Targets (0x63C0) -> TargetTypeValue (0x68CA) + TargetType (0x63CA) + TagTrackUID (0x63C5)
        let mut target_elem = Vec::new();
        if let Some(tt) = target_type {
            let ttv: u8 = if tt.eq_ignore_ascii_case("TRACK") || tt.eq_ignore_ascii_case("SONG") { 30 } else { 50 };
            target_elem.extend_from_slice(&ebml_element(&[0x68, 0xCA], &[ttv]));
            target_elem.extend_from_slice(&ebml_element(&[0x63, 0xCA], tt.as_bytes()));
        }
        if let Some(uid) = track_uid {
            target_elem.extend_from_slice(&ebml_element(&[0x63, 0xC5], &uid.to_be_bytes()));
        }
        tag_body.extend_from_slice(&ebml_element(&[0x63, 0xC0], &target_elem));
    }
    for (name, val) in simple_tags {
        // SimpleTag (0x67C8) -> TagName (0x45A3) + TagString (0x4487)
        let mut st = Vec::new();
        st.extend_from_slice(&ebml_element(&[0x45, 0xA3], name.as_bytes()));
        st.extend_from_slice(&ebml_element(&[0x44, 0x87], val.as_bytes()));
        tag_body.extend_from_slice(&ebml_element(&[0x67, 0xC8], &st));
    }
    ebml_element(&[0x73, 0x73], &tag_body)
}

fn build_mkv_tags_element(target_type: Option<&str>, simple_tags: &[(&str, &str)]) -> Vec<u8> {
    let tag = build_mkv_tag_block(target_type, None, simple_tags);
    ebml_element(&[0x12, 0x54, 0xC3, 0x67], &tag)
}

/// Insere un element EBML `Tags` compose de plusieurs blocs `Tag` avant le premier `Cluster`.
fn mkv_with_tag_blocks(base: &[u8], blocks: &[Vec<u8>]) -> Vec<u8> {
    let mut tags_body = Vec::new();
    for b in blocks {
        tags_body.extend_from_slice(b);
    }
    let tags_elem = ebml_element(&[0x12, 0x54, 0xC3, 0x67], &tags_body);
    let cluster_pos = base.windows(4).position(|w| w == [0x1F, 0x43, 0xB6, 0x75]).expect("Cluster MKV introuvable");
    let seg_pos = base.windows(4).position(|w| w == [0x18, 0x53, 0x80, 0x67]).expect("Segment MKV introuvable");
    let size_pos = seg_pos + 4;
    let first = base[size_pos];
    let vint_len = first.leading_zeros() as usize + 1;
    let mask = (1u64 << (7 * vint_len)) - 1;
    let first_mask = if vint_len >= 8 { 0 } else { 0xFFu8 >> vint_len };
    let mut seg_size = u64::from(first & first_mask);
    for &b in &base[size_pos + 1..size_pos + vint_len] {
        seg_size = (seg_size << 8) | u64::from(b);
    }
    let mut out = Vec::with_capacity(base.len() + tags_elem.len());
    out.extend_from_slice(&base[..cluster_pos]);
    out.extend_from_slice(&tags_elem);
    out.extend_from_slice(&base[cluster_pos..]);
    neutralize_mkv_seek_heads(&mut out);
    if seg_size != mask {
        let new_size = seg_size + tags_elem.len() as u64;
        for i in (0..vint_len).rev() {
            let shift = 8 * (vint_len - 1 - i);
            out[size_pos + i] = ((new_size >> shift) & 0xFF) as u8;
        }
        out[size_pos] |= 1u8 << (8 - vint_len);
    }
    out
}

/// Construit un MKA minimal valide a une seule piste audio MP3 (TrackUID = `track_uid`)
/// contenant les trames MP3 `mp3_frames` et les blocs `Tag` fournis.
fn build_single_track_mka(track_uid: u64, mp3_frames: &[&[u8]], tag_blocks: &[Vec<u8>]) -> Vec<u8> {
    let mut ebml_body = Vec::new();
    ebml_body.extend_from_slice(&ebml_element(&[0x42, 0x86], &[1])); // EBMLVersion
    ebml_body.extend_from_slice(&ebml_element(&[0x42, 0xF7], &[1])); // EBMLReadVersion
    ebml_body.extend_from_slice(&ebml_element(&[0x42, 0xF2], &[4])); // EBMLMaxIDLength
    ebml_body.extend_from_slice(&ebml_element(&[0x42, 0xF3], &[8])); // EBMLMaxSizeLength
    ebml_body.extend_from_slice(&ebml_element(&[0x42, 0x82], b"matroska")); // DocType
    ebml_body.extend_from_slice(&ebml_element(&[0x42, 0x87], &[4])); // DocTypeVersion
    ebml_body.extend_from_slice(&ebml_element(&[0x42, 0x85], &[2])); // DocTypeReadVersion
    let ebml = ebml_element(&[0x1A, 0x45, 0xDF, 0xA3], &ebml_body);

    let mut info_body = ebml_element(&[0x2A, 0xD7, 0xB1], &1_000_000u32.to_be_bytes());
    info_body.extend_from_slice(&ebml_element(&[0x4D, 0x80], b"utsushi-test")); // MuxingApp
    info_body.extend_from_slice(&ebml_element(&[0x57, 0x41], b"utsushi-test")); // WritingApp
    let info = ebml_element(&[0x15, 0x49, 0xA9, 0x66], &info_body);

    let mut te = Vec::new();
    te.extend_from_slice(&ebml_element(&[0xD7], &[1])); // TrackNumber = 1
    te.extend_from_slice(&ebml_element(&[0x73, 0xC5], &track_uid.to_be_bytes())); // TrackUID
    te.extend_from_slice(&ebml_element(&[0x83], &[2])); // TrackType = Audio
    te.extend_from_slice(&ebml_element(&[0x86], b"A_MPEG/L3"));
    let mut audio = Vec::new();
    audio.extend_from_slice(&ebml_element(&[0xB5], &48_000.0f32.to_be_bytes()));
    audio.extend_from_slice(&ebml_element(&[0x9F], &[2]));
    te.extend_from_slice(&ebml_element(&[0xE1], &audio));
    let tracks = ebml_element(&[0x16, 0x54, 0xAE, 0x6B], &ebml_element(&[0xAE], &te));

    let mut tags_body = Vec::new();
    for b in tag_blocks {
        tags_body.extend_from_slice(b);
    }
    let tags = ebml_element(&[0x12, 0x54, 0xC3, 0x67], &tags_body);

    let mut cluster_body = ebml_element(&[0xE7], &[0]); // Timestamp = 0
    for (idx, frame) in mp3_frames.iter().enumerate() {
        let mut block = Vec::with_capacity(4 + frame.len());
        block.push(0x81); // TrackNumber = 1 (VINT)
        block.extend_from_slice(&((idx as u16) * 24).to_be_bytes()); // relative timestamp (ms)
        block.push(0x80); // keyframe flag
        block.extend_from_slice(frame);
        cluster_body.extend_from_slice(&ebml_element(&[0xA3], &block));
    }
    let cluster = ebml_element(&[0x1F, 0x43, 0xB6, 0x75], &cluster_body);

    let mut seg_body = Vec::new();
    seg_body.extend_from_slice(&info);
    seg_body.extend_from_slice(&tracks);
    seg_body.extend_from_slice(&tags);
    seg_body.extend_from_slice(&cluster);
    let segment = ebml_element(&[0x18, 0x53, 0x80, 0x67], &seg_body);

    [ebml, segment].concat()
}

/// Remplace tout élément `SeekHead` (0x114D9B74) par un élément `Void` (0xEC) de même longueur totale,
/// afin que l'insertion d'éléments avant `Cluster` ne laisse pas d'offsets périmés dans le SeekHead.
fn neutralize_mkv_seek_heads(buf: &mut [u8]) {
    let mut i = 0usize;
    while i + 5 <= buf.len() {
        if buf[i..i + 4] == [0x11, 0x4D, 0x9B, 0x74] {
            let first = buf[i + 4];
            if first != 0 {
                let vint_len = first.leading_zeros() as usize + 1;
                if i + 4 + vint_len <= buf.len() {
                    let first_mask = if vint_len >= 8 { 0 } else { 0xFFu8 >> vint_len };
                    let mut body_len = u64::from(first & first_mask);
                    for &b in &buf[i + 5..i + 4 + vint_len] {
                        body_len = (body_len << 8) | u64::from(b);
                    }
                    let total_len = 4 + vint_len + body_len as usize;
                    if i + total_len <= buf.len() && total_len >= 5 {
                        // Void (0xEC) + VINT 2 octets (0x4000 | payload_len) si payload < 0x3FFF.
                        let payload_len = total_len - 3;
                        if payload_len < 0x3FFF {
                            buf[i] = 0xEC;
                            buf[i + 1] = 0x40 | ((payload_len >> 8) as u8);
                            buf[i + 2] = (payload_len & 0xFF) as u8;
                            for b in &mut buf[i + 3..i + total_len] {
                                *b = 0;
                            }
                            i += total_len;
                            continue;
                        }
                    }
                }
            }
        }
        i += 1;
    }
}

/// Insère un élément EBML `Tags` juste avant le premier `Cluster` d'un MKV (en mettant à jour la taille du Segment).
fn mkv_with_tags(base: &[u8], target_type: Option<&str>, simple_tags: &[(&str, &str)]) -> Vec<u8> {
    let tags_elem = build_mkv_tags_element(target_type, simple_tags);
    // Trouver le premier Cluster (0x1F 0x43 0xB6 0x75) pour placer Tags avant les données média.
    let cluster_pos = base.windows(4).position(|w| w == [0x1F, 0x43, 0xB6, 0x75]).expect("Cluster MKV introuvable");
    // Trouver l'élément Segment (0x18 0x53 0x80 0x67).
    let seg_pos = base.windows(4).position(|w| w == [0x18, 0x53, 0x80, 0x67]).expect("Segment MKV introuvable");
    let size_pos = seg_pos + 4;
    let first = base[size_pos];
    let vint_len = first.leading_zeros() as usize + 1;
    let mask = (1u64 << (7 * vint_len)) - 1;
    let first_mask = if vint_len >= 8 { 0 } else { 0xFFu8 >> vint_len };
    let mut seg_size = u64::from(first & first_mask);
    for &b in &base[size_pos + 1..size_pos + vint_len] {
        seg_size = (seg_size << 8) | u64::from(b);
    }
    let mut out = Vec::with_capacity(base.len() + tags_elem.len());
    out.extend_from_slice(&base[..cluster_pos]);
    out.extend_from_slice(&tags_elem);
    out.extend_from_slice(&base[cluster_pos..]);
    neutralize_mkv_seek_heads(&mut out);
    // Si la taille du Segment est connue (pas "unknown" = all 1s), l'augmenter de `tags_elem.len()`.
    if seg_size != mask {
        let new_size = seg_size + tags_elem.len() as u64;
        for i in (0..vint_len).rev() {
            let shift = 8 * (vint_len - 1 - i);
            out[size_pos + i] = ((new_size >> shift) & 0xFF) as u8;
        }
        out[size_pos] |= 1u8 << (8 - vint_len);
    }
    out
}

/// Ajoute une seconde piste audio non décodable (Opus) dans l'élément `Tracks` d'un MKV.
fn mkv_with_extra_undecodable_audio_track(base: &[u8]) -> Vec<u8> {
    let mut base = base.to_vec();
    neutralize_mkv_seek_heads(&mut base);
    // Construire un TrackEntry (0xAE) pour TrackNumber=99, TrackUID=99, TrackType=2 (audio),
    // CodecID="A_OPUS", Audio { SamplingFrequency=48000.0, Channels=2 }.
    let mut te = Vec::new();
    te.extend_from_slice(&ebml_element(&[0xD7], &[99])); // TrackNumber
    te.extend_from_slice(&ebml_element(&[0x73, 0xC5], &[99])); // TrackUID
    te.extend_from_slice(&ebml_element(&[0x83], &[2])); // TrackType = Audio
    te.extend_from_slice(&ebml_element(&[0x86], b"A_OPUS")); // CodecID non décodable par Utsushi
    let mut audio = Vec::new();
    audio.extend_from_slice(&ebml_element(&[0xB5], &48000.0f32.to_be_bytes()));
    audio.extend_from_slice(&ebml_element(&[0x9F], &[2]));
    te.extend_from_slice(&ebml_element(&[0xE1], &audio));
    let track_entry = ebml_element(&[0xAE], &te);

    // Trouver `Tracks` (0x16 0x54 0xAE 0x6B) et y insérer `track_entry`, puis ajuster Segment.
    let tracks_pos = base.windows(4).position(|w| w == [0x16, 0x54, 0xAE, 0x6B]).expect("Tracks MKV introuvable");
    let tsize_pos = tracks_pos + 4;
    let tfirst = base[tsize_pos];
    let tvint_len = tfirst.leading_zeros() as usize + 1;
    let tfirst_mask = if tvint_len >= 8 { 0 } else { 0xFFu8 >> tvint_len };
    let mut tsize = u64::from(tfirst & tfirst_mask);
    for &b in &base[tsize_pos + 1..tsize_pos + tvint_len] {
        tsize = (tsize << 8) | u64::from(b);
    }
    let tracks_body_start = tsize_pos + tvint_len;
    let tracks_end = tracks_body_start + tsize as usize;

    let mut new_tracks_body = base[tracks_body_start..tracks_end].to_vec();
    new_tracks_body.extend_from_slice(&track_entry);
    let new_tracks = ebml_element(&[0x16, 0x54, 0xAE, 0x6B], &new_tracks_body);
    let old_tracks_len = tracks_end - tracks_pos;
    let delta = new_tracks.len() as isize - old_tracks_len as isize;

    let mut out = Vec::with_capacity((base.len() as isize + delta) as usize);
    out.extend_from_slice(&base[..tracks_pos]);
    out.extend_from_slice(&new_tracks);
    out.extend_from_slice(&base[tracks_end..]);

    // Ajuster la taille du Segment.
    let seg_pos = out.windows(4).position(|w| w == [0x18, 0x53, 0x80, 0x67]).expect("Segment MKV introuvable");
    let size_pos = seg_pos + 4;
    let first = out[size_pos];
    let vint_len = first.leading_zeros() as usize + 1;
    let mask = (1u64 << (7 * vint_len)) - 1;
    let first_mask = if vint_len >= 8 { 0 } else { 0xFFu8 >> vint_len };
    let mut seg_size = u64::from(first & first_mask);
    for &b in &out[size_pos + 1..size_pos + vint_len] {
        seg_size = (seg_size << 8) | u64::from(b);
    }
    if seg_size != mask {
        let new_size = (seg_size as i64 + delta as i64) as u64;
        for i in (0..vint_len).rev() {
            let shift = 8 * (vint_len - 1 - i);
            out[size_pos + i] = ((new_size >> shift) & 0xFF) as u8;
        }
        out[size_pos] |= 1u8 << (8 - vint_len);
    }
    out
}

// --- 1. Tests unitaires purs de l'analyseur ----------------------------------------------------------

#[test]
fn analyseur_pur_replaygain_et_reference_valide_ou_invalide() {
    // Défaut -18 LUFS : gain -6.50 dB -> -11.5 LUFS, peak 0.5 -> -6.02 dBTP.
    let m = parse_loudness_from_raw_entries([
        ("REPLAYGAIN_TRACK_GAIN", "-6.50 dB", false),
        ("REPLAYGAIN_TRACK_PEAK", "0.5", false),
    ])
    .expect("balise valide");
    assert!((m.integrated_lufs - (-11.5)).abs() < 1e-3);
    assert!((m.true_peak_dbtp - (-6.0206)).abs() < 1e-2);

    // Référence explicite en LUFS (-23.0 LUFS) et en dB SPL (89.0 dB == -18.0 LUFS, 83.0 dB SPL == -24.0 LUFS).
    let m_lufs = parse_loudness_from_raw_entries([
        ("REPLAYGAIN_TRACK_GAIN", "-5.0 dB", false),
        ("REPLAYGAIN_TRACK_PEAK", "0.8", false),
        ("REPLAYGAIN_REFERENCE_LOUDNESS", "-23.0 LUFS", false),
    ])
    .expect("ref LUFS valide");
    assert!((m_lufs.integrated_lufs - (-18.0)).abs() < 1e-3);

    let m_spl = parse_loudness_from_raw_entries([
        ("REPLAYGAIN_TRACK_GAIN", "-4.0 dB", false),
        ("REPLAYGAIN_TRACK_PEAK", "0.8", false),
        ("REPLAYGAIN_REFERENCE_LOUDNESS", "83.0 dB SPL", false),
    ])
    .expect("ref SPL valide");
    assert!((m_spl.integrated_lufs - (-20.0)).abs() < 1e-3);

    // Référence présente mais INVALIDE -> balise ReplayGain IGNOREE (PAS de repli sur -18.0 !).
    for bad_ref in ["-50.0 LUFS", "-5.0 LUFS", "60.0 dB", "105.0 dB", "NaN", "inf", "invalide", "-18.0 dB"] {
        assert!(
            parse_loudness_from_raw_entries([
                ("REPLAYGAIN_TRACK_GAIN", "-6.0 dB", false),
                ("REPLAYGAIN_TRACK_PEAK", "0.8", false),
                ("REPLAYGAIN_REFERENCE_LOUDNESS", bad_ref, false),
            ])
            .is_none(),
            "ref invalide acceptee : {bad_ref}"
        );
    }
}

#[test]
fn analyseur_pur_r128_priorite_et_regle_sans_crete() {
    // R128_TRACK_GAIN = -2560 (-10 dB -> -13.0 LUFS >= -16.0) -> accepte avec 0.0 dBTP.
    let m = parse_loudness_from_raw_entries([("R128_TRACK_GAIN", "-2560", false)]).expect("R128 -2560");
    assert!((m.integrated_lufs - (-13.0)).abs() < 1e-3);
    assert_eq!(m.true_peak_dbtp, 0.0);

    // R128_TRACK_GAIN = +1280 (+5 dB -> -28.0 LUFS < -16.0) -> rejete (declenche ebur128).
    assert!(parse_loudness_from_raw_entries([("R128_TRACK_GAIN", "+1280", false)]).is_none());

    // Priorite R128 > ReplayGain.
    let m_prio = parse_loudness_from_raw_entries([
        ("REPLAYGAIN_TRACK_GAIN", "+4.0 dB", false),
        ("REPLAYGAIN_TRACK_PEAK", "0.5", false),
        ("R128_TRACK_GAIN", "-2560", false),
    ])
    .expect("priorite R128");
    assert!((m_prio.integrated_lufs - (-13.0)).abs() < 1e-3);

    // ReplayGain sans crete : >= -16 LUFS accepte avec 0.0 dBTP ; < -16 LUFS rejete.
    let m_no_peak_ok =
        parse_loudness_from_raw_entries([("REPLAYGAIN_TRACK_GAIN", "-4.0 dB", false)]).expect("-14 LUFS sans crete");
    assert!((m_no_peak_ok.integrated_lufs - (-14.0)).abs() < 1e-3);
    assert_eq!(m_no_peak_ok.true_peak_dbtp, 0.0);

    assert!(parse_loudness_from_raw_entries([("REPLAYGAIN_TRACK_GAIN", "+2.0 dB", false)]).is_none());
}

#[test]
fn analyseur_pur_doublons_bornes_longueur_album_et_per_track() {
    // Doublons identiques (<= 0.05 dB) -> accepte.
    assert!(
        parse_loudness_from_raw_entries([
            ("REPLAYGAIN_TRACK_GAIN", "-6.00 dB", false),
            ("REPLAYGAIN_TRACK_GAIN", "-6.04 dB", false),
            ("REPLAYGAIN_TRACK_PEAK", "0.80", false),
        ])
        .is_some()
    );
    // Doublons contradictoires (> 0.05 dB) -> rejete.
    assert!(
        parse_loudness_from_raw_entries([
            ("REPLAYGAIN_TRACK_GAIN", "-6.00 dB", false),
            ("REPLAYGAIN_TRACK_GAIN", "-6.10 dB", false),
            ("REPLAYGAIN_TRACK_PEAK", "0.80", false),
        ])
        .is_none()
    );
    // Doublon contradictoire de peak (> 0.05 dB) -> rejete.
    assert!(
        parse_loudness_from_raw_entries([
            ("REPLAYGAIN_TRACK_GAIN", "-6.00 dB", false),
            ("REPLAYGAIN_TRACK_PEAK", "0.50", false),
            ("REPLAYGAIN_TRACK_PEAK", "0.80", false),
        ])
        .is_none()
    );

    // Valeur > 64 octets -> ignoree/rejetee.
    let too_long = format!("{} -6.0 dB", " ".repeat(MAX_TAG_VALUE_BYTES));
    assert!(parse_loudness_from_raw_entries([("REPLAYGAIN_TRACK_GAIN", too_long.as_str(), false)]).is_none());

    // NaN / Inf / hors bornes / peak <= 0 / peak > 10 -> rejete.
    for bad in ["NaN", "inf", "-inf", "+35.0 dB", "-35.0 dB", "abc"] {
        assert!(
            parse_loudness_from_raw_entries([
                ("REPLAYGAIN_TRACK_GAIN", bad, false),
                ("REPLAYGAIN_TRACK_PEAK", "0.8", false),
            ])
            .is_none()
        );
    }
    for bad_peak in ["0.0", "-0.5", "10.1", "NaN", "inf"] {
        assert!(
            parse_loudness_from_raw_entries([
                ("REPLAYGAIN_TRACK_GAIN", "-6.0 dB", false),
                ("REPLAYGAIN_TRACK_PEAK", bad_peak, false),
            ])
            .is_none(),
            "peak invalide accepte : {bad_peak}"
        );
    }

    // REPLAYGAIN_GAIN seul : accepte sous TRACK@, SONG@ ou per_track ; refuse sous ALBUM@ ou media ambigu.
    assert!(parse_loudness_from_raw_entries([("TRACK@REPLAYGAIN_GAIN", "-4.0 dB", false)]).is_some());
    assert!(parse_loudness_from_raw_entries([("SONG@REPLAYGAIN_GAIN", "-4.0 dB", false)]).is_some());
    assert!(parse_loudness_from_raw_entries([("REPLAYGAIN_GAIN", "-4.0 dB", true)]).is_some());
    assert!(parse_loudness_from_raw_entries([("ALBUM@REPLAYGAIN_GAIN", "-4.0 dB", false)]).is_none());
    assert!(parse_loudness_from_raw_entries([("REPLAYGAIN_GAIN", "-4.0 dB", false)]).is_none());
    assert!(parse_loudness_from_raw_entries([("REPLAYGAIN_ALBUM_GAIN", "-4.0 dB", false)]).is_none());
}

#[test]
fn has_single_audio_track_couvre_audio_video_multipiste_et_doute() {
    let mut a1 = Track::new(1);
    a1.with_codec_params(CodecParameters::Audio(AudioCodecParameters::new()));
    let mut a2 = Track::new(2);
    a2.with_codec_params(CodecParameters::Audio(AudioCodecParameters::new()));
    let mut v1 = Track::new(3);
    v1.with_codec_params(CodecParameters::Video(VideoCodecParameters {
        codec: symphonia::core::codecs::video::well_known::CODEC_ID_H264,
        profile: None,
        level: None,
        width: Some(1920),
        height: Some(1080),
        extra_data: Vec::new(),
    }));
    let unknown = Track::new(4); // codec_params = None -> doute

    assert!(has_single_audio_track(&[a1.clone()]));
    assert!(has_single_audio_track(&[v1.clone(), a1.clone()]));
    assert!(!has_single_audio_track(&[a1.clone(), a2]));
    assert!(!has_single_audio_track(&[a1, unknown]));
    assert!(!has_single_audio_track(&[v1]));
}

// --- 2. Tests d'intégration sur vrais conteneurs (preuve Tags vs EbuR128) ----------------------------

#[test]
fn flac_balises_valides_r128_sans_crete_et_replis() {
    let base = fixture("ZZ-TEST-s2-sine.flac");

    // 1. REPLAYGAIN_TRACK_GAIN + PEAK -> Tags (pas d'analyse ebur128).
    let flac_rg = flac_with_comments_and_picture(
        &base,
        &[("REPLAYGAIN_TRACK_GAIN", "-7.50 dB"), ("REPLAYGAIN_TRACK_PEAK", "0.50")],
        0,
    );
    let mut s = AudioDecoderSession::open_bytes(flac_rg, Some("flac")).expect("open flac rg");
    let (m, src) = measure_session_with_source(&mut s).expect("measure").expect("some");
    assert_eq!(src, MeasureSource::Tags);
    assert!((m.integrated_lufs - (-10.5)).abs() < 1e-3);
    assert!((m.true_peak_dbtp - (-6.0206)).abs() < 1e-2);

    // 2. REPLAYGAIN_REFERENCE_LOUDNESS valide (-23 LUFS) vs invalide (repli ebur128, pas -18).
    let flac_ref_ok = flac_with_comments_and_picture(
        &base,
        &[
            ("REPLAYGAIN_TRACK_GAIN", "-5.0 dB"),
            ("REPLAYGAIN_TRACK_PEAK", "0.8"),
            ("REPLAYGAIN_REFERENCE_LOUDNESS", "-23.0 LUFS"),
        ],
        0,
    );
    let mut s = AudioDecoderSession::open_bytes(flac_ref_ok, Some("flac")).expect("open flac ref ok");
    let (m, src) = measure_session_with_source(&mut s).expect("measure").expect("some");
    assert_eq!(src, MeasureSource::Tags);
    assert!((m.integrated_lufs - (-18.0)).abs() < 1e-3);

    let flac_ref_bad = flac_with_comments_and_picture(
        &base,
        &[
            ("REPLAYGAIN_TRACK_GAIN", "-5.0 dB"),
            ("REPLAYGAIN_TRACK_PEAK", "0.8"),
            ("REPLAYGAIN_REFERENCE_LOUDNESS", "invalide"),
        ],
        0,
    );
    let mut s = AudioDecoderSession::open_bytes(flac_ref_bad, Some("flac")).expect("open flac ref bad");
    let res = measure_session_with_source(&mut s).expect("measure");
    assert!(!matches!(res, Some((_, MeasureSource::Tags))), "ref invalide doit declencher ebur128");

    // 3. R128_TRACK_GAIN = -2560 (Tags, -13 LUFS, 0 dBTP) vs +1280 (EbuR128).
    let flac_r128_ok = flac_with_comments_and_picture(&base, &[("R128_TRACK_GAIN", "-2560")], 0);
    let mut s = AudioDecoderSession::open_bytes(flac_r128_ok, Some("flac")).expect("open flac r128 ok");
    let (m, src) = measure_session_with_source(&mut s).expect("measure").expect("some");
    assert_eq!(src, MeasureSource::Tags);
    assert!((m.integrated_lufs - (-13.0)).abs() < 1e-3);
    assert_eq!(m.true_peak_dbtp, 0.0);

    let flac_r128_low = flac_with_comments_and_picture(&base, &[("R128_TRACK_GAIN", "+1280")], 0);
    let mut s = AudioDecoderSession::open_bytes(flac_r128_low, Some("flac")).expect("open flac r128 low");
    let res = measure_session_with_source(&mut s).expect("measure");
    assert!(!matches!(res, Some((_, MeasureSource::Tags))));

    // 4. Doublon contradictoire -> EbuR128 ; ALBUM seul -> EbuR128.
    let flac_dup = flac_with_comments_and_picture(
        &base,
        &[("REPLAYGAIN_TRACK_GAIN", "-6.0 dB"), ("REPLAYGAIN_TRACK_GAIN", "-6.2 dB"), ("REPLAYGAIN_TRACK_PEAK", "0.8")],
        0,
    );
    let mut s = AudioDecoderSession::open_bytes(flac_dup, Some("flac")).expect("open flac dup");
    let res = measure_session_with_source(&mut s).expect("measure");
    assert!(!matches!(res, Some((_, MeasureSource::Tags))));

    let flac_album = flac_with_comments_and_picture(
        &base,
        &[("REPLAYGAIN_ALBUM_GAIN", "-6.0 dB"), ("REPLAYGAIN_ALBUM_PEAK", "0.8")],
        0,
    );
    let mut s = AudioDecoderSession::open_bytes(flac_album, Some("flac")).expect("open flac album");
    let res = measure_session_with_source(&mut s).expect("measure");
    assert!(!matches!(res, Some((_, MeasureSource::Tags))));
}

#[test]
fn ogg_vorbis_balises_replaygain_et_r128() {
    let base = fixture("ZZ-TEST-s2-sine.ogg");

    let ogg_rg =
        ogg_vorbis_with_comments(&base, &[("REPLAYGAIN_TRACK_GAIN", "-5.00 dB"), ("REPLAYGAIN_TRACK_PEAK", "0.75")]);
    let mut s = AudioDecoderSession::open_bytes(ogg_rg, Some("ogg")).expect("open ogg rg");
    let (m, src) = measure_session_with_source(&mut s).expect("measure").expect("some");
    assert_eq!(src, MeasureSource::Tags);
    assert!((m.integrated_lufs - (-13.0)).abs() < 1e-3);

    let ogg_r128_ok = ogg_vorbis_with_comments(&base, &[("R128_TRACK_GAIN", "-2560")]);
    let mut s = AudioDecoderSession::open_bytes(ogg_r128_ok, Some("ogg")).expect("open ogg r128");
    let (m, src) = measure_session_with_source(&mut s).expect("measure").expect("some");
    assert_eq!(src, MeasureSource::Tags);
    assert!((m.integrated_lufs - (-13.0)).abs() < 1e-3);
    assert_eq!(m.true_peak_dbtp, 0.0);

    let ogg_r128_low = ogg_vorbis_with_comments(&base, &[("R128_TRACK_GAIN", "+1280")]);
    let mut s = AudioDecoderSession::open_bytes(ogg_r128_low, Some("ogg")).expect("open ogg r128 low");
    let res = measure_session_with_source(&mut s).expect("measure");
    assert!(!matches!(res, Some((_, MeasureSource::Tags))));
}

#[test]
fn mp3_id3v2_plus_id3v1_apev2_inter_revisions_et_txxx_r128_ignore() {
    // Fixture CBR 32 kbps (~1,5 s) : assez longue pour produire une mesure ebur128 effective en cas de rejet.
    let raw_mp3 = mp3_strip_id3v2(&fixture("ZZ-TEST-f6b1-32k.mp3")).to_vec();

    // Test obligatoire : MP3 avec ID3v2 portant la balise ET ID3v1 en fin de fichier (2 révisions).
    let mut mp3_v2_v1 = build_id3v23_txxx(&[("REPLAYGAIN_TRACK_GAIN", "-6.00 dB"), ("REPLAYGAIN_TRACK_PEAK", "0.80")]);
    mp3_v2_v1.extend_from_slice(&raw_mp3);
    mp3_v2_v1.extend_from_slice(&build_id3v1_trailer("ZZ-TEST"));
    let mut s = AudioDecoderSession::open_bytes_for_measure(mp3_v2_v1, Some("mp3")).expect("open mp3 v2+v1");
    let (m, src) = measure_session_with_source(&mut s).expect("measure").expect("some");
    assert_eq!(src, MeasureSource::Tags, "ID3v2 doit etre lu meme avec ID3v1 en fin de fichier");
    assert!((m.integrated_lufs - (-12.0)).abs() < 1e-3);

    // APEv2 avec REPLAYGAIN_REFERENCE_LOUDNESS en brut (non converti par Symphonia ape.rs).
    let mut mp3_ape = raw_mp3.clone();
    mp3_ape.extend_from_slice(&build_apev2_trailer(&[
        ("REPLAYGAIN_TRACK_GAIN", "-4.00 dB"),
        ("REPLAYGAIN_TRACK_PEAK", "0.50"),
        ("replaygain_reference_loudness", "-23.0 LUFS"),
    ]));
    let mut s = AudioDecoderSession::open_bytes_for_measure(mp3_ape, Some("mp3")).expect("open mp3 ape");
    let (m, src) = measure_session_with_source(&mut s).expect("measure").expect("some");
    assert_eq!(src, MeasureSource::Tags);
    assert!((m.integrated_lufs - (-19.0)).abs() < 1e-3);

    // Doublon identique inter-revisions (ID3v2 + APEv2 <= 0.05 dB) -> Tags.
    let mut mp3_same = build_id3v23_txxx(&[("REPLAYGAIN_TRACK_GAIN", "-6.00 dB"), ("REPLAYGAIN_TRACK_PEAK", "0.80")]);
    mp3_same.extend_from_slice(&raw_mp3);
    mp3_same.extend_from_slice(&build_apev2_trailer(&[
        ("REPLAYGAIN_TRACK_GAIN", "-6.03 dB"),
        ("REPLAYGAIN_TRACK_PEAK", "0.80"),
    ]));
    let mut s = AudioDecoderSession::open_bytes_for_measure(mp3_same, Some("mp3")).expect("open mp3 same");
    let (m, src) = measure_session_with_source(&mut s).expect("measure").expect("some");
    assert_eq!(src, MeasureSource::Tags);
    assert!((m.integrated_lufs - (-12.0)).abs() < 0.06);

    // Doublon contradictoire inter-revisions (ID3v2 vs APEv2) -> EbuR128.
    let mut mp3_conflict =
        build_id3v23_txxx(&[("REPLAYGAIN_TRACK_GAIN", "-6.00 dB"), ("REPLAYGAIN_TRACK_PEAK", "0.80")]);
    mp3_conflict.extend_from_slice(&raw_mp3);
    mp3_conflict.extend_from_slice(&build_apev2_trailer(&[
        ("REPLAYGAIN_TRACK_GAIN", "-7.00 dB"),
        ("REPLAYGAIN_TRACK_PEAK", "0.80"),
    ]));
    let mut s = AudioDecoderSession::open_bytes_for_measure(mp3_conflict, Some("mp3")).expect("open mp3 conflict");
    let res = measure_session_with_source(&mut s).expect("measure");
    assert!(
        matches!(res, Some((_, MeasureSource::EbuR128))),
        "doublon contradictoire entre revisions -> ebur128 effectif : {res:?}"
    );

    // R128_TRACK_GAIN en TXXX ID3v2 doit etre ignore -> EbuR128.
    let mut mp3_txxx_r128 = build_id3v23_txxx(&[("R128_TRACK_GAIN", "-2560")]);
    mp3_txxx_r128.extend_from_slice(&raw_mp3);
    let mut s = AudioDecoderSession::open_bytes_for_measure(mp3_txxx_r128, Some("mp3")).expect("open mp3 txxx r128");
    let res = measure_session_with_source(&mut s).expect("measure");
    assert!(
        matches!(res, Some((_, MeasureSource::EbuR128))),
        "R128_TRACK_GAIN en TXXX doit etre ignore -> ebur128 effectif : {res:?}"
    );
}

#[test]
fn r128_invalide_ou_contradictoire_ne_retombe_pas_sur_replaygain() {
    // R128_TRACK_GAIN invalide en presence d'un REPLAYGAIN_TRACK_GAIN valide -> None (ebur128).
    let res = parse_loudness_from_raw_entries([
        ("R128_TRACK_GAIN", "pas-un-entier", false),
        ("REPLAYGAIN_TRACK_GAIN", "-6.0 dB", false),
        ("REPLAYGAIN_TRACK_PEAK", "0.8", false),
    ]);
    assert!(res.is_none(), "R128_TRACK_GAIN invalide ne doit pas retomber sur ReplayGain");

    // Deux R128_TRACK_GAIN contradictoires en presence d'un REPLAYGAIN_TRACK_GAIN valide -> None (ebur128).
    let res = parse_loudness_from_raw_entries([
        ("R128_TRACK_GAIN", "-2560", false),
        ("R128_TRACK_GAIN", "-2048", false),
        ("REPLAYGAIN_TRACK_GAIN", "-6.0 dB", false),
        ("REPLAYGAIN_TRACK_PEAK", "0.8", false),
    ]);
    assert!(res.is_none(), "R128_TRACK_GAIN contradictoire ne doit pas retomber sur ReplayGain");
}

#[test]
fn mp3_id3v2_en_tete_etendu_invalide_lu_en_lecture_et_mesure_par_ebur128() {
    // Fixture CBR 32 kbps (~1,5 s) : assez longue pour produire une mesure ebur128 effective.
    let base = fixture("ZZ-TEST-f6b1-32k.mp3");
    let raw_mp3 = mp3_strip_id3v2(&base);
    // ID3v2.3 avec drapeau en-tete etendu (0x40) et taille etendue invalide (1 octet -> erreur Symphonia id3v2).
    let mut bad_id3 = Vec::with_capacity(20 + raw_mp3.len());
    bad_id3.extend_from_slice(b"ID3");
    bad_id3.extend_from_slice(&[3, 0, 0x40]); // v2.3.0, flag extended header
    bad_id3.extend_from_slice(&[0, 0, 0, 10]); // taille synchsafe = 10
    bad_id3.extend_from_slice(&[0, 0, 0, 1]); // extended header size = 1 (invalide, doit etre 6 ou 10)
    bad_id3.extend_from_slice(&[0; 6]);
    bad_id3.extend_from_slice(raw_mp3);

    // 1. En lecture (sonde sans metadonnees) : l'ID3v2 abime est saute comme bruit et le MP3 est decode.
    let mut playback = AudioDecoderSession::open_bytes(bad_id3.clone(), Some("mp3"))
        .expect("un MP3 a ID3v2 abime doit rester lisible en lecture");
    let mut block = Vec::new();
    let got = playback.next_block(&mut block).expect("decodage premier bloc MP3");
    assert!(got.is_some() && !block.is_empty(), "le MP3 a ID3v2 abime doit produire du PCM");

    // 2. En mesure (sonde avec balises, repli sur sonde de lecture) : pas d'erreur, mesure par ebur128.
    let path = std::env::temp_dir().join(format!("ZZ-TEST-bad-id3v2-ext-{}.mp3", std::process::id()));
    std::fs::write(&path, &bad_id3).expect("ecriture fichier temporaire");
    let file = std::fs::File::open(&path).expect("ouverture fichier temporaire");
    let mut session =
        AudioDecoderSession::open_track_for_measure(file, None).expect("reouverture de mesure apres ID3v2 abime");
    let measured = measure_session_with_source(&mut session);
    let _ = std::fs::remove_file(&path);
    assert!(
        matches!(measured, Ok(Some((_, MeasureSource::EbuR128)))),
        "la mesure d'un MP3 a ID3v2 abime doit se replier sur ebur128 : {measured:?}"
    );
}

#[test]
fn session_lecture_nexpose_aucune_balise_id3_ni_ape() {
    let base = fixture("ZZ-TEST-f6b1-32k.mp3");
    let raw_mp3 = mp3_strip_id3v2(&base);

    let mut mp3_id3 = build_id3v23_txxx(&[("REPLAYGAIN_TRACK_GAIN", "-6.00 dB"), ("REPLAYGAIN_TRACK_PEAK", "0.80")]);
    mp3_id3.extend_from_slice(raw_mp3);
    let mut s = AudioDecoderSession::open_bytes(mp3_id3, Some("mp3")).expect("open lecture id3");
    let (_, src) = measure_session_with_source(&mut s).expect("measure").expect("some");
    assert_eq!(src, MeasureSource::EbuR128, "une session de lecture ne doit pas exposer ID3v2");

    let mut mp3_ape = raw_mp3.to_vec();
    mp3_ape.extend_from_slice(&build_apev2_trailer(&[
        ("REPLAYGAIN_TRACK_GAIN", "-4.00 dB"),
        ("REPLAYGAIN_TRACK_PEAK", "0.50"),
    ]));
    let mut s = AudioDecoderSession::open_bytes(mp3_ape, Some("mp3")).expect("open lecture ape");
    let (_, src) = measure_session_with_source(&mut s).expect("measure").expect("some");
    assert_eq!(src, MeasureSource::EbuR128, "une session de lecture ne doit pas exposer APEv2");
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn mp4_itunes_balises_replaygain() {
    let base = fixture("ZZ-TEST-s2-sine-aac.mp4");
    let mp4_rg =
        mp4_with_itunes_tags(&base, &[("REPLAYGAIN_TRACK_GAIN", "-4.50 dB"), ("REPLAYGAIN_TRACK_PEAK", "0.60")]);
    let mut s = AudioDecoderSession::open_bytes(mp4_rg, Some("mp4")).expect("open mp4 rg");
    let (m, src) = measure_session_with_source(&mut s).expect("measure").expect("some");
    assert_eq!(src, MeasureSource::Tags);
    assert!((m.integrated_lufs - (-13.5)).abs() < 1e-3);
}

#[test]
fn mkv_balises_track_brut_album_et_multipiste() {
    let base_single = fixture("ZZ-TEST-son-court.mkv");

    // 1. MKV 1 piste audio avec REPLAYGAIN_TRACK_GAIN / PEAK / REFERENCE_LOUDNESS (brut Matroska).
    let mkv_raw = mkv_with_tags(
        &base_single,
        None,
        &[
            ("REPLAYGAIN_TRACK_GAIN", "-5.0 dB"),
            ("REPLAYGAIN_TRACK_PEAK", "0.70"),
            ("REPLAYGAIN_REFERENCE_LOUDNESS", "-20.0 LUFS"),
        ],
    );
    let mut s = AudioDecoderSession::open_bytes(mkv_raw, Some("mkv")).expect("open mkv raw");
    let (m, src) = measure_session_with_source(&mut s).expect("measure").expect("some");
    assert_eq!(src, MeasureSource::Tags);
    assert!((m.integrated_lufs - (-15.0)).abs() < 1e-3);

    // 2. MKV 1 piste audio avec TargetType=TRACK + REPLAYGAIN_GAIN / REPLAYGAIN_PEAK -> Tags.
    let mkv_track =
        mkv_with_tags(&base_single, Some("TRACK"), &[("REPLAYGAIN_GAIN", "-3.0 dB"), ("REPLAYGAIN_PEAK", "0.90")]);
    let mut s = AudioDecoderSession::open_bytes(mkv_track, Some("mkv")).expect("open mkv track");
    let (m, src) = measure_session_with_source(&mut s).expect("measure").expect("some");
    assert_eq!(src, MeasureSource::Tags);
    assert!((m.integrated_lufs - (-15.0)).abs() < 1e-3);

    // 3. MKV 1 piste audio avec TargetType=ALBUM + REPLAYGAIN_GAIN seul -> EbuR128.
    let mkv_album =
        mkv_with_tags(&base_single, Some("ALBUM"), &[("REPLAYGAIN_GAIN", "-3.0 dB"), ("REPLAYGAIN_PEAK", "0.90")]);
    let mut s = AudioDecoderSession::open_bytes(mkv_album, Some("mkv")).expect("open mkv album");
    let (_m, src) = measure_session_with_source(&mut s).expect("measure").expect("some");
    assert_eq!(src, MeasureSource::EbuR128);

    // 4. MKV 2 pistes audio décodables + balise -> EbuR128.
    let base_bi = fixture("ZZ-TEST-lotpiste-bipiste.mkv");
    let mkv_bi =
        mkv_with_tags(&base_bi, None, &[("REPLAYGAIN_TRACK_GAIN", "-5.0 dB"), ("REPLAYGAIN_TRACK_PEAK", "0.70")]);
    let mut s = AudioDecoderSession::open_bytes(mkv_bi, Some("mkv")).expect("open mkv bipiste");
    let (_m, src) = measure_session_with_source(&mut s).expect("measure").expect("some");
    assert_eq!(src, MeasureSource::EbuR128, "2 pistes audio -> jamais de balises");

    // 5. MKV 1 piste audio décodable + 1 piste audio NON décodable (Opus) + balise -> EbuR128.
    let mkv_undecodable_2nd = mkv_with_tags(
        &mkv_with_extra_undecodable_audio_track(&base_single),
        None,
        &[("REPLAYGAIN_TRACK_GAIN", "-5.0 dB"), ("REPLAYGAIN_TRACK_PEAK", "0.70")],
    );
    let mut s = AudioDecoderSession::open_bytes(mkv_undecodable_2nd, Some("mkv")).expect("open mkv 2nd opus");
    let (_m, src) = measure_session_with_source(&mut s).expect("measure").expect("some");
    assert_eq!(src, MeasureSource::EbuR128, "piste audio non decodable compte -> jamais de balises");
}

// Dans ZZ-TEST-son-court.mkv : piste 1 video (UID 0x0e343a267b4aa58d), piste 2 audio (UID 0x53ac47180ebe5098).
const MKV_VIDEO_UID: u64 = 0x0e34_3a26_7b4a_a58d;
const MKV_AUDIO_UID: u64 = 0x53ac_4718_0ebe_5098;

#[test]
fn mkv_per_track_balise_visant_video_est_ignoree() {
    let base_av = fixture("ZZ-TEST-son-court.mkv");
    let mkv_video_tag = mkv_with_tag_blocks(
        &base_av,
        &[build_mkv_tag_block(
            Some("TRACK"),
            Some(MKV_VIDEO_UID),
            &[("REPLAYGAIN_TRACK_GAIN", "-5.0 dB"), ("REPLAYGAIN_TRACK_PEAK", "0.70")],
        )],
    );
    let mut s = AudioDecoderSession::open_bytes(mkv_video_tag, Some("mkv")).expect("open mkv video tag");
    let (_m, src) = measure_session_with_source(&mut s).expect("measure").expect("some");
    assert_eq!(src, MeasureSource::EbuR128, "balise per_track visant la video ne doit jamais etre utilisee");
}

#[test]
fn mkv_per_track_balise_visant_audio_force_analyse() {
    let base_av = fixture("ZZ-TEST-son-court.mkv");
    let mkv_audio_tag = mkv_with_tag_blocks(
        &base_av,
        &[build_mkv_tag_block(
            Some("TRACK"),
            Some(MKV_AUDIO_UID),
            &[("REPLAYGAIN_TRACK_GAIN", "-5.0 dB"), ("REPLAYGAIN_TRACK_PEAK", "0.70")],
        )],
    );
    let mut s = AudioDecoderSession::open_bytes(mkv_audio_tag, Some("mkv")).expect("open mkv audio tag");
    let (_m, src) = measure_session_with_source(&mut s).expect("measure").expect("some");
    assert_eq!(src, MeasureSource::EbuR128, "balise per_track sur fichier multi-pistes -> analyse");
}

#[test]
fn mkv_media_valide_plus_per_track_volume_force_analyse() {
    let base_av = fixture("ZZ-TEST-son-court.mkv");
    let mkv_media_plus_pt_vol = mkv_with_tag_blocks(
        &base_av,
        &[
            build_mkv_tag_block(Some("TRACK"), None, &[("REPLAYGAIN_GAIN", "-3.0 dB"), ("REPLAYGAIN_PEAK", "0.90")]),
            build_mkv_tag_block(Some("TRACK"), Some(MKV_VIDEO_UID), &[("REPLAYGAIN_TRACK_GAIN", "-3.0 dB")]),
        ],
    );
    let mut s = AudioDecoderSession::open_bytes(mkv_media_plus_pt_vol, Some("mkv")).expect("open mkv media+pt vol");
    let (_m, src) = measure_session_with_source(&mut s).expect("measure").expect("some");
    assert_eq!(src, MeasureSource::EbuR128, "balise volume per_track sur multi-pistes rejette meme un media valide");
}

#[test]
fn mkv_media_valide_plus_per_track_bps_utilise_media() {
    let base_av = fixture("ZZ-TEST-son-court.mkv");
    let mkv_media_plus_pt_bps = mkv_with_tag_blocks(
        &base_av,
        &[
            build_mkv_tag_block(Some("TRACK"), None, &[("REPLAYGAIN_GAIN", "-3.0 dB"), ("REPLAYGAIN_PEAK", "0.90")]),
            build_mkv_tag_block(None, Some(MKV_VIDEO_UID), &[("BPS", "128000")]),
        ],
    );
    let mut s = AudioDecoderSession::open_bytes(mkv_media_plus_pt_bps, Some("mkv")).expect("open mkv media+bps");
    let (m, src) = measure_session_with_source(&mut s).expect("measure").expect("some");
    assert_eq!(src, MeasureSource::Tags, "per_track sans volume (BPS) ne doit pas rejeter un media valide");
    assert!((m.integrated_lufs - (-15.0)).abs() < 1e-3);
}

#[test]
fn mka_une_seule_piste_per_track_visant_uid_est_utilisee() {
    // 8 trames MP3 CBR 32 kbps 48 kHz mono (96 octets chacune) de ZZ-TEST-f6b1-32k.mp3.
    let base_mp3 = fixture("ZZ-TEST-f6b1-32k.mp3");
    let raw_mp3 = mp3_strip_id3v2(&base_mp3);
    let frames: Vec<&[u8]> = (0..8).map(|i| &raw_mp3[i * 96..(i + 1) * 96]).collect();
    let mka_with_uid = build_single_track_mka(
        MKV_AUDIO_UID,
        &frames,
        &[build_mkv_tag_block(
            Some("TRACK"),
            Some(MKV_AUDIO_UID),
            &[("REPLAYGAIN_GAIN", "-5.0 dB"), ("REPLAYGAIN_PEAK", "0.70")],
        )],
    );
    let mut s = AudioDecoderSession::open_bytes(mka_with_uid, Some("mka")).expect("open mka mono-piste");
    let (m, src) = measure_session_with_source(&mut s).expect("measure").expect("some");
    assert_eq!(src, MeasureSource::Tags, "MKA mono-piste avec TagTrackUID doit utiliser la balise");
    assert!((m.integrated_lufs - (-13.0)).abs() < 1e-3);
}

#[cfg(windows)]
mod confined_giant_cover {
    use super::*;
    use std::fs::{self, File};
    use std::io::Write;
    use std::sync::OnceLock;
    use std::time::Duration;
    use utsushi_audio::measure_file_confined;
    use utsushi_process::{AppContainerProfile, Supervisor, ensure_appcontainer_profile, profile_ac_dir};

    fn supervisor() -> &'static Supervisor {
        static SUP: OnceLock<Supervisor> = OnceLock::new();
        SUP.get_or_init(|| Supervisor::new().expect("Supervisor"))
    }

    struct StagedAudioExe(PathBuf);

    impl StagedAudioExe {
        fn stage(tag: &str) -> Self {
            let exe_src = PathBuf::from(env!("CARGO_BIN_EXE_utsushi-audio"));
            ensure_appcontainer_profile(&AppContainerProfile::AUDIO).expect("profil AppContainer");
            let ac_dir = profile_ac_dir(&AppContainerProfile::AUDIO).expect("dossier AC");
            let dst = ac_dir.join(format!("ZZ-TEST-audio-tags-{tag}-{}.exe", std::process::id()));
            fs::copy(&exe_src, &dst).expect("copie utsushi-audio");
            Self(dst)
        }
    }

    impl Drop for StagedAudioExe {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    struct TempFile(PathBuf);

    impl TempFile {
        fn create(tag: &str, ext: &str, bytes: &[u8]) -> Self {
            let path = std::env::temp_dir().join(format!("ZZ-TEST-tags-{tag}-{}.{ext}", std::process::id()));
            let mut f = File::create(&path).expect("create temp");
            f.write_all(bytes).expect("write temp");
            Self(path)
        }
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    /// Critère pochette géante : GIVEN un fichier à pochette géante (> 32 Mio) WHEN mesuré THEN le processus
    /// de mesure échoue proprement (`None`, gain 0 dB) et la mesure d'un autre fichier ensuite continue.
    #[test]
    fn pochette_geante_mesure_confinee_echoue_sans_crash_et_mesure_suivante_continue() {
        let staged = StagedAudioExe::stage("giant");
        let base = fixture("ZZ-TEST-s2-sine.flac");

        // 1. Pochette géante 36 Mio (dépasse le Job Object 32 Mio de utsushi-audio --measure).
        let giant = flac_with_comments_and_picture(&base, &[("REPLAYGAIN_TRACK_GAIN", "-6.0 dB")], 36 * 1024 * 1024);
        let tmp_giant = TempFile::create("giant-36m", "flac", &giant);
        let f_giant = File::open(&tmp_giant.0).expect("open giant");
        let res = measure_file_confined(supervisor(), &staged.0, &f_giant, None, Duration::from_secs(15));
        assert!(res.is_none(), "pochette 36 Mio doit echouer proprement en mesure confinee (0 dB)");

        // 2. Un fichier normal mesuré ensuite fonctionne toujours (aucune corruption du superviseur).
        let normal = flac_with_comments_and_picture(
            &base,
            &[("REPLAYGAIN_TRACK_GAIN", "-6.0 dB"), ("REPLAYGAIN_TRACK_PEAK", "0.8")],
            0,
        );
        let tmp_normal = TempFile::create("normal-after-giant", "flac", &normal);
        let f_normal = File::open(&tmp_normal.0).expect("open normal");
        let measured = measure_file_confined(supervisor(), &staged.0, &f_normal, None, Duration::from_secs(15))
            .expect("mesure normale apres pochette geante");
        assert!((measured.integrated_lufs - (-12.0)).abs() < 1e-3);
    }

    /// Observation factuelle demandée sur une pochette plausible de 10 Mio.
    #[test]
    fn observation_pochette_plausible_10_mio() {
        let staged = StagedAudioExe::stage("cover10m");
        let base = fixture("ZZ-TEST-s2-sine.flac");
        let cover_10m = flac_with_comments_and_picture(
            &base,
            &[("REPLAYGAIN_TRACK_GAIN", "-6.0 dB"), ("REPLAYGAIN_TRACK_PEAK", "0.8")],
            10 * 1024 * 1024,
        );
        // Lecture directe (décodeur) :
        let decode_ok = AudioDecoderSession::open_bytes(cover_10m.clone(), Some("flac")).is_ok();
        // Mesure confinée (Job Object 32 Mio) :
        let tmp = TempFile::create("cover-10m", "flac", &cover_10m);
        let f = File::open(&tmp.0).expect("open 10m");
        let measure_res = measure_file_confined(supervisor(), &staged.0, &f, None, Duration::from_secs(15));
        eprintln!(
            "OBSERVATION_10M: decode_ok={decode_ok} measure_ok={} measure={measure_res:?}",
            measure_res.is_some()
        );
        assert!(decode_ok, "lecture directe 10 Mio");
    }
}
