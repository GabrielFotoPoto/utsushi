//! Tests d'integration pour l'ouverture, le saut et la mesure des MP3 a grande pochette ID3v2.
//!
//! Tous les fichiers temporaires sont fictifs (`ZZ-TEST-*`) et nettoyes via `Drop`.
#![allow(unsafe_code)]

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use symphonia::core::io::MediaSource;
use utsushi_audio::{AudioDecoderSession, measure_file};

fn fixture(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name);
    fs::read(&path).unwrap_or_else(|e| panic!("fixture manquante {} : {e}", path.display()))
}

fn strip_leading_id3v2(mut bytes: &[u8]) -> &[u8] {
    while bytes.len() >= 10 && &bytes[..3] == b"ID3" {
        let s0 = bytes[6];
        let s1 = bytes[7];
        let s2 = bytes[8];
        let s3 = bytes[9];
        if (s0 | s1 | s2 | s3) & 0x80 != 0 {
            break;
        }
        let size = ((s0 as usize) << 21) | ((s1 as usize) << 14) | ((s2 as usize) << 7) | (s3 as usize);
        let footer = if (bytes[5] & 0x10) != 0 { 10 } else { 0 };
        let end = 10 + size + footer;
        if end > bytes.len() {
            break;
        }
        bytes = &bytes[end..];
    }
    bytes
}

fn encode_synchsafe(size: usize) -> [u8; 4] {
    [((size >> 21) & 0x7F) as u8, ((size >> 14) & 0x7F) as u8, ((size >> 7) & 0x7F) as u8, (size & 0x7F) as u8]
}

fn write_id3v2_cover_tag(out: &mut File, version_major: u8, flags: u8, body_size: usize) {
    out.write_all(b"ID3").expect("write ID3");
    out.write_all(&[version_major, 0, flags]).expect("write header");
    out.write_all(&encode_synchsafe(body_size)).expect("write size");
    // Remplit la pochette avec des motifs contenant de faux syncwords MP3 (0xFF 0xFB 0x90 0x00)
    // pour garantir que la sonde ne cherche jamais une trame dans l'image.
    let mut chunk = vec![0u8; 64 * 1024];
    for slot in chunk.as_chunks_mut::<4>().0 {
        *slot = [0xFF, 0xFB, 0x90, 0x00];
    }
    let mut remaining = body_size;
    while remaining > 0 {
        let n = remaining.min(chunk.len());
        out.write_all(&chunk[..n]).expect("write cover body");
        remaining -= n;
    }
    if (flags & 0x10) != 0 {
        // Pied de balise ID3v2.4 (10 octets : "3DI" + version + flags + taille).
        out.write_all(b"3DI").expect("write footer");
        out.write_all(&[version_major, 0, flags]).expect("write footer hdr");
        out.write_all(&encode_synchsafe(body_size)).expect("write footer size");
    }
}

struct TempFile(PathBuf);

impl TempFile {
    fn new(tag: &str, ext: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("ZZ-TEST-mp3-cover-{tag}-{}-{id}.{ext}", std::process::id()));
        Self(path)
    }

    fn write_all(&self, bytes: &[u8]) {
        fs::write(&self.0, bytes).expect("write temp file");
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Source comptant les octets reellement lus dans le fichier sous-jacent.
struct CountingFileSource {
    file: File,
    bytes_read: Arc<AtomicU64>,
    len: u64,
}

impl CountingFileSource {
    fn new(file: File, bytes_read: Arc<AtomicU64>) -> Self {
        let len = file.metadata().expect("metadata").len();
        Self { file, bytes_read, len }
    }
}

impl Read for CountingFileSource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.file.read(buf)?;
        self.bytes_read.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

impl Seek for CountingFileSource {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.file.seek(pos)
    }
}

impl MediaSource for CountingFileSource {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        Some(self.len)
    }
}

fn decode_all(session: &mut AudioDecoderSession) -> Vec<f32> {
    let mut all = Vec::new();
    let mut block = Vec::new();
    while let Some((_frames, _pts)) = session.next_block(&mut block).expect("next_block") {
        all.extend_from_slice(&block);
    }
    all
}

