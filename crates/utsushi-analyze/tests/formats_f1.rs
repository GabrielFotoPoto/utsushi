//! Sonde multi-conteneurs (sous-lot F.1 : CF1, CF2, CF3). Données fictives uniquement (`ZZ-TEST-*`).
mod commun;

use std::fs;
use std::io::Cursor;
use std::time::{Duration, Instant};

use commun::assert_contract;
use utsushi_analyze::corpus::{concat, container, mvhd_v0, reference_file, video_trak};
use utsushi_analyze::{ProbeError, probe};
use utsushi_ipc::{Container, ErrorCode, ProbeInfo};

fn sonde(bytes: &[u8]) -> Result<ProbeInfo, ProbeError> {
    probe(Cursor::new(bytes.to_vec()))
}

/// Exécute jusqu'à 5 essais `(résultat, durée)`, vérifie le résultat à chaque passage et s'arrête dès qu'une passe
/// tient dans 100 ms ; échoue avec la meilleure mesure si toutes dépassent la borne.
fn mesurer_sous_100ms<T>(
    mut essai: impl FnMut() -> (T, Duration),
    mut verifier: impl FnMut(&T),
) -> Result<Duration, String> {
    const LIMITE: Duration = Duration::from_millis(100);
    const ESSAIS: usize = 5;
    let mut meilleure = Duration::MAX;
    for _ in 0..ESSAIS {
        let (resultat, duree) = essai();
        verifier(&resultat);
        meilleure = meilleure.min(duree);
        if duree <= LIMITE {
            return Ok(duree);
        }
    }
    Err(format!("trop lent : meilleure mesure {meilleure:?} sur {ESSAIS} essais (limite {LIMITE:?})"))
}

#[test]
fn given_une_premiere_mesure_lente_puis_une_rapide_when_on_mesure_sous_100ms_then_la_plus_courte_est_retenue() {
    let durees = [Duration::from_millis(150), Duration::from_millis(90), Duration::from_millis(40)];
    let mut essais = 0usize;
    let mut verifies = 0usize;
    let mesure = mesurer_sous_100ms(
        || {
            let duree = durees[essais];
            essais += 1;
            ((), duree)
        },
        |_| verifies += 1,
    )
    .expect("une passe sous 100 ms");
    assert_eq!(mesure, Duration::from_millis(90));
    assert_eq!(essais, 2);
    assert_eq!(verifies, 2);
}

#[test]
fn given_toutes_les_mesures_lentes_when_on_mesure_sous_100ms_then_echec_avec_la_meilleure_mesure() {
    let durees = [
        Duration::from_millis(140),
        Duration::from_millis(135),
        Duration::from_millis(101),
        Duration::from_millis(150),
        Duration::from_millis(120),
    ];
    let mut essais = 0usize;
    let mut verifies = 0usize;
    let err = mesurer_sous_100ms(
        || {
            let duree = durees[essais];
            essais += 1;
            ((), duree)
        },
        |_| verifies += 1,
    )
    .expect_err("toutes les mesures dépassent 100 ms");
    assert_eq!(essais, 5);
    assert_eq!(verifies, 5);
    assert!(err.contains("meilleure mesure 101ms"), "{err}");
}

/// Construit un en-tête EBML minimal valide avec le `DocType` demandé (`"matroska"` ou `"webm"`).
fn ebml_header(doctype: &[u8]) -> Vec<u8> {
    // DocType element : ID 0x42 0x82, taille VINT 1 octet (0x80 | len), payload.
    assert!(doctype.len() < 127);
    let mut body = vec![0x42, 0x82, 0x80 | (doctype.len() as u8)];
    body.extend_from_slice(doctype);
    let mut out = vec![0x1A, 0x45, 0xDF, 0xA3, 0x80 | (body.len() as u8)];
    out.extend_from_slice(&body);
    out
}

