//! Trames invalides rejetées (C15 : longueur, type, version, troncature ; C16 côté contrat : bornes).
mod commun;

use commun::*;
use utsushi_ipc::limits::*;
use utsushi_ipc::*;

fn lire(octets: &[u8]) -> Result<Option<Message>, IpcError> {
    read_message(&mut &octets[..])
}

// ---- Longueur ---------------------------------------------------------------------------------

#[test]
fn given_une_longueur_superieure_a_la_borne_when_lue_then_refusee_avant_de_lire_la_charge() {
    // Seul l'en-tête est fourni : une lecture de la charge donnerait `Truncated`, pas `FrameTooLarge`.
    for len in [MAX_FRAME_LEN as u32 + 1, 1 << 20, u32::MAX] {
        let en_tete = len.to_le_bytes();
        assert_eq!(lire(&en_tete), Err(IpcError::FrameTooLarge(len as usize)), "{len}");
    }
}

#[test]
fn given_une_longueur_egale_a_la_borne_when_lue_then_la_charge_est_lue() {
    let mut frame = (MAX_FRAME_LEN as u32).to_le_bytes().to_vec();
    frame.push(99); // étiquette inconnue : preuve que la charge a bien été atteinte
    frame.extend(std::iter::repeat_n(0u8, MAX_FRAME_LEN - 1));
    assert_eq!(lire(&frame), Err(IpcError::UnknownTag(99)));
}

// 2.1 (D11) : seule la sonde peut dépasser `MAX_CONTROL_FRAME_LEN` ; tout autre message trop long est refusé dès
// la lecture de son étiquette (5 octets), avant de lire la charge et sans réserver de mémoire.
#[test]
fn given_un_message_de_controle_plus_long_que_la_borne_when_lu_then_refuse_sans_lire_la_charge() {
    for tag in (1u8..=12).filter(|tag| *tag != 3) {
        for len in [MAX_CONTROL_FRAME_LEN + 1, 4096, MAX_FRAME_LEN] {
            // L'en-tête (4 octets) et l'étiquette (1 octet) seulement : lire la charge donnerait `Truncated`.
            let mut flux = (len as u32).to_le_bytes().to_vec();
            flux.push(tag);
            assert_eq!(lire(&flux), Err(IpcError::FrameTooLarge(len)), "étiquette {tag}, longueur {len}");
        }
    }
}

#[test]
fn given_une_trame_longue_d_etiquette_inconnue_when_lue_then_refusee_sans_lire_la_charge() {
    let mut flux = (MAX_FRAME_LEN as u32).to_le_bytes().to_vec();
    flux.push(200);
    assert_eq!(lire(&flux), Err(IpcError::UnknownTag(200)));
}

#[test]
fn given_une_sonde_annoncee_plus_longue_que_son_flux_when_lue_then_truncated() {
    let mut flux = (MAX_FRAME_LEN as u32).to_le_bytes().to_vec();
    flux.push(3);
    flux.extend(std::iter::repeat_n(0u8, 1000));
    assert_eq!(lire(&flux), Err(IpcError::Truncated));
}

#[test]
fn given_une_trame_decodee_directement_when_elle_depasse_la_borne_de_son_type_then_refusee() {
    let mut trame_longue = vec![7u8]; // Eos
    trame_longue.extend(std::iter::repeat_n(0u8, MAX_CONTROL_FRAME_LEN));
    assert_eq!(decode_frame(&trame_longue), Err(IpcError::FrameTooLarge(MAX_CONTROL_FRAME_LEN + 1)));
}

#[test]
fn given_une_longueur_nulle_when_lue_then_refusee() {
    assert_eq!(lire(&0u32.to_le_bytes()), Err(IpcError::EmptyFrame));
    assert_eq!(decode_frame(&[]), Err(IpcError::EmptyFrame));
}

// ---- Type et version --------------------------------------------------------------------------

#[test]
fn given_une_etiquette_inconnue_when_lue_then_refusee() {
    for tag in [0u8, 28, 29, 100, 255] {
        assert_eq!(lire(&trame_brute(tag, &[0, 0, 0, 0])), Err(IpcError::UnknownTag(tag)));
    }
}