/// Critere 1 : MP3 avec pochette de 2 Mio puis de 40 Mio -> meme duree et memes echantillons
/// que le MP3 sans balise, sans lire ni charger la pochette en memoire.
#[test]
fn critere1_mp3_pochette_2mio_et_40mio_identique_sans_lire_pochette() {
    let base = fixture("ZZ-TEST-s2-sine.mp3");
    let raw_mp3 = strip_leading_id3v2(&base);
    assert!(!raw_mp3.is_empty());

    let mut ref_session = AudioDecoderSession::open_bytes(raw_mp3.to_vec(), Some("mp3")).expect("ouverture MP3 brut");
    let ref_duration = ref_session.duration_us();
    let ref_samples = decode_all(&mut ref_session);
    assert!(!ref_samples.is_empty());

    for (label, cover_bytes) in [("2mio", 2 * 1024 * 1024usize), ("40mio", 40 * 1024 * 1024usize)] {
        let tmp = TempFile::new(label, "mp3");
        {
            let mut f = File::create(&tmp.0).expect("create temp");
            write_id3v2_cover_tag(&mut f, 3, 0, cover_bytes);
            f.write_all(raw_mp3).expect("write raw mp3");
            f.flush().expect("flush");
        }

        let counter = Arc::new(AtomicU64::new(0));
        let file = File::open(&tmp.0).expect("open temp");
        let source = CountingFileSource::new(file, Arc::clone(&counter));
        let mut session = AudioDecoderSession::open_media_source(Box::new(source), Some("mp3"))
            .unwrap_or_else(|e| panic!("ouverture MP3 pochette {label} echouee : {e:?}"));

        assert_eq!(session.duration_us(), ref_duration, "duree identique pour pochette {label}");
        let samples = decode_all(&mut session);
        assert_eq!(samples, ref_samples, "echantillons identiques pour pochette {label}");

        let read_total = counter.load(Ordering::Relaxed);
        let max_expected_read = (raw_mp3.len() as u64) + 64 * 1024;
        assert!(
            read_total < max_expected_read,
            "la pochette {label} ne doit pas etre lue : {read_total} octets lus (max {max_expected_read})"
        );
    }
}

/// Critere 2 : saut puis reouverture apres saut -> position et echantillons justes.
#[test]
fn critere2_mp3_grande_pochette_saut_et_reouverture_position_juste() {
    let base = fixture("ZZ-TEST-s2-sine.mp3");
    let raw_mp3 = strip_leading_id3v2(&base);

    let tmp_ref = TempFile::new("seek-ref", "mp3");
    tmp_ref.write_all(raw_mp3);

    let tmp_cover = TempFile::new("seek-2mio", "mp3");
    {
        let mut f = File::create(&tmp_cover.0).expect("create temp cover");
        write_id3v2_cover_tag(&mut f, 3, 0, 2 * 1024 * 1024);
        f.write_all(raw_mp3).expect("write raw mp3");
    }

    let mut s_ref = AudioDecoderSession::open(File::open(&tmp_ref.0).expect("open ref"), 0).expect("open ref");
    let mut s_cov =
        AudioDecoderSession::open(File::open(&tmp_cover.0).expect("open cov"), 0).expect("open MP3 pochette 2 Mio");

    let target_us = s_ref.duration_us().unwrap_or(500_000) / 2;
    assert!(target_us > 0);

    // 1. Premier saut au milieu (declenche reopen_demuxer car `reopen` est Some).
    s_ref.seek(target_us).expect("seek ref");
    s_cov.seek(target_us).expect("seek cov");
    assert_eq!(s_cov.position_us(), s_ref.position_us(), "position apres 1er saut");

    let mut blk_ref = Vec::new();
    let mut blk_cov = Vec::new();
    let first_ref = s_ref.next_block(&mut blk_ref).expect("next ref");
    let first_cov = s_cov.next_block(&mut blk_cov).expect("next cov");
    assert_eq!(first_cov, first_ref, "horodatage du premier bloc apres saut");
    assert_eq!(blk_cov, blk_ref, "echantillons apres 1er saut");

    // 2. Lecture jusqu'a EOF puis nouveau saut (reouverture apres fin de flux).
    let _ = decode_all(&mut s_ref);
    let _ = decode_all(&mut s_cov);
    let second_target = target_us / 2;
    s_ref.seek(second_target).expect("2e seek ref");
    s_cov.seek(second_target).expect("2e seek cov");
    assert_eq!(s_cov.position_us(), s_ref.position_us(), "position apres reouverture post-EOF");

    let second_ref = s_ref.next_block(&mut blk_ref).expect("2e next ref");
    let second_cov = s_cov.next_block(&mut blk_cov).expect("2e next cov");
    assert_eq!(second_cov, second_ref, "horodatage apres 2e saut");
    assert_eq!(blk_cov, blk_ref, "echantillons apres 2e saut");
}