/// Construit un conteneur `ftyp` avec la marque majeure donnée (ex. `b"qt  "` pour MOV).
fn ftyp_brand(brand: &[u8; 4]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(12);
    payload.extend_from_slice(brand);
    payload.extend_from_slice(&0u32.to_be_bytes());
    payload.extend_from_slice(brand);
    let len = (8 + payload.len()) as u32;
    let mut out = len.to_be_bytes().to_vec();
    out.extend_from_slice(b"ftyp");
    out.extend_from_slice(&payload);
    out
}

// --- CF1 : détection par signature (jamais par extension) ------------------------------------------

#[test]
fn given_a_mkv_file_renamed_to_mp4_when_probed_then_identified_as_matroska_by_ebml_signature() {
    let dir = std::env::temp_dir().join(format!("utsushi-f1-cf1-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("dossier temporaire");
    let path = dir.join("ZZ-TEST-clip.mp4");
    let mut mkv = ebml_header(b"matroska");
    // Un Segment minimal vide (ID 0x18538067, taille 0 -> 0x80).
    mkv.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x80]);
    fs::write(&path, &mkv).expect("ecriture fichier fictif");

    let file = fs::File::open(&path).expect("ouverture poignée lecture seule");
    let info = probe(file).expect("sonde EBML valide");
    let _ = fs::remove_dir_all(&dir);

    assert_eq!(info.container, Container::Mkv);
    assert_contract(&info);
}

#[test]
fn given_every_known_container_signature_when_probed_then_each_container_is_identified() {
    // MP4
    let mp4 = sonde(&reference_file()).expect("MP4");
    assert_eq!(mp4.container, Container::Mp4);
    assert_contract(&mp4);

    // MOV (QuickTime)
    let mov_bytes =
        concat(&[&ftyp_brand(b"qt  "), &container(b"moov", &[&mvhd_v0(1000, 2000), &video_trak(b"avc1", 640, 360)])]);
    let mov = sonde(&mov_bytes).expect("MOV");
    assert_eq!(mov.container, Container::Mov);
    assert_contract(&mov);

    // MKV
    let mkv = sonde(&ebml_header(b"matroska")).expect("MKV");
    assert_eq!(mkv.container, Container::Mkv);
    assert_contract(&mkv);

    // WebM
    let webm = sonde(&ebml_header(b"webm")).expect("WebM");
    assert_eq!(webm.container, Container::WebM);
    assert_contract(&webm);

    // OGG (page minimale de 27 octets, version 0)
    let mut ogg = vec![0u8; 27];
    ogg[..4].copy_from_slice(b"OggS");
    let ogg_info = sonde(&ogg).expect("OGG");
    assert_eq!(ogg_info.container, Container::Ogg);
    assert_contract(&ogg_info);

    // WAV (RIFF + taille + WAVE)
    let mut wav = b"RIFF\x24\x00\x00\x00WAVE".to_vec();
    wav.extend_from_slice(&[0u8; 32]);
    let wav_info = sonde(&wav).expect("WAV");
    assert_eq!(wav_info.container, Container::Wav);
    assert_contract(&wav_info);

    // FLAC (fLaC + bloc STREAMINFO last=1 type=0 len=34 + 34 octets)
    let mut flac = b"fLaC".to_vec();
    flac.extend_from_slice(&[0x80, 0x00, 0x00, 34]);
    flac.extend_from_slice(&[0u8; 34]);
    let flac_info = sonde(&flac).expect("FLAC");
    assert_eq!(flac_info.container, Container::Flac);
    assert_contract(&flac_info);

    // MP3 avec en-tête ID3v2.3 (taille synchsafe = 0)
    let id3 = b"ID3\x03\x00\x00\x00\x00\x00\x00\xFF\xFB\x90\x00";
    let mp3_id3 = sonde(id3).expect("MP3 ID3");
    assert_eq!(mp3_id3.container, Container::Mp3);
    assert_contract(&mp3_id3);

    // MP3 brut (trame MPEG-1 Layer III 128 kbps 44.1 kHz)
    let mp3_raw = sonde(&[0xFF, 0xFB, 0x90, 0x00, 0x00, 0x00, 0x00, 0x00]).expect("MP3 brut");
    assert_eq!(mp3_raw.container, Container::Mp3);
    assert_contract(&mp3_raw);

    // AVI (RIFF + taille + AVI )
    let mut avi = b"RIFF\x24\x00\x00\x00AVI ".to_vec();
    avi.extend_from_slice(&[0u8; 32]);
    let avi_info = sonde(&avi).expect("AVI");
    assert_eq!(avi_info.container, Container::Avi);
    assert_contract(&avi_info);

    // MPEG-TS (paquets 188 octets avec 0x47)
    let mut ts = vec![0u8; 188 * 3];
    ts[0] = 0x47;
    ts[188] = 0x47;
    ts[376] = 0x47;
    let ts_info = sonde(&ts).expect("MPEG-TS");
    assert_eq!(ts_info.container, Container::MpegTs);
    assert_contract(&ts_info);

    // M2TS (paquets 192 octets avec 0x47 à l'offset 4)
    let mut m2ts = vec![0u8; 192 * 2];
    m2ts[4] = 0x47;
    m2ts[196] = 0x47;
    let m2ts_info = sonde(&m2ts).expect("M2TS");
    assert_eq!(m2ts_info.container, Container::MpegTs);
    assert_contract(&m2ts_info);
}