#[test]
fn given_une_version_inconnue_when_la_poignee_de_main_est_lue_then_refusee_avec_la_version() {
    for version in [0u16, 1, PROTOCOL_VERSION + 1, 0x0100, u16::MAX] {
        let frame = trame_brute(1, &charge_hello(version, 1));
        assert_eq!(lire(&frame), Err(IpcError::UnsupportedVersion(version)), "{version}");
    }
}

#[test]
fn given_la_version_courante_when_la_poignee_de_main_forgee_est_lue_then_acceptee() {
    let frame = trame_brute(1, &charge_hello(PROTOCOL_VERSION, 3));
    assert_eq!(lire(&frame), Ok(Some(Message::Hello { role: Role::Decode })));
}

#[test]
fn given_un_marqueur_faux_when_la_poignee_de_main_est_lue_then_refusee() {
    let mut charge = charge_hello(PROTOCOL_VERSION, 1);
    charge[0] = b'X';
    assert_eq!(lire(&trame_brute(1, &charge)), Err(IpcError::BadMagic));
}

#[test]
fn given_un_role_un_code_un_codec_ou_une_matrice_inconnus_when_decodes_then_refuses() {
    assert_eq!(lire(&trame_brute(1, &charge_hello(PROTOCOL_VERSION, 0))), Err(IpcError::InvalidField("role")));
    assert_eq!(lire(&trame_brute(1, &charge_hello(PROTOCOL_VERSION, 5))), Err(IpcError::InvalidField("role")));
    assert_eq!(lire(&trame_brute(8, &[0])), Err(IpcError::InvalidField("code")));
    assert_eq!(lire(&trame_brute(8, &[200])), Err(IpcError::InvalidField("code")));

    let mut probe = trame(&exemple(Kind::Probe));
    let codec = 4 + 1 + 1 + 8 + 1 + 4 + 4;
    probe[codec] = 77;
    assert_eq!(decode_frame(&probe[4..]), Err(IpcError::InvalidField("codec")));

    let mut pool = trame(&exemple(Kind::PoolInit));
    let matrice = 4 + 1 + 4 + 8 + 4 + 4;
    pool[matrice] = 9;
    assert_eq!(decode_frame(&pool[4..]), Err(IpcError::InvalidField("matrix")));
    pool[matrice] = 1;
    pool[matrice + 1] = 2;
    assert_eq!(decode_frame(&pool[4..]), Err(IpcError::InvalidField("full_range")));
}

// ---- Troncature et octets en trop -------------------------------------------------------------

#[test]
fn given_une_trame_tronquee_a_n_importe_quel_point_when_lue_dans_un_flux_then_truncated() {
    for msg in tous_les_exemples() {
        let frame = trame(&msg);
        for k in 1..frame.len() {
            assert_eq!(lire(&frame[..k]), Err(IpcError::Truncated), "{:?} coupé à {k}", msg.kind());
        }
        assert_eq!(lire(&frame[..0]), Ok(None), "un flux vide est une fin propre");
    }
}

#[test]
fn given_une_charge_coupee_when_decodee_sans_en_tete_then_refusee() {
    // Les octets d'un morceau d'image occupent le reste de la trame : une charge plus courte reste valide.
    for msg in tous_les_exemples().into_iter().filter(|m| m.kind() != Kind::SubtitleImageData) {
        let frame = trame(&msg);
        for k in 1..frame.len() - 4 {
            let err = decode_frame(&frame[4..4 + k]).unwrap_err();
            assert!(
                matches!(err, IpcError::Truncated | IpcError::InvalidField(_) | IpcError::TrailingBytes(_)),
                "{:?} coupé à {k} : {err:?}",
                msg.kind()
            );
        }
    }
}

#[test]
fn given_des_octets_en_trop_apres_la_charge_when_decode_then_trailing_bytes() {
    // Un morceau d'image prend tout le reste de la trame : pas d'octets en trop possibles.
    for msg in tous_les_exemples().into_iter().filter(|m| m.kind() != Kind::SubtitleImageData) {
        let mut frame = trame(&msg);
        frame.push(0);
        let len = (frame.len() - 4) as u32;
        frame[..4].copy_from_slice(&len.to_le_bytes());
        assert_eq!(lire(&frame), Err(IpcError::TrailingBytes(msg.kind())), "{:?}", msg.kind());
    }
}