/// Critere 3 : taille ID3v2 non synchsafe, nulle, ou qui depasse le fichier -> aucun saut ID3,
/// comportement actuel de main, sans panique ni debordement.
#[test]
fn critere3_id3v2_taille_non_synchsafe_nulle_ou_depasse_fichier_sans_saut() {
    let base = fixture("ZZ-TEST-s2-sine.mp3");
    let raw_mp3 = strip_leading_id3v2(&base);

    // 1. Taille non synchsafe (bit 7 a 1) : pas de saut ID3, Symphonia sonde depuis 0 et trouve le MP3.
    let mut non_synchsafe = Vec::with_capacity(10 + raw_mp3.len());
    non_synchsafe.extend_from_slice(b"ID3\x03\x00\x00\x80\x00\x00\x10");
    non_synchsafe.extend_from_slice(raw_mp3);
    let mut s = AudioDecoderSession::open_bytes(non_synchsafe, Some("mp3"))
        .expect("non-synchsafe proche doit rester lisible comme main");
    assert!(!decode_all(&mut s).is_empty());

    // 2. Taille nulle : pas de saut ID3, Symphonia sonde depuis 0 et trouve le MP3.
    let mut zero_size = Vec::with_capacity(10 + raw_mp3.len());
    zero_size.extend_from_slice(b"ID3\x03\x00\x00\x00\x00\x00\x00");
    zero_size.extend_from_slice(raw_mp3);
    let mut s = AudioDecoderSession::open_bytes(zero_size, Some("mp3"))
        .expect("taille nulle proche doit rester lisible comme main");
    assert!(!decode_all(&mut s).is_empty());

    // 3. Taille synchsafe maximale depassant le fichier : pas de saut ID3, pas de panique ni debordement.
    let mut oversize = Vec::with_capacity(10 + raw_mp3.len());
    oversize.extend_from_slice(b"ID3\x04\x00\x00\x7F\x7F\x7F\x7F");
    oversize.extend_from_slice(raw_mp3);
    let mut s = AudioDecoderSession::open_bytes(oversize, Some("mp3"))
        .expect("taille depassant le fichier doit garder le comportement de main");
    assert!(!decode_all(&mut s).is_empty());

    // 4. Taille depassant le fichier sans MP3 valide apres : erreur propre, zero panique.
    let trunc = b"ID3\x04\x00\x10\x7F\x7F\x7F\x7F\x00\x01\x02".to_vec();
    assert!(AudioDecoderSession::open_bytes(trunc, Some("mp3")).is_err());
}