// --- CF2 : fichiers bruités ou tronqués ------------------------------------------------------------

#[test]
fn given_random_or_truncated_mkv_when_probed_then_typed_error_without_panic() {
    // Bruit pseudo-aléatoire déterministe (SplitMix64)
    let mut state: u64 = 0x000F_1CF2_0001;
    let mut noise = vec![0u8; 1024];
    for byte in &mut noise {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        *byte = (z ^ (z >> 31)) as u8;
    }
    let err = sonde(&noise).unwrap_err();
    assert!(matches!(err.code(), ErrorCode::UnsupportedFormat | ErrorCode::CorruptMedia), "{err:?}");

    // MKV tronqué à 12 octets (au milieu de l'en-tête EBML)
    let full = ebml_header(b"matroska");
    let truncated = &full[..12.min(full.len())];
    let err = sonde(truncated).unwrap_err();
    assert!(matches!(err.code(), ErrorCode::UnsupportedFormat | ErrorCode::CorruptMedia), "{err:?}");

    // En-têtes tronqués pour OGG, WAV, FLAC, ID3, AVI
    for bad in [
        &b"OggS\x00\x00\x00\x00"[..],
        &b"RIFF\x10\x00\x00\x00"[..],
        &b"fLaC\x80\x00\x00\x22\x00\x00"[..],
        &b"ID3\x03\x00\x00"[..],
    ] {
        let err = sonde(bad).unwrap_err();
        assert_eq!(err.code(), ErrorCode::CorruptMedia, "{bad:?} -> {err:?}");
    }
}

// --- CF3 : budgets EBML (10 Gio, profondeur 128 > 32, index > 8 Mio / 100 000 entrées) ------------

#[test]
fn given_ebml_element_claiming_10_gib_when_probed_then_rejected_within_100ms() {
    let mut data = ebml_header(b"matroska");
    // Segment (0x18538067) avec taille VINT 8 octets = 10 Gio (0x0100_0002_8000_0000)
    data.extend_from_slice(&[0x18, 0x53, 0x80, 0x67]);
    let ten_gib: u64 = 10 * 1024 * 1024 * 1024;
    let vint8 = 0x0100_0000_0000_0000u64 | ten_gib;
    data.extend_from_slice(&vint8.to_be_bytes());
    data.extend_from_slice(&[0u8; 32]);

    mesurer_sous_100ms(
        || {
            let start = Instant::now();
            let result = sonde(&data);
            (result, start.elapsed())
        },
        |result| {
            let err = result.as_ref().expect_err("sonde doit refuser");
            assert!(matches!(err.code(), ErrorCode::LimitExceeded | ErrorCode::CorruptMedia), "{err:?}");
        },
    )
    .unwrap_or_else(|err| panic!("{err}"));
}