#[test]
fn given_une_erreur_de_lecture_when_lue_then_io_avec_le_genre() {
    struct Casse;
    impl std::io::Read for Casse {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
    }
    assert_eq!(read_message(&mut Casse), Err(IpcError::Io(std::io::ErrorKind::BrokenPipe)));
}

// ---- Bornes (C16, côté contrat : valeurs refusées sans être utilisées) -------------------------

fn pool_avec(modif: impl FnOnce(&mut PoolInit)) -> Message {
    let mut p = exemple_pool();
    modif(&mut p);
    Message::PoolInit(p)
}

fn refuse(msg: &Message, champ: &'static str) {
    let mut out = Vec::new();
    assert_eq!(encode_frame(msg, &mut out), Err(IpcError::InvalidField(champ)), "encode {champ}");
    assert!(out.is_empty());
    assert_eq!(msg.validate(), Err(IpcError::InvalidField(champ)));
}

#[test]
fn given_un_pool_hors_bornes_when_valide_then_refuse_avec_le_champ() {
    refuse(&pool_avec(|p| p.width = 0), "width");
    refuse(&pool_avec(|p| p.height = 0), "height");
    refuse(&pool_avec(|p| p.width = MAX_DIMENSION + 1), "width");
    refuse(&pool_avec(|p| p.height = u32::MAX), "height");
    refuse(&pool_avec(|p| p.handles.clear()), "handles");
    refuse(&pool_avec(|p| p.handles = (1..=MAX_POOL_SLOTS as u64 + 1).collect()), "handles");
    refuse(&pool_avec(|p| p.handles[1] = 0), "handles");
    refuse(&pool_avec(|p| p.handles[1] = u64::MAX), "handles");
    refuse(&pool_avec(|p| p.handles[1] = u32::MAX as u64 + 1), "handles");
    refuse(&pool_avec(|p| p.handles[1] = u32::MAX as u64), "handles");
    refuse(&pool_avec(|p| p.fence = u32::MAX as u64), "fence");
    refuse(&pool_avec(|p| p.handles[2] = p.handles[0]), "handles");
    refuse(&pool_avec(|p| p.fence = 0), "fence");
    refuse(&pool_avec(|p| p.fence = p.handles[3]), "fence");
    refuse(&pool_avec(|p| p.decoder = "x".repeat(MAX_DECODER_NAME + 1)), "decoder");
    refuse(&pool_avec(|p| p.decoder.clear()), "decoder");
    refuse(&pool_avec(|p| p.decoder = "tab\t".into()), "decoder");
    refuse(&pool_avec(|p| p.decoder = "é".into()), "decoder");
}

#[test]
fn given_un_pool_aux_bornes_exactes_when_valide_then_accepte() {
    for modif in [
        (|p: &mut PoolInit| p.width = MAX_DIMENSION) as fn(&mut PoolInit),
        |p| p.height = 1,
        |p| p.handles = (1..=MAX_POOL_SLOTS as u64).collect(),
        |p| p.handles = vec![u32::MAX as u64 - 1],
        |p| p.decoder = "x".repeat(MAX_DECODER_NAME),
    ] {
        let mut p = exemple_pool();
        modif(&mut p);
        p.fence = 7777;
        assert_eq!(Message::PoolInit(p).validate(), Ok(()));
    }
}

#[test]
fn given_un_nombre_de_poignees_demesure_dans_une_trame_courte_when_decode_then_refuse_avant_de_les_lire() {
    // 255 poignées annoncées, aucune fournie : la borne est vérifiée avant toute lecture ou allocation.
    let mut frame = trame(&exemple(Kind::PoolInit));
    let compte = 4 + 1 + 4 + 8 + 4 + 4 + 1 + 1 + 1 + 4 + 1;
    frame[compte] = 255;
    frame.truncate(compte + 1);
    assert_eq!(decode_frame(&frame[4..]), Err(IpcError::InvalidField("handles")));
    frame[compte] = 0;
    assert_eq!(decode_frame(&frame[4..]), Err(IpcError::InvalidField("handles")));
}

#[test]
fn given_une_longueur_de_nom_demesuree_dans_une_trame_courte_when_decode_then_refuse_avant_de_la_lire() {
    let mut frame = trame(&exemple(Kind::PoolInit));
    let fin = frame.len() - "MFT ZZ-TEST".len() - 1;
    frame.truncate(fin);
    frame.push(255);
    assert_eq!(decode_frame(&frame[4..]), Err(IpcError::InvalidField("decoder")));
}

