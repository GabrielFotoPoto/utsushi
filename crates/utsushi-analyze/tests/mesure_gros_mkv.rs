//! Mesure manuelle : durée et volume du balayage d'un gros MKV fabriqué (`ZZ-TEST`), cache chaud puis froid.
//! `UTSUSHI_MESURE_DOSSIER` : dossier du fichier fabriqué (environ 3 Go).
#![cfg(windows)]

use std::cell::Cell;
use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use utsushi_analyze::corpus_subtitles::{MkvSubtitleTrack, build_mkv_subtitles};
use utsushi_analyze::demux::mkv::{MkvDemuxer, ScanLimits};

fn element(id: &[u8], body: &[u8]) -> Vec<u8> {
    let mut out = id.to_vec();
    out.extend_from_slice(&(0x0100_0000_0000_0000u64 | body.len() as u64).to_be_bytes());
    out.extend_from_slice(body);
    out
}

fn block(track: u8, rel_ms: i16, payload: &[u8]) -> Vec<u8> {
    let mut body = vec![0x80 | track];
    body.extend_from_slice(&rel_ms.to_be_bytes());
    body.push(0x80);
    body.extend_from_slice(payload);
    element(&[0xA3], &body)
}

/// Film de 1 h 51 : une image de 16 Kio 24 fois par seconde, deux pistes audio, trois pistes SRT.
fn write_film(path: &PathBuf) {
    let tracks = [2, 3, 4].map(|n| MkvSubtitleTrack::srt(n, "fra", "ZZ-TEST"));
    let mut head = build_mkv_subtitles(&tracks);
    // La taille du Segment devient « inconnue » pour ajouter des Clusters à la suite.
    let at = head.windows(4).position(|w| w == [0x18, 0x53, 0x80, 0x67]).expect("Segment") + 4;
    let width = head[at].leading_zeros() as usize + 1;
    head.splice(at..at + width, [0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
    let mut out = BufWriter::new(File::create(path).expect("fichier"));
    out.write_all(&head).expect("en-tête");
    // Une unité NAL dont la longueur couvre toute l'image, comme le démultiplexeur l'attend.
    let mut video = vec![0u8; 16 * 1024];
    video[..4].copy_from_slice(&(16 * 1024u32 - 4).to_be_bytes());
    video[4] = 0x65;
    let audio = vec![0u8; 768];
    for second in 0..6660u32 {
        let mut body = element(&[0xE7], &(10_000 + second * 1000).to_be_bytes());
        for frame in 0..24i16 {
            body.extend(block(1, frame * 41, &video));
        }
        for i in 0..47i16 {
            body.extend(block(5, i * 21, &audio));
            body.extend(block(6, i * 21, &audio));
        }
        if second % 4 == 0 {
            for n in 2..=4u8 {
                let mut group = element(&[0xA1], &[0x80 | n, 0, 0, 0, b'Z', b'Z']);
                group.extend(element(&[0x9B], &2000u32.to_be_bytes()));
                body.extend(element(&[0xA0], &group));
            }
        }
        out.write_all(&element(&[0x1F, 0x43, 0xB6, 0x75], &body)).expect("cluster");
    }
    out.flush().expect("vidage");
}

struct Counting {
    file: File,
    calls: Rc<Cell<u64>>,
    bytes: Rc<Cell<u64>>,
}

impl Read for Counting {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.file.read(buf)?;
        self.calls.set(self.calls.get() + 1);
        self.bytes.set(self.bytes.get() + n as u64);
        Ok(n)
    }
}

impl Seek for Counting {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.calls.set(self.calls.get() + 1);
        self.file.seek(pos)
    }
}

/// Ouvrir sans tampon vide le cache système du fichier.
fn purge(path: &PathBuf) {
    use std::os::windows::fs::OpenOptionsExt;
    drop(OpenOptions::new().read(true).custom_flags(0x2000_0000).open(path).expect("purge"));
}

#[test]
#[ignore = "mesure manuelle : poser UTSUSHI_MESURE_DOSSIER"]
fn mesure_du_balayage_d_un_gros_mkv() {
    let path = PathBuf::from(std::env::var_os("UTSUSHI_MESURE_DOSSIER").expect("dossier")).join("ZZ-TEST-gros.mkv");
    if !path.exists() {
        write_film(&path);
    }
    for pass in ["froid", "chaud", "chaud", "froid"] {
        if pass == "froid" {
            purge(&path);
        }
        let (calls, bytes) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
        let file = File::open(&path).expect("ouverture");
        let len = file.metadata().expect("taille").len();
        let started = Instant::now();
        let mut demux =
            MkvDemuxer::open(Counting { file, calls: Rc::clone(&calls), bytes: Rc::clone(&bytes) }).expect("MKV");
        let limits = ScanLimits { max_elements: u32::MAX, max_duration: std::time::Duration::from_secs(600) };
        let scan = demux.read_subtitle_blocks_with(2, limits).expect("lecture");
        eprintln!(
            "{pass} : {len} octets, {} cues, {} ms, {} appels, {} Mo lus",
            scan.blocks.len(),
            started.elapsed().as_millis(),
            calls.get(),
            bytes.get() / 1_000_000
        );
    }
}

/// Images lues à 24 par seconde sur le même fichier : durée de la lecture la plus lente, seule puis pendant un balayage.
/// Une image lue en plus de 41 ms (sa durée) serait en retard sans aucune avance de lecture.
#[test]
#[ignore = "mesure manuelle : poser UTSUSHI_MESURE_DOSSIER"]
fn mesure_de_la_video_pendant_le_balayage() {
    let path = PathBuf::from(std::env::var_os("UTSUSHI_MESURE_DOSSIER").expect("dossier")).join("ZZ-TEST-gros.mkv");
    if !path.exists() {
        write_film(&path);
    }
    for with_scan in [false, true] {
        purge(&path);
        let mut video = MkvDemuxer::open(File::open(&path).expect("vidéo")).expect("MKV");
        // La lecture reprend au milieu du film, loin du balayage qui part du début.
        video.seek(1_772_000_000).expect("reprise");
        let running = Arc::new(AtomicBool::new(true));
        let scan = with_scan.then(|| {
            let (path, running) = (path.clone(), Arc::clone(&running));
            std::thread::spawn(move || {
                let started = Instant::now();
                let file = File::open(path).expect("sous-titres");
                let mut demux = MkvDemuxer::open(file).expect("MKV");
                let limits = ScanLimits { max_elements: u32::MAX, max_duration: Duration::from_secs(600) };
                demux.read_subtitle_blocks_with(2, limits).expect("balayage");
                running.store(false, Ordering::Release);
                started.elapsed()
            })
        });
        let frame = Duration::from_micros(41_667);
        let started = Instant::now();
        let mut times = Vec::new();
        while running.load(Ordering::Acquire) && (with_scan || started.elapsed() < Duration::from_secs(20)) {
            let due = frame * u32::try_from(times.len()).expect("images");
            std::thread::sleep(due.saturating_sub(started.elapsed()));
            let read = Instant::now();
            video.next_packet().expect("image").expect("image suivante");
            times.push(read.elapsed());
        }
        let late = times.iter().filter(|time| **time > frame).count();
        times.sort();
        let scanned = scan.map(|scan| scan.join().expect("balayage").as_millis());
        eprintln!(
            "video avec balayage={with_scan} : {} images, p99 {:?}, pire {:?}, {late} au-delà de 41 ms, balayage {scanned:?} ms",
            times.len(),
            times[times.len() * 99 / 100],
            times[times.len() - 1]
        );
    }
}
