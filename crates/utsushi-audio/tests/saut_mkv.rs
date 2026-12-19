//! Sauts audio MKV : le démultiplexeur Symphonia saute le cluster ciblé quand les Cues
//! portent une position relative, et garde des trames périmées ; le correctif vérifie
//! SeekedTo.actual_ts, rafraîchit le démultiplexeur, jette les échantillons avant la cible
//! et ancre l'époque sur le premier échantillon conservé.
//!
//! MKV synthétiques ZZ-TEST générés dans le test : PCM 16 bits stéréo 48 kHz, clusters de 1 s,
//! Cues en ms avec CueRelativePosition pointant sur le premier SimpleBlock, aucun fichier réel.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use utsushi_audio::AudioDecoderSession;

const SAMPLE_RATE: i64 = 48_000;
const CHANNELS: usize = 2;
const FRAMES_PAR_BLOC: usize = 960;
const BLOC_MS: i64 = 20;
const BLOCS_PAR_CLUSTER: usize = 50;
const BASE_PAR_CLUSTER: [(u64, f32); 5] =
    [(0, 0.10), (300_000, 0.20), (304_000, 0.30), (1_200_000, 0.40), (1_201_000, 0.50)];
const TOLERANCE_US: i64 = 25_000;
const TOLERANCE_ECHANTILLON: f32 = 0.002;

static COMPTEUR: AtomicU32 = AtomicU32::new(0);

struct MkvTemporaire {
    chemin: PathBuf,
}

impl MkvTemporaire {
    fn creer(avec_cues: bool) -> Self {
        let n = COMPTEUR.fetch_add(1, Ordering::Relaxed);
        let chemin = std::env::temp_dir().join(format!("ZZ-TEST-saut-mkv-{}-{n}.mkv", std::process::id()));
        fs::write(&chemin, construire_mkv(avec_cues)).expect("écriture MKV ZZ-TEST");
        Self { chemin }
    }

    fn ouvrir(&self, start_us: i64) -> AudioDecoderSession {
        let fichier = File::open(&self.chemin).expect("ouverture MKV ZZ-TEST");
        AudioDecoderSession::open(fichier, start_us).expect("ouverture session audio")
    }
}

impl Drop for MkvTemporaire {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.chemin);
    }
}

fn id_ebml(id: &[u8], charge: &[u8]) -> Vec<u8> {
    let mut sortie = Vec::with_capacity(id.len() + 8 + charge.len());
    sortie.extend_from_slice(id);
    // Taille EBML sur 8 octets (0x01 + 7 octets big-endian) : longueur fixe, calculs de Cues simples.
    sortie.push(0x01);
    sortie.extend_from_slice(&(charge.len() as u64).to_be_bytes()[1..]);
    sortie.extend_from_slice(charge);
    sortie
}

fn id_entier(id: &[u8], valeur: u64) -> Vec<u8> {
    id_ebml(id, &valeur.to_be_bytes())
}

fn id_texte(id: &[u8], valeur: &str) -> Vec<u8> {
    id_ebml(id, valeur.as_bytes())
}

fn id_flottant(id: &[u8], valeur: f64) -> Vec<u8> {
    id_ebml(id, &valeur.to_be_bytes())
}

const ID_EBML: &[u8] = &[0x1A, 0x45, 0xDF, 0xA3];
const ID_SEGMENT: &[u8] = &[0x18, 0x53, 0x80, 0x67];
const ID_INFO: &[u8] = &[0x15, 0x49, 0xA9, 0x66];
const ID_TRACKS: &[u8] = &[0x16, 0x54, 0xAE, 0x6B];
const ID_TRACK_ENTRY: &[u8] = &[0xAE];
const ID_AUDIO: &[u8] = &[0xE1];
const ID_CUES: &[u8] = &[0x1C, 0x53, 0xBB, 0x6B];
const ID_CUE_POINT: &[u8] = &[0xBB];
const ID_CUE_TRACK_POSITIONS: &[u8] = &[0xB7];
const ID_CLUSTER: &[u8] = &[0x1F, 0x43, 0xB6, 0x75];
const ID_SIMPLE_BLOCK: &[u8] = &[0xA3];