#[test]
fn given_ebml_nested_128_levels_deep_when_probed_then_rejected_with_limit_exceeded_within_100ms() {
    let mut data = ebml_header(b"matroska");
    // 128 éléments maîtres imbriqués (TrackEntry 0xAE de taille inconnue 0xFF, ou taille couvrant le reste).
    let depth: usize = 128;
    for level in 0..depth {
        let remaining = (depth - 1 - level) * 3;
        data.push(0xAE);
        // Taille VINT sur 2 octets : 0x4000 | remaining
        let vint2 = 0x4000u16 | (remaining as u16);
        data.extend_from_slice(&vint2.to_be_bytes());
    }

    mesurer_sous_100ms(
        || {
            let start = Instant::now();
            let result = sonde(&data);
            (result, start.elapsed())
        },
        |result| {
            let err = result.as_ref().expect_err("LimitExceeded attendu");
            assert_eq!(err.code(), ErrorCode::LimitExceeded, "{err:?}");
        },
    )
    .unwrap_or_else(|err| panic!("{err}"));
}

#[test]
fn given_ebml_cues_index_over_8_mib_when_probed_then_rejected_with_limit_exceeded_within_100ms() {
    let mut data = ebml_header(b"matroska");
    // Segment taille inconnue (0x01FFFFFFFFFFFFFF)
    data.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
    // Cues (0x1C53BB6B) annonçant 9 Mio (> 8 Mio)
    data.extend_from_slice(&[0x1C, 0x53, 0xBB, 0x6B]);
    let nine_mib: u32 = 9 * 1024 * 1024;
    let vint4 = 0x1000_0000u32 | nine_mib;
    data.extend_from_slice(&vint4.to_be_bytes());
    data.extend_from_slice(&[0u8; 32]);

    mesurer_sous_100ms(
        || {
            let start = Instant::now();
            let result = sonde(&data);
            (result, start.elapsed())
        },
        |result| {
            let err = result.as_ref().expect_err("IndexTooLarge attendu");
            assert_eq!(err, &ProbeError::IndexTooLarge);
            assert_eq!(err.code(), ErrorCode::LimitExceeded, "{err:?}");
        },
    )
    .unwrap_or_else(|err| panic!("{err}"));
}

#[test]
fn given_ebml_cues_after_cluster_over_8_mib_when_probed_then_rejected_with_index_too_large() {
    let mut data = ebml_header(b"matroska");
    // Segment taille inconnue
    data.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
    // Cluster (0x1F43B675) de 32 octets avant les Cues
    data.extend_from_slice(&[0x1F, 0x43, 0xB6, 0x75, 0xA0]);
    data.extend_from_slice(&[0u8; 32]);
    // Cues (0x1C53BB6B) après le Cluster annonçant 9 Mio (> 8 Mio)
    data.extend_from_slice(&[0x1C, 0x53, 0xBB, 0x6B]);
    let nine_mib: u32 = 9 * 1024 * 1024;
    let vint4 = 0x1000_0000u32 | nine_mib;
    data.extend_from_slice(&vint4.to_be_bytes());
    data.extend_from_slice(&[0u8; 32]);

    mesurer_sous_100ms(
        || {
            let start = Instant::now();
            let result = sonde(&data);
            (result, start.elapsed())
        },
        |result| {
            let err = result.as_ref().expect_err("IndexTooLarge attendu");
            assert_eq!(err, &ProbeError::IndexTooLarge);
            assert_eq!(err.code(), ErrorCode::LimitExceeded);
        },
    )
    .unwrap_or_else(|err| panic!("{err}"));
}