/// Critere 4 : plusieurs balises ID3v2 a la suite, pied de balise (footer, +10 octets),
/// et plafond fixe sans boucle infinie.
#[test]
fn critere4_id3v2_multiples_footer_et_plafond() {
    let base = fixture("ZZ-TEST-s2-sine.mp3");
    let raw_mp3 = strip_leading_id3v2(&base);

    let mut ref_session = AudioDecoderSession::open_bytes(raw_mp3.to_vec(), Some("mp3")).expect("ref");
    let ref_duration = ref_session.duration_us();
    let ref_samples = decode_all(&mut ref_session);

    // 1. Plusieurs balises ID3v2 a la suite (dont une de 2 Mio) + pied de balise (flags = 0x10).
    let tmp_multi = TempFile::new("multi-footer", "mp3");
    {
        let mut f = File::create(&tmp_multi.0).expect("create multi");
        write_id3v2_cover_tag(&mut f, 3, 0, 128);
        write_id3v2_cover_tag(&mut f, 4, 0x10, 2 * 1024 * 1024); // footer +10 octets
        write_id3v2_cover_tag(&mut f, 4, 0x10, 64); // 3e balise avec footer
        f.write_all(raw_mp3).expect("write raw mp3");
    }
    let mut s = AudioDecoderSession::open(File::open(&tmp_multi.0).expect("open multi"), 0)
        .expect("ouverture multi ID3v2 + footer");
    assert_eq!(s.duration_us(), ref_duration);
    assert_eq!(decode_all(&mut s), ref_samples);

    // 2. Depassement du plafond de balises consecutives : pas de boucle infinie.
    // 20 petites balises de 16 octets suivies d'une balise de 2 Mio : au-dela du plafond fixe,
    // la balise de 2 Mio n'est plus sautee et l'ouverture echoue proprement sans boucle infinie.
    let tmp_cap = TempFile::new("over-cap", "mp3");
    {
        let mut f = File::create(&tmp_cap.0).expect("create over-cap");
        for _ in 0..20 {
            write_id3v2_cover_tag(&mut f, 3, 0, 16);
        }
        write_id3v2_cover_tag(&mut f, 3, 0, 2 * 1024 * 1024);
        f.write_all(raw_mp3).expect("write raw mp3");
    }
    let res = AudioDecoderSession::open(File::open(&tmp_cap.0).expect("open over-cap"), 0);
    assert!(
        res.is_err(),
        "au-dela du plafond de balises consecutives, la balise geante suivante ne doit pas etre sautee"
    );

    // 3. ID3v2.3 avec bit 0x10 leve (sans pied de balise) : le footer n'existe qu'en v2.4,
    // aucun +10 ne doit mordre la premiere trame MP3 (memes echantillons et duree).
    let tmp_v23_flag = TempFile::new("v23-flag10", "mp3");
    {
        let body_size = 2 * 1024 * 1024usize;
        let mut f = File::create(&tmp_v23_flag.0).expect("create v23 flag 0x10");
        f.write_all(b"ID3").expect("ID3");
        f.write_all(&[3, 0, 0x10]).expect("v2.3 avec bit 0x10");
        f.write_all(&encode_synchsafe(body_size)).expect("size");
        let chunk = vec![0xAAu8; 64 * 1024];
        let mut rem = body_size;
        while rem > 0 {
            let n = rem.min(chunk.len());
            f.write_all(&chunk[..n]).expect("body");
            rem -= n;
        }
        f.write_all(raw_mp3).expect("raw mp3");
    }
    let mut s_v23 = AudioDecoderSession::open(File::open(&tmp_v23_flag.0).expect("open v23 flag 0x10"), 0)
        .expect("ouverture ID3v2.3 bit 0x10");
    assert_eq!(s_v23.duration_us(), ref_duration, "duree identique pour ID3v2.3 bit 0x10");
    assert_eq!(decode_all(&mut s_v23), ref_samples, "echantillons identiques pour ID3v2.3 bit 0x10");
}

/// Construit un MP3 precede d'une petite balise ID3v2.3 de `actual_body_len` octets (remplis de 0xAA),
/// mais dont l'en-tete annonce `declared_body_len` (taille synchsafe potentiellement fausse).
fn build_small_id3_with_declared_size(actual_body_len: usize, declared_body_len: usize, raw_mp3: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(10 + actual_body_len + raw_mp3.len());
    out.extend_from_slice(b"ID3\x03\x00\x00");
    out.extend_from_slice(&encode_synchsafe(declared_body_len));
    out.resize(10 + actual_body_len, 0xAA);
    out.extend_from_slice(raw_mp3);
    out
}