const ID_TIMESTAMP_SCALE: &[u8] = &[0x2A, 0xD7, 0xB1];
const ID_MUXING_APP: &[u8] = &[0x4D, 0x80];
const ID_WRITING_APP: &[u8] = &[0x57, 0x41];
const ID_DURATION: &[u8] = &[0x44, 0x89];
const ID_TRACK_NUMBER: &[u8] = &[0xD7];
const ID_TRACK_UID: &[u8] = &[0x73, 0xC5];
const ID_TRACK_TYPE: &[u8] = &[0x83];
const ID_FLAG_DEFAULT: &[u8] = &[0x88];
const ID_CODEC_ID: &[u8] = &[0x86];
const ID_DEFAULT_DURATION: &[u8] = &[0x23, 0xE3, 0x83];
const ID_SAMPLING_FREQUENCY: &[u8] = &[0xB5];
const ID_CHANNELS: &[u8] = &[0x9F];
const ID_BIT_DEPTH: &[u8] = &[0x62, 0x64];
const ID_CLUSTER_TIMESTAMP: &[u8] = &[0xE7];
const ID_CUE_TIME: &[u8] = &[0xB3];
const ID_CUE_TRACK: &[u8] = &[0xF7];
const ID_CUE_CLUSTER_POSITION: &[u8] = &[0xF1];
const ID_CUE_RELATIVE_POSITION: &[u8] = &[0xF0];
const ID_DOC_TYPE: &[u8] = &[0x42, 0x82];
const ID_DOC_TYPE_VERSION: &[u8] = &[0x42, 0x87];
const ID_DOC_TYPE_READ_VERSION: &[u8] = &[0x42, 0x85];

fn bloc_simple(rel_ms: i16, echantillons: &[u8]) -> Vec<u8> {
    let mut charge = Vec::with_capacity(4 + echantillons.len());
    charge.push(0x81); // piste 1 (VINT 1 octet)
    charge.extend_from_slice(&rel_ms.to_be_bytes());
    charge.push(0x80); // image clé, sans lacing
    charge.extend_from_slice(echantillons);
    id_ebml(ID_SIMPLE_BLOCK, &charge)
}

fn cluster(timestamp_ms: u64, base: f32) -> Vec<u8> {
    let mut charge = id_entier(ID_CLUSTER_TIMESTAMP, timestamp_ms);
    for i in 0..BLOCS_PAR_CLUSTER {
        let rel_ms = (i as i64 * BLOC_MS) as i16;
        let mut pcm = Vec::with_capacity(FRAMES_PAR_BLOC * CHANNELS * 2);
        for frame in 0..FRAMES_PAR_BLOC {
            let ecoule_ms = i as f32 * BLOC_MS as f32 + frame as f32 * 1000.0 / SAMPLE_RATE as f32;
            let valeur = base + 0.05 * (ecoule_ms / 1000.0);
            let echantillon = (valeur * 32767.0).round() as i16;
            for _ in 0..CHANNELS {
                pcm.extend_from_slice(&echantillon.to_le_bytes());
            }
        }
        charge.extend_from_slice(&bloc_simple(rel_ms, &pcm));
    }
    id_ebml(ID_CLUSTER, &charge)
}

fn cues(positions: &[(u64, u64)], offset_relatif: u64) -> Vec<u8> {
    let mut charge = Vec::new();
    for &(temps_ms, position_cluster) in positions {
        let mut positions_track = id_entier(ID_CUE_TRACK, 1);
        positions_track.extend_from_slice(&id_entier(ID_CUE_CLUSTER_POSITION, position_cluster));
        positions_track.extend_from_slice(&id_entier(ID_CUE_RELATIVE_POSITION, offset_relatif));
        let mut point = id_entier(ID_CUE_TIME, temps_ms);
        point.extend_from_slice(&id_ebml(ID_CUE_TRACK_POSITIONS, &positions_track));
        charge.extend_from_slice(&id_ebml(ID_CUE_POINT, &point));
    }
    id_ebml(ID_CUES, &charge)
}