#[test]
fn given_ebml_cues_after_cluster_over_100000_entries_when_probed_then_rejected_with_index_too_large() {
    let mut data = ebml_header(b"matroska");
    // Segment taille inconnue
    data.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
    // Cluster (0x1F43B675) de 16 octets avant les Cues
    data.extend_from_slice(&[0x1F, 0x43, 0xB6, 0x75, 0x90]);
    data.extend_from_slice(&[0u8; 16]);
    // Cues (0x1C53BB6B) contenant 100 001 CuePoint minimaux ([0xBB, 0x80] = 2 octets chacun, ~200 Kio <= 8 Mio)
    let entries: u32 = 100_001;
    let cues_size = entries * 2;
    data.extend_from_slice(&[0x1C, 0x53, 0xBB, 0x6B]);
    let vint4 = 0x1000_0000u32 | cues_size;
    data.extend_from_slice(&vint4.to_be_bytes());
    data.reserve(cues_size as usize);
    for _ in 0..entries {
        data.extend_from_slice(&[0xBB, 0x80]);
    }

    mesurer_sous_100ms(
        || {
            let start = Instant::now();
            let result = sonde(&data);
            (result, start.elapsed())
        },
        |result| {
            let err = result.as_ref().expect_err("IndexTooLarge attendu");
            assert_eq!(err, &ProbeError::IndexTooLarge);
            assert_eq!(err.code(), ErrorCode::LimitExceeded);
        },
    )
    .unwrap_or_else(|err| panic!("{err}"));
}

#[test]
fn given_ebml_cues_after_cluster_within_limits_when_probed_then_mkv_accepted() {
    let mut data = ebml_header(b"matroska");
    data.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
    data.extend_from_slice(&[0x1F, 0x43, 0xB6, 0x75, 0x90]);
    data.extend_from_slice(&[0u8; 16]);
    // 3 000 CuePoint (> MAX_EBML_ELEMENTS 2048, <= MAX_INDEX_ENTRIES 100 000)
    let entries: u32 = 3_000;
    let cues_size = entries * 2;
    data.extend_from_slice(&[0x1C, 0x53, 0xBB, 0x6B]);
    let vint4 = 0x1000_0000u32 | cues_size;
    data.extend_from_slice(&vint4.to_be_bytes());
    for _ in 0..entries {
        data.extend_from_slice(&[0xBB, 0x80]);
    }

    mesurer_sous_100ms(
        || {
            let start = Instant::now();
            let result = sonde(&data);
            (result, start.elapsed())
        },
        |result| {
            let info = result.as_ref().expect("MKV avec Cues dans les bornes");
            assert_eq!(info.container, Container::Mkv);
        },
    )
    .unwrap_or_else(|err| panic!("{err}"));
}

/// Construit un `SeekHead` (0x114D9B74) contenant une unique entrée `Seek` vers `(target_id, rel_pos)`.
fn ebml_seek_head_to(target_id: [u8; 4], rel_pos: u64) -> Vec<u8> {
    let mut seek_body = Vec::new();
    // SeekID (0x53AB), taille 4 (0x84)
    seek_body.extend_from_slice(&[0x53, 0xAB, 0x84]);
    seek_body.extend_from_slice(&target_id);
    // SeekPosition (0x53AC), taille 8 (0x88)
    seek_body.extend_from_slice(&[0x53, 0xAC, 0x88]);
    seek_body.extend_from_slice(&rel_pos.to_be_bytes());
    let mut seek = Vec::new();
    // Seek (0x4DBB)
    seek.extend_from_slice(&[0x4D, 0xBB, 0x80 | (seek_body.len() as u8)]);
    seek.extend_from_slice(&seek_body);
    let mut out = Vec::new();
    out.extend_from_slice(&[0x11, 0x4D, 0x9B, 0x74, 0x80 | (seek.len() as u8)]);
    out.extend_from_slice(&seek);
    out
}