#[test]
fn given_un_open_hors_bornes_when_valide_then_refuse() {
    let open = |file_handle, start_us| Message::Open { epoch: 1, file_handle, start_us };
    refuse(&open(0, 0), "file_handle");
    refuse(&open(u64::MAX, 0), "file_handle");
    refuse(&open(u32::MAX as u64 + 1, 0), "file_handle");
    refuse(&open(10, -1), "start_us");
    refuse(&open(10, MAX_POSITION_US + 1), "start_us");
    refuse(&open(10, i64::MIN), "start_us");
    refuse(&open(u32::MAX as u64, 0), "file_handle"); // INVALID_HANDLE_VALUE (-1) tronqué à 32 bits
    assert_eq!(open(u32::MAX as u64 - 1, MAX_POSITION_US).validate(), Ok(()));
}

#[test]
fn given_une_sonde_hors_bornes_when_valide_then_refusee_champ_par_champ() {
    let sonde = |modif: fn(&mut ProbeInfo)| {
        let mut p = exemple_sonde();
        modif(&mut p);
        Message::Probe(p)
    };
    let video = |modif: fn(&mut VideoInfo)| {
        let mut p = exemple_sonde();
        modif(p.video.as_mut().unwrap());
        Message::Probe(p)
    };
    refuse(&sonde(|p| p.duration_ms = MAX_DURATION_MS + 1), "duration_ms");
    refuse(&video(|v| v.width = MAX_DIMENSION + 1), "width");
    refuse(&video(|v| v.height = MAX_DIMENSION + 1), "height");
    refuse(&video(|v| v.width = 0), "width");
    refuse(&video(|v| v.height = 0), "height");
    refuse(&sonde(|p| p.tracks = vec![p.tracks[0].clone(); MAX_TRACKS as usize + 1]), "tracks");
    assert_eq!(sonde(|p| p.duration_ms = MAX_DURATION_MS).validate(), Ok(()));
    // Sans piste vidéo (audio seul) : valide, ce n'est pas une erreur du contrat.
    assert_eq!(sonde(|p| p.video = None).validate(), Ok(()));
}

#[test]
fn given_un_frame_ready_ou_un_release_hors_bornes_when_valide_then_refuse() {
    let ready = |slot, fence_val, pts_us| Message::FrameReady { epoch: 1, slot, fence_val, pts_us };
    refuse(&ready(MAX_POOL_SLOTS as u32, 1, 0), "slot");
    refuse(&ready(u32::MAX, 1, 0), "slot");
    refuse(&ready(0, 0, 0), "fence_val");
    refuse(&ready(0, 1, MAX_POSITION_US + 1), "pts_us");
    refuse(&ready(0, 1, -MAX_POSITION_US - 1), "pts_us");
    refuse(&ready(0, 1, i64::MIN), "pts_us");
    assert_eq!(ready(MAX_POOL_SLOTS as u32 - 1, u64::MAX, -MAX_POSITION_US).validate(), Ok(()));

    refuse(&Message::FrameRelease { epoch: 1, slot: MAX_POOL_SLOTS as u32, fence_val: 1 }, "slot");
    refuse(&Message::FrameRelease { epoch: 1, slot: 0, fence_val: 0 }, "fence_val");
}

#[test]
fn given_une_trame_forgee_hors_bornes_when_decodee_then_meme_refus_que_a_l_encodage() {
    // frame_ready : slot = 16
    let mut charge = Vec::new();
    charge.extend_from_slice(&1u32.to_le_bytes());
    charge.extend_from_slice(&(MAX_POOL_SLOTS as u32).to_le_bytes());
    charge.extend_from_slice(&1u64.to_le_bytes());
    charge.extend_from_slice(&0i64.to_le_bytes());
    assert_eq!(lire(&trame_brute(5, &charge)), Err(IpcError::InvalidField("slot")));
}

#[test]
fn given_un_encodage_refuse_when_le_tampon_contenait_deja_des_octets_then_il_est_rendu_intact() {
    let mut out = vec![1, 2, 3];
    let mauvais = Message::Open { epoch: 1, file_handle: 0, start_us: 0 };
    assert!(encode_frame(&mauvais, &mut out).is_err());
    assert_eq!(out, vec![1, 2, 3]);
}