/// Reprise T2 : petite balise ID3v2 a taille fausse (trop grande au milieu d'une trame, trop grande pres
/// de la fin, trop petite dans la pochette) -> aucun saut si les 4 octets apres balise ne forment pas un
/// en-tete MPEG valide ; meme duree, memes echantillons et meme position apres saut/reouverture que la
/// meme balise a taille correcte.
#[test]
fn reprise_t2_fausse_taille_id3v2_ne_saute_pas_sans_entete_mpeg_valide() {
    let base = fixture("ZZ-TEST-f6b1-32k.mp3");
    let raw_mp3 = strip_leading_id3v2(&base);
    let actual_body = 256usize;

    // Reference : meme petite balise avec sa taille correcte.
    let valid_bytes = build_small_id3_with_declared_size(actual_body, actual_body, raw_mp3);
    let tmp_ref = TempFile::new("fausse-taille-ref", "mp3");
    tmp_ref.write_all(&valid_bytes);
    let mut s_ref = AudioDecoderSession::open(File::open(&tmp_ref.0).expect("open ref"), 0).expect("open ref");
    let ref_duration = s_ref.duration_us();
    let ref_samples = decode_all(&mut s_ref);
    assert!(!ref_samples.is_empty());

    // 1. Taille trop grande qui tombe au milieu de la premiere trame (+40 octets dans la trame de 96 octets).
    let mid_frame = build_small_id3_with_declared_size(actual_body, actual_body + 40, raw_mp3);
    let mut s_mid = AudioDecoderSession::open_bytes(mid_frame.clone(), Some("mp3")).expect("open mid-frame");
    assert_eq!(s_mid.duration_us(), ref_duration, "taille au milieu d'une trame : duree identique");
    assert_eq!(decode_all(&mut s_mid), ref_samples, "taille au milieu d'une trame : aucun son perdu");

    // 2. Taille trop grande qui tombe pres de la fin du fichier (2 octets avant la fin).
    let near_end_declared = actual_body + raw_mp3.len() - 2;
    let near_end = build_small_id3_with_declared_size(actual_body, near_end_declared, raw_mp3);
    let mut s_end = AudioDecoderSession::open_bytes(near_end, Some("mp3")).expect("open near-end");
    assert_eq!(s_end.duration_us(), ref_duration, "taille pres de la fin : duree identique");
    assert_eq!(decode_all(&mut s_end), ref_samples, "taille pres de la fin : memes echantillons");

    // 3. Taille trop petite qui tombe dans la pochette (64 < 256).
    let too_small = build_small_id3_with_declared_size(actual_body, 64, raw_mp3);
    let mut s_small = AudioDecoderSession::open_bytes(too_small, Some("mp3")).expect("open too-small");
    assert_eq!(s_small.duration_us(), ref_duration, "taille trop petite : duree identique");
    assert_eq!(decode_all(&mut s_small), ref_samples, "taille trop petite : memes echantillons");

    // 4. Premiere taille fausse (milieu de trame) : saut puis reouverture apres EOF -> position et echantillons justes.
    let tmp_mid = TempFile::new("fausse-taille-mid", "mp3");
    tmp_mid.write_all(&mid_frame);
    let mut s_ref2 = AudioDecoderSession::open(File::open(&tmp_ref.0).expect("open ref2"), 0).expect("open ref2");
    let mut s_mid2 = AudioDecoderSession::open(File::open(&tmp_mid.0).expect("open mid2"), 0).expect("open mid2");
    let target_us = ref_duration.unwrap_or(500_000) / 2;
    assert!(target_us > 0);

    s_ref2.seek(target_us).expect("seek ref2");
    s_mid2.seek(target_us).expect("seek mid2");
    assert_eq!(s_mid2.position_us(), s_ref2.position_us(), "position juste apres 1er saut");
    let mut b_ref = Vec::new();
    let mut b_mid = Vec::new();
    assert_eq!(s_mid2.next_block(&mut b_mid).expect("next mid"), s_ref2.next_block(&mut b_ref).expect("next ref"));
    assert_eq!(b_mid, b_ref, "echantillons justes apres 1er saut");

    let _ = decode_all(&mut s_ref2);
    let _ = decode_all(&mut s_mid2);
    s_ref2.seek(target_us / 2).expect("2e seek ref2");
    s_mid2.seek(target_us / 2).expect("2e seek mid2");
    assert_eq!(s_mid2.position_us(), s_ref2.position_us(), "position juste apres reouverture post-EOF");
    assert_eq!(
        s_mid2.next_block(&mut b_mid).expect("2e next mid"),
        s_ref2.next_block(&mut b_ref).expect("2e next ref")
    );
    assert_eq!(b_mid, b_ref, "echantillons justes apres reouverture post-EOF");
}