#[test]
fn given_valid_mkv_with_many_clusters_and_seekhead_when_probed_then_accepted_as_mkv_not_limit_exceeded() {
    let mut data = ebml_header(b"matroska");
    // Segment taille inconnue
    data.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
    let seek_head_template = ebml_seek_head_to([0x1C, 0x53, 0xBB, 0x6B], 0);
    // 2 500 Clusters (> MAX_EBML_ELEMENTS = 2048), comme un MKV produit par ffmpeg ou mkvmerge.
    let cluster = [0x1F, 0x43, 0xB6, 0x75, 0x84, 0xE7, 0x81, 0x00, 0x00];
    let cues_rel_pos = (seek_head_template.len() + 2_500 * cluster.len()) as u64;
    let seek_head = ebml_seek_head_to([0x1C, 0x53, 0xBB, 0x6B], cues_rel_pos);
    data.extend_from_slice(&seek_head);
    for _ in 0..2_500 {
        data.extend_from_slice(&cluster);
    }
    // Cues valides en fin de fichier (10 CuePoint).
    data.extend_from_slice(&[0x1C, 0x53, 0xBB, 0x6B, 0x80 | 20]);
    for _ in 0..10 {
        data.extend_from_slice(&[0xBB, 0x80]);
    }

    mesurer_sous_100ms(
        || {
            let start = Instant::now();
            let result = sonde(&data);
            (result, start.elapsed())
        },
        |result| {
            let info = result.as_ref().expect("MKV valide à > 2048 clusters ne doit pas renvoyer LimitExceeded");
            assert_eq!(info.container, Container::Mkv);
        },
    )
    .unwrap_or_else(|err| panic!("{err}"));
}

#[test]
fn given_valid_mkv_with_many_clusters_without_seekhead_when_probed_then_accepted_as_mkv() {
    let mut data = ebml_header(b"matroska");
    data.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
    let cluster = [0x1F, 0x43, 0xB6, 0x75, 0x84, 0xE7, 0x81, 0x00, 0x00];
    for _ in 0..2_500 {
        data.extend_from_slice(&cluster);
    }

    mesurer_sous_100ms(
        || {
            let start = Instant::now();
            let result = sonde(&data);
            (result, start.elapsed())
        },
        |result| {
            let info = result.as_ref().expect("MKV valide sans SeekHead à > 2048 clusters");
            assert_eq!(info.container, Container::Mkv);
        },
    )
    .unwrap_or_else(|err| panic!("{err}"));
}

#[test]
fn given_mkv_with_many_clusters_and_oversized_cues_via_seekhead_when_probed_then_rejected_with_index_too_large() {
    let mut data = ebml_header(b"matroska");
    data.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
    let seek_head_template = ebml_seek_head_to([0x1C, 0x53, 0xBB, 0x6B], 0);
    let cluster = [0x1F, 0x43, 0xB6, 0x75, 0x84, 0xE7, 0x81, 0x00, 0x00];
    let cues_rel_pos = (seek_head_template.len() + 2_500 * cluster.len()) as u64;
    data.extend_from_slice(&ebml_seek_head_to([0x1C, 0x53, 0xBB, 0x6B], cues_rel_pos));
    for _ in 0..2_500 {
        data.extend_from_slice(&cluster);
    }
    // Cues hors bornes (9 Mio > MAX_INDEX_BYTES) en fin de fichier : toujours refusé.
    data.extend_from_slice(&[0x1C, 0x53, 0xBB, 0x6B]);
    let nine_mib: u32 = 9 * 1024 * 1024;
    let vint4 = 0x1000_0000u32 | nine_mib;
    data.extend_from_slice(&vint4.to_be_bytes());
    data.extend_from_slice(&[0u8; 32]);

    mesurer_sous_100ms(
        || {
            let start = Instant::now();
            let result = sonde(&data);
            (result, start.elapsed())
        },
        |result| {
            let err = result.as_ref().expect_err("IndexTooLarge attendu");
            assert_eq!(err, &ProbeError::IndexTooLarge);
            assert_eq!(err.code(), ErrorCode::LimitExceeded);
        },
    )
    .unwrap_or_else(|err| panic!("{err}"));
}

#[test]
fn given_ebml_with_over_2048_metadata_elements_when_probed_then_rejected_with_limit_exceeded() {
    let mut data = ebml_header(b"matroska");
    data.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
    // 2 100 éléments Void (0xEC, taille 0) : hors bornes MAX_EBML_ELEMENTS.
    for _ in 0..2_100 {
        data.extend_from_slice(&[0xEC, 0x80]);
    }

    let err = sonde(&data).unwrap_err();
    assert_eq!(err, ProbeError::TooManyBoxes);
    assert_eq!(err.code(), ErrorCode::LimitExceeded);
}