fn construire_mkv(avec_cues: bool) -> Vec<u8> {
    let mut ebml = id_texte(ID_DOC_TYPE, "matroska");
    ebml.extend_from_slice(&id_entier(ID_DOC_TYPE_VERSION, 4));
    ebml.extend_from_slice(&id_entier(ID_DOC_TYPE_READ_VERSION, 2));
    let ebml = id_ebml(ID_EBML, &ebml);

    let mut info = id_entier(ID_TIMESTAMP_SCALE, 1_000_000);
    info.extend_from_slice(&id_texte(ID_MUXING_APP, "ZZ-TEST"));
    info.extend_from_slice(&id_texte(ID_WRITING_APP, "ZZ-TEST"));
    info.extend_from_slice(&id_flottant(ID_DURATION, 1_201_000.0));
    let info = id_ebml(ID_INFO, &info);

    let mut audio = id_flottant(ID_SAMPLING_FREQUENCY, SAMPLE_RATE as f64);
    audio.extend_from_slice(&id_entier(ID_CHANNELS, CHANNELS as u64));
    audio.extend_from_slice(&id_entier(ID_BIT_DEPTH, 16));
    let audio = id_ebml(ID_AUDIO, &audio);

    let mut piste = id_entier(ID_TRACK_NUMBER, 1);
    piste.extend_from_slice(&id_entier(ID_TRACK_UID, 1));
    piste.extend_from_slice(&id_entier(ID_TRACK_TYPE, 2));
    piste.extend_from_slice(&id_entier(ID_FLAG_DEFAULT, 1));
    piste.extend_from_slice(&id_texte(ID_CODEC_ID, "A_PCM/INT/LIT"));
    piste.extend_from_slice(&id_entier(ID_DEFAULT_DURATION, (BLOC_MS * 1_000_000) as u64));
    piste.extend_from_slice(&audio);
    let piste = id_ebml(ID_TRACK_ENTRY, &piste);
    let tracks = id_ebml(ID_TRACKS, &piste);

    let clusters: Vec<Vec<u8>> = BASE_PAR_CLUSTER.iter().map(|&(ts, base)| cluster(ts, base)).collect();
    let offsets_clusters: Vec<u64> = {
        let mut offsets = Vec::with_capacity(clusters.len());
        let mut courant = 0u64;
        for c in &clusters {
            offsets.push(courant);
            courant += c.len() as u64;
        }
        offsets
    };
    // Timestamp du cluster : id (1) + taille (8) + valeur (8) = 17 octets avant le premier bloc.
    let bloc_relatif = 17u64;
    let positions: Vec<(u64, u64)> =
        BASE_PAR_CLUSTER.iter().enumerate().map(|(i, &(ts, _))| (ts, offsets_clusters[i])).collect();
    let mut segment = info;
    segment.extend_from_slice(&tracks);
    if avec_cues {
        let debut_clusters = segment.len() as u64;
        let cues_provisoires = {
            let mut charge = Vec::new();
            for (i, &(temps_ms, _)) in positions.iter().enumerate() {
                let _ = i;
                let mut positions_track = id_entier(ID_CUE_TRACK, 1);
                positions_track.extend_from_slice(&id_entier(ID_CUE_CLUSTER_POSITION, 0));
                positions_track.extend_from_slice(&id_entier(ID_CUE_RELATIVE_POSITION, bloc_relatif));
                let mut point = id_entier(ID_CUE_TIME, temps_ms);
                point.extend_from_slice(&id_ebml(ID_CUE_TRACK_POSITIONS, &positions_track));
                charge.extend_from_slice(&id_ebml(ID_CUE_POINT, &point));
            }
            id_ebml(ID_CUES, &charge)
        };
        let positions_absolues: Vec<(u64, u64)> =
            positions.iter().map(|&(ts, rel)| (ts, debut_clusters + cues_provisoires.len() as u64 + rel)).collect();
        segment.extend_from_slice(&cues(&positions_absolues, bloc_relatif));
    }
    for c in &clusters {
        segment.extend_from_slice(c);
    }
    let segment = id_ebml(ID_SEGMENT, &segment);

    let mut fichier = ebml;
    fichier.extend_from_slice(&segment);
    fichier
}

fn valeur_attendue(base: f32, cible_us: i64) -> f32 {
    let temps_cluster_ms =
        BASE_PAR_CLUSTER.iter().map(|&(ts, _)| ts as i64).filter(|&ts| ts * 1000 <= cible_us).max().expect("cluster");
    let ecoule_ms = (cible_us - temps_cluster_ms * 1000) as f32 / 1000.0;
    base + 0.05 * (ecoule_ms / 1000.0)
}

fn base_pour(cible_us: i64) -> (u64, f32) {
    *BASE_PAR_CLUSTER
        .iter()
        .filter(|&&(ts, _)| (ts as i64) * 1000 <= cible_us)
        .max_by_key(|&&(ts, _)| ts)
        .expect("cluster pour la cible")
}

fn verifier_cible(session: &mut AudioDecoderSession, cible_us: i64) -> f32 {
    let mut out = Vec::new();
    let (frames, pts_us) = session.next_block(&mut out).expect("next_block").expect("bloc PCM après saut");
    assert!(frames > 0, "bloc vide");
    assert!((pts_us - cible_us).abs() <= TOLERANCE_US, "PTS {pts_us} hors de {cible_us} ± {TOLERANCE_US}");
    let (cluster_ms, base) = base_pour(cible_us);
    let _ = cluster_ms;
    let attendu = valeur_attendue(base, cible_us);
    let premier = out[0];
    assert!(
        (premier - attendu).abs() <= TOLERANCE_ECHANTILLON,
        "premier échantillon {premier} au lieu de {attendu} pour la cible {cible_us}"
    );
    let mut precedent = pts_us;
    for _ in 0..8 {
        let (frames, pts) = session.next_block(&mut out).expect("next_block suivant").expect("bloc suivant attendu");
        assert!(frames > 0);
        assert_eq!(pts - precedent, 20_000, "dérive de PTS après la cible {cible_us}");
        precedent = pts;
    }
    premier
}