/// Critere 5 : fichier qui ne commence pas par `ID3` -> rien ne change.
#[test]
fn critere5_fichier_sans_id3_inchange() {
    let flac = fixture("ZZ-TEST-s2-sine.flac");
    assert!(!flac.starts_with(b"ID3"));
    let mut s_flac = AudioDecoderSession::open_bytes(flac, Some("flac")).expect("open flac");
    assert!(!decode_all(&mut s_flac).is_empty());

    let mp3 = strip_leading_id3v2(&fixture("ZZ-TEST-s2-sine.mp3")).to_vec();
    assert!(!mp3.starts_with(b"ID3"));
    let mut s_mp3 = AudioDecoderSession::open_bytes(mp3, Some("mp3")).expect("open mp3 brut");
    assert!(!decode_all(&mut s_mp3).is_empty());
}

/// Critere 6 : mesure d'un MP3 avec pochette de 2 Mio (normale et ID3v2 abime en repli).
#[test]
fn critere6_mp3_pochette_2mio_mesure() {
    let base = fixture("ZZ-TEST-f6b1-32k.mp3");
    let raw_mp3 = strip_leading_id3v2(&base);

    let tmp_ref = TempFile::new("measure-ref", "mp3");
    tmp_ref.write_all(raw_mp3);
    let m_ref = measure_file(File::open(&tmp_ref.0).expect("open ref"), None)
        .expect("measure ref")
        .expect("mesure ref non vide");

    // 1. Pochette ID3v2 valide de 2 Mio.
    let tmp_2m = TempFile::new("measure-2mio", "mp3");
    {
        let mut f = File::create(&tmp_2m.0).expect("create 2mio");
        write_id3v2_cover_tag(&mut f, 3, 0, 2 * 1024 * 1024);
        f.write_all(raw_mp3).expect("write raw");
    }
    let m_2m = measure_file(File::open(&tmp_2m.0).expect("open 2mio"), None)
        .expect("measure 2mio")
        .expect("mesure 2mio non vide");
    assert!((m_2m.integrated_lufs - m_ref.integrated_lufs).abs() < 0.05);

    // 2. Pochette ID3v2 de 2 Mio avec extended header invalide (force le repli sans balises).
    let tmp_bad = TempFile::new("measure-2mio-bad", "mp3");
    {
        let body_size = 2 * 1024 * 1024usize;
        let mut f = File::create(&tmp_bad.0).expect("create 2mio bad");
        f.write_all(b"ID3").expect("ID3");
        f.write_all(&[3, 0, 0x40]).expect("v2.3 extended header flag");
        f.write_all(&encode_synchsafe(body_size)).expect("size");
        f.write_all(&[0, 0, 0, 1]).expect("extended header size invalide = 1");
        let chunk = vec![0u8; 64 * 1024];
        let mut rem = body_size - 4;
        while rem > 0 {
            let n = rem.min(chunk.len());
            f.write_all(&chunk[..n]).expect("padding");
            rem -= n;
        }
        f.write_all(raw_mp3).expect("raw mp3");
    }
    let m_bad = measure_file(File::open(&tmp_bad.0).expect("open 2mio bad"), None)
        .expect("measure 2mio bad")
        .expect("repli mesure 2mio doit rendre une mesure");
    assert!((m_bad.integrated_lufs - m_ref.integrated_lufs).abs() < 0.05);
}