/// Construit un bloc `Cues` (0x1C53BB6B) déclarant 9 Mio (> `MAX_INDEX_BYTES`).
fn hostile_oversized_cues() -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&[0x1C, 0x53, 0xBB, 0x6B]);
    let nine_mib: u32 = 9 * 1024 * 1024;
    let vint4 = 0x1000_0000u32 | nine_mib;
    out.extend_from_slice(&vint4.to_be_bytes());
    out.extend_from_slice(&[0u8; 32]);
    out
}

#[test]
fn given_mkv_with_hostile_cues_after_16_and_2500_clusters_without_seekhead_when_probed_then_rejected() {
    let cluster = [0x1F, 0x43, 0xB6, 0x75, 0x84, 0xE7, 0x81, 0x00, 0x00];
    for count in [16usize, 2_500usize] {
        let mut data = ebml_header(b"matroska");
        data.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
        for _ in 0..count {
            data.extend_from_slice(&cluster);
        }
        data.extend_from_slice(&hostile_oversized_cues());

        mesurer_sous_100ms(
            || {
                let start = Instant::now();
                let result = sonde(&data);
                (result, start.elapsed())
            },
            |result| {
                let err = result.as_ref().expect_err("Cues hostiles attendues");
                assert_eq!(err, &ProbeError::IndexTooLarge, "Cues hostiles apres {count} clusters sans SeekHead");
                assert_eq!(err.code(), ErrorCode::LimitExceeded);
            },
        )
        .unwrap_or_else(|err| panic!("{err}"));
    }
}

#[test]
fn given_mkv_with_lying_seekhead_out_of_file_and_hostile_cues_when_probed_then_rejected() {
    let cluster = [0x1F, 0x43, 0xB6, 0x75, 0x84, 0xE7, 0x81, 0x00, 0x00];
    let mut data = ebml_header(b"matroska");
    data.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
    // SeekHead menteur : offset hors fichier.
    data.extend_from_slice(&ebml_seek_head_to([0x1C, 0x53, 0xBB, 0x6B], 0x00FF_FFFF_FFFF));
    for _ in 0..2_500 {
        data.extend_from_slice(&cluster);
    }
    data.extend_from_slice(&hostile_oversized_cues());

    let err = sonde(&data).unwrap_err();
    assert_eq!(err, ProbeError::IndexTooLarge);
    assert_eq!(err.code(), ErrorCode::LimitExceeded);
}

#[test]
fn given_mkv_with_lying_seekhead_wrong_type_and_hostile_cues_when_probed_then_rejected() {
    let cluster = [0x1F, 0x43, 0xB6, 0x75, 0x84, 0xE7, 0x81, 0x00, 0x00];
    let mut data = ebml_header(b"matroska");
    data.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
    let seek_head_len = ebml_seek_head_to([0x1C, 0x53, 0xBB, 0x6B], 0).len();
    // SeekHead menteur : pointe vers un Void (0xEC) apres les Clusters, pas vers Cues.
    let void_rel_pos = (seek_head_len + 2_500 * cluster.len()) as u64;
    data.extend_from_slice(&ebml_seek_head_to([0x1C, 0x53, 0xBB, 0x6B], void_rel_pos));
    for _ in 0..2_500 {
        data.extend_from_slice(&cluster);
    }
    data.extend_from_slice(&[0xEC, 0x80]);
    data.extend_from_slice(&hostile_oversized_cues());

    let err = sonde(&data).unwrap_err();
    assert_eq!(err, ProbeError::IndexTooLarge);
    assert_eq!(err.code(), ErrorCode::LimitExceeded);
}