#[test]
fn critere_1_saut_300_s_et_jeter_echantillons_avant_cible() {
    let mkv = MkvTemporaire::creer(true);
    let mut session = mkv.ouvrir(0);
    session.seek(300_000_000).expect("saut à 300 s");
    verifier_cible(&mut session, 300_000_000);
    session.seek(300_510_000).expect("saut à 300,510 s");
    verifier_cible(&mut session, 300_510_000);
}

#[test]
fn critere_2_saut_arriere_sans_trame_perimee() {
    let mkv = MkvTemporaire::creer(true);
    let mut session = mkv.ouvrir(0);
    let mut out = Vec::new();
    session.next_block(&mut out).expect("lecture initiale").expect("bloc initial");
    session.seek(300_510_000).expect("saut avant");
    verifier_cible(&mut session, 300_510_000);
    session.seek(500_000).expect("saut arrière à 0,5 s");
    let premier = verifier_cible(&mut session, 500_000);
    assert!((premier - 0.125).abs() <= TOLERANCE_ECHANTILLON, "trame périmée après saut arrière : {}", premier);
}

#[test]
fn critere_3_reprise_avec_start_us_positif() {
    let mkv = MkvTemporaire::creer(true);
    for &cible in &[300_510_000i64, 1_200_510_000] {
        let mut session = mkv.ouvrir(cible);
        verifier_cible(&mut session, cible);
    }
}

#[test]
fn critere_4_sauts_5_et_20_minutes_sans_derive() {
    let mkv = MkvTemporaire::creer(true);
    for &cible in &[300_000_000i64, 1_200_000_000, 300_510_000, 1_200_510_000] {
        let mut session = mkv.ouvrir(0);
        session.seek(cible).expect("saut 5/20 min");
        verifier_cible(&mut session, cible);
    }
}

#[test]
fn critere_5_mkv_sans_cues_garde_le_comportement_type() {
    let mkv = MkvTemporaire::creer(false);
    let mut session = mkv.ouvrir(0);
    let mut out = Vec::new();
    assert!(session.next_block(&mut out).expect("lecture initiale").is_some());
    session.seek(500_000).expect("saut dans le flux sans Cues");
    verifier_cible(&mut session, 500_000);
    session.seek(2_000_000_000).expect("saut hors flux sans Cues : Eos propre");
    assert_eq!(session.next_block(&mut out).expect("next_block après OutOfRange"), None);
}

#[test]
fn critere_6_non_regression_flac() {
    let chemin = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join("ZZ-TEST-s2-sine.flac");
    let mut session = AudioDecoderSession::open(File::open(chemin).expect("fixture FLAC"), 0).expect("open FLAC");
    let mut out = Vec::new();
    assert!(session.next_block(&mut out).expect("lecture FLAC").is_some());
    session.seek(100_000).expect("seek FLAC");
    let (frames, pts) = session.next_block(&mut out).expect("next FLAC").expect("bloc FLAC");
    assert!(frames > 0);
    assert!((pts - 100_000).abs() <= TOLERANCE_US, "PTS FLAC après seek : {pts}");
    assert!(out.iter().any(|s| s.abs() > 0.1), "signal FLAC muet après seek");
}

#[cfg(windows)]
#[test]
fn critere_6_non_regression_mp4_aac() {
    let chemin = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join("ZZ-TEST-s2-sine-aac.mp4");
    let mut session = AudioDecoderSession::open(File::open(chemin).expect("fixture AAC"), 0).expect("open AAC");
    let mut out = Vec::new();
    assert!(session.next_block(&mut out).expect("lecture AAC").is_some());
    session.seek(200_000).expect("seek AAC");
    let (frames, pts) = session.next_block(&mut out).expect("next AAC").expect("bloc AAC");
    assert!(frames > 0);
    assert!((pts - 200_000).abs() <= TOLERANCE_US, "PTS AAC après seek : {pts}");
    let mut loud = out.iter().any(|s| s.abs() > 0.1);
    for _ in 0..4 {
        if let Ok(Some(_)) = session.next_block(&mut out) {
            loud |= out.iter().any(|s| s.abs() > 0.1);
        }
    }
    assert!(loud, "signal AAC muet après seek");
}