#[cfg(windows)]
mod confined_mp3_cover {
    use super::*;
    use std::sync::OnceLock;
    use std::time::Duration;
    use utsushi_audio::{PcmRingReader, measure_file_confined};
    use utsushi_ipc::{Message, Peer, Role};
    use utsushi_process::{
        AppContainerProfile, ChildSpec, Confinement, Event, Policies, Supervisor, Timeouts,
        ensure_appcontainer_profile, profile_ac_dir,
    };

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
            let dst = ac_dir.join(format!("ZZ-TEST-audio-mp3cover-{tag}-{}.exe", std::process::id()));
            fs::copy(&exe_src, &dst).expect("copie utsushi-audio");
            Self(dst)
        }
    }

    impl Drop for StagedAudioExe {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    /// Critere 1 sous confinement 32 Mio : un MP3 a pochette de 40 Mio s'ouvre et se decode
    /// dans le fils confine `utsushi-audio` (AppContainer + Job Object 32 Mio).
    #[test]
    fn critere1_lecture_confinee_32mio_mp3_pochette_40mio() {
        let staged = StagedAudioExe::stage("play40m");
        let base = fixture("ZZ-TEST-s2-sine.mp3");
        let raw_mp3 = strip_leading_id3v2(&base);

        let tmp = TempFile::new("confined-play-40mio", "mp3");
        {
            let mut f = File::create(&tmp.0).expect("create 40mio");
            write_id3v2_cover_tag(&mut f, 3, 0, 40 * 1024 * 1024);
            f.write_all(raw_mp3).expect("write raw");
        }

        let reader = PcmRingReader::create(256 * 1024).expect("section PCM");
        let spec = ChildSpec {
            exe: staged.0.clone(),
            args: Vec::new(),
            work_dir: None,
            policies: Policies::STRICT,
            confinement: Confinement::AppContainer(AppContainerProfile::AUDIO),
        };
        let (mut child, _handle) = supervisor()
            .spawn_with_section(
                &spec,
                Peer::Audio,
                reader.section_handle(),
                reader.capacity_bytes(),
                Timeouts::default(),
            )
            .expect("spawn utsushi-audio");

        let wait = Duration::from_secs(15);
        assert_eq!(child.next_event(wait), Some(Event::Message(Message::Hello { role: Role::Audio })));
        let ro = File::open(&tmp.0).expect("open RO");
        child.open(&ro, 1, 0).expect("Open RO");

        let init = child.next_event(wait);
        child.stop();
        assert!(
            matches!(init, Some(Event::Message(Message::AudioRingInit(ref info))) if info.epoch == 1),
            "un MP3 a pochette 40 Mio doit s'ouvrir sous confinement 32 Mio : {init:?}"
        );
    }

    /// Critere 6 sous confinement 32 Mio : MP3 pochette 2 Mio -> mesure rendue ;
    /// MP3 pochette 40 Mio -> au pire None (0 dB), sans casser le superviseur.
    #[test]
    fn critere6_mesure_confinee_32mio_mp3_2mio_et_40mio() {
        let staged = StagedAudioExe::stage("meas");
        let base = fixture("ZZ-TEST-f6b1-32k.mp3");
        let raw_mp3 = strip_leading_id3v2(&base);

        // 1. Pochette 2 Mio -> mesure rendue.
        let tmp_2m = TempFile::new("confined-meas-2mio", "mp3");
        {
            let mut f = File::create(&tmp_2m.0).expect("create 2mio");
            write_id3v2_cover_tag(&mut f, 3, 0, 2 * 1024 * 1024);
            f.write_all(raw_mp3).expect("write raw");
        }
        let m2 = measure_file_confined(
            supervisor(),
            &staged.0,
            &File::open(&tmp_2m.0).expect("open 2mio"),
            None,
            Duration::from_secs(15),
        );
        assert!(m2.is_some(), "MP3 pochette 2 Mio doit rendre une mesure sous confinement 32 Mio");

        // 2. Pochette 40 Mio -> au pire None (0 dB), et une mesure normale ensuite reussit.
        let tmp_40m = TempFile::new("confined-meas-40mio", "mp3");
        {
            let mut f = File::create(&tmp_40m.0).expect("create 40mio");
            write_id3v2_cover_tag(&mut f, 3, 0, 40 * 1024 * 1024);
            f.write_all(raw_mp3).expect("write raw");
        }
        let _m40 = measure_file_confined(
            supervisor(),
            &staged.0,
            &File::open(&tmp_40m.0).expect("open 40mio"),
            None,
            Duration::from_secs(15),
        );

        let tmp_ok = TempFile::new("confined-meas-after", "mp3");
        tmp_ok.write_all(raw_mp3);
        let m_after = measure_file_confined(
            supervisor(),
            &staged.0,
            &File::open(&tmp_ok.0).expect("open after"),
            None,
            Duration::from_secs(15),
        );
        assert!(m_after.is_some(), "la mesure normale apres un MP3 40 Mio doit reussir");
    }
}