#[test]
fn given_mkv_with_duplicate_cues_after_valid_first_when_probed_then_rejected() {
    let cluster = [0x1F, 0x43, 0xB6, 0x75, 0x84, 0xE7, 0x81, 0x00, 0x00];
    let mut data = ebml_header(b"matroska");
    data.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
    let seek_head_len = ebml_seek_head_to([0x1C, 0x53, 0xBB, 0x6B], 0).len();
    // Premier Cues valide cible par SeekHead, suivi de Clusters puis d'un doublon Cues hors budget.
    let first_cues_rel = (seek_head_len + 16 * cluster.len()) as u64;
    data.extend_from_slice(&ebml_seek_head_to([0x1C, 0x53, 0xBB, 0x6B], first_cues_rel));
    for _ in 0..16 {
        data.extend_from_slice(&cluster);
    }
    data.extend_from_slice(&[0x1C, 0x53, 0xBB, 0x6B, 0x82, 0xBB, 0x80]);
    for _ in 0..2_500 {
        data.extend_from_slice(&cluster);
    }
    data.extend_from_slice(&hostile_oversized_cues());

    let err = sonde(&data).unwrap_err();
    assert_eq!(err, ProbeError::IndexTooLarge);
    assert_eq!(err.code(), ErrorCode::LimitExceeded);
}

#[test]
fn given_mkv_with_more_than_16384_clusters_when_probed_then_rejected_with_limit_exceeded() {
    let cluster = [0x1F, 0x43, 0xB6, 0x75, 0x84, 0xE7, 0x81, 0x00, 0x00];
    let mut data = ebml_header(b"matroska");
    data.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
    for _ in 0..16_385 {
        data.extend_from_slice(&cluster);
    }

    let err = sonde(&data).unwrap_err();
    assert_eq!(err, ProbeError::TooManyBoxes);
    assert_eq!(err.code(), ErrorCode::LimitExceeded);
}

#[test]
fn given_mkv_with_unknown_size_cluster_followed_by_hostile_cues_when_probed_then_rejected() {
    let mut data = ebml_header(b"matroska");
    // Segment taille inconnue
    data.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
    // Cluster de taille inconnue suivi de Cues hors budget (9 Mio)
    data.extend_from_slice(&[0x1F, 0x43, 0xB6, 0x75, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
    data.extend_from_slice(&hostile_oversized_cues());

    mesurer_sous_100ms(
        || {
            let start = Instant::now();
            let result = sonde(&data);
            (result, start.elapsed())
        },
        |result| {
            let err = result.as_ref().expect_err("InvalidBoxSize attendu");
            assert_eq!(err, &ProbeError::InvalidBoxSize);
            assert_eq!(err.code(), ErrorCode::CorruptMedia);
        },
    )
    .unwrap_or_else(|err| panic!("{err}"));
}

#[test]
fn given_mkv_with_unknown_size_cluster_followed_by_data_when_probed_then_rejected() {
    let mut data = ebml_header(b"matroska");
    data.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
    // Cluster de taille inconnue suivi de données quelconques (ex. Timestamp 0xE7 0x81 0x00)
    data.extend_from_slice(&[0x1F, 0x43, 0xB6, 0x75, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
    data.extend_from_slice(&[0xE7, 0x81, 0x00]);

    let err = sonde(&data).unwrap_err();
    assert_eq!(err, ProbeError::InvalidBoxSize);
    assert_eq!(err.code(), ErrorCode::CorruptMedia);
}

#[test]
fn given_mkv_with_unknown_size_cluster_at_end_of_file_or_segment_when_probed_then_accepted() {
    // 1) Cluster de taille inconnue jusqu'à la fin du fichier (Segment de taille inconnue)
    let mut eof_mkv = ebml_header(b"matroska");
    eof_mkv.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
    eof_mkv.extend_from_slice(&[0x1F, 0x43, 0xB6, 0x75, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
    let info = sonde(&eof_mkv).expect("Cluster taille inconnue en fin de fichier accepté");
    assert_eq!(info.container, Container::Mkv);

    // 2) Cluster de taille inconnue jusqu'à la fin d'un Segment de taille connue (12 octets)
    let mut seg_mkv = ebml_header(b"matroska");
    seg_mkv.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x80 | 12]);
    seg_mkv.extend_from_slice(&[0x1F, 0x43, 0xB6, 0x75, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
    let info_seg = sonde(&seg_mkv).expect("Cluster taille inconnue en fin de Segment accepté");
    assert_eq!(info_seg.container, Container::Mkv);
}
