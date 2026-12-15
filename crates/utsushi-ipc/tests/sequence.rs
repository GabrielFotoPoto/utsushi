//! Automate d'états : messages valides mais hors séquence, épochs, pool, fence (C15, C16 côté contrat).
mod commun;

use commun::*;
use utsushi_ipc::limits::*;
use utsushi_ipc::*;

// ---- Aides ------------------------------------------------------------------------------------

fn hello_fils(peer: Peer) -> Message {
    Message::Hello { role: if peer == Peer::Analyze { Role::Analyze } else { Role::Decode } }
}

fn open(epoch: u32) -> Message {
    Message::Open { epoch, file_handle: 0x1A4, start_us: 0 }
}

fn seek(epoch: u32) -> Message {
    Message::Seek { epoch, mode: SeekMode::Precise, target_us: 5_000_000 }
}

fn pool(epoch: u32, n: usize) -> Message {
    Message::PoolInit(PoolInit {
        epoch,
        handles: (1..=n as u64).map(|i| 0x200 + 4 * i).collect(),
        fence: 0x900,
        ..exemple_pool()
    })
}

fn ready(epoch: u32, slot: u32, fence_val: u64) -> Message {
    Message::FrameReady { epoch, slot, fence_val, pts_us: 40_000 * fence_val as i64 }
}

fn release(epoch: u32, slot: u32, fence_val: u64) -> Message {
    Message::FrameRelease { epoch, slot, fence_val }
}

/// Mène une session jusqu'à l'état demandé, par le chemin légitime.
fn session_en(peer: Peer, etat: State) -> Session {
    let mut s = Session::new(peer);
    let etapes: Vec<(bool, Message)> = match (peer, etat) {
        (_, State::AwaitMainHello) => vec![],
        (_, State::AwaitPeerHello) => vec![(true, Message::Hello { role: Role::Main })],
        (_, State::Idle) => vec![(true, Message::Hello { role: Role::Main }), (false, hello_fils(peer))],
        (Peer::Analyze, State::AwaitProbe) => {
            vec![(true, Message::Hello { role: Role::Main }), (false, hello_fils(peer)), (true, open(1))]
        }
        (Peer::Analyze, State::Done) => vec![
            (true, Message::Hello { role: Role::Main }),
            (false, hello_fils(peer)),
            (true, open(1)),
            (false, exemple(Kind::Probe)),
        ],
        (Peer::Decode, State::AwaitPoolInit) => {
            vec![(true, Message::Hello { role: Role::Main }), (false, hello_fils(peer)), (true, open(1))]
        }
        (Peer::Decode, State::Streaming) => vec![
            (true, Message::Hello { role: Role::Main }),
            (false, hello_fils(peer)),
            (true, open(1)),
            (false, pool(1, 5)),
        ],
        (Peer::Decode, State::EndOfStream) => vec![
            (true, Message::Hello { role: Role::Main }),
            (false, hello_fils(peer)),
            (true, open(1)),
            (false, pool(1, 5)),
            (false, Message::Eos { epoch: 1 }),
        ],
        (_, State::Closed) => vec![(false, Message::Error { code: ErrorCode::Internal })],
        (p, e) => panic!("état {e:?} sans objet pour {p:?}"),
    };
    for (vers_le_fils, msg) in etapes {
        if vers_le_fils {
            s.send(&msg).unwrap();
        } else {
            s.receive(&msg).unwrap();
        }
    }
    assert_eq!(s.state(), etat);
    s
}

fn decodeur() -> Session {
    session_en(Peer::Decode, State::Streaming)
}

fn est_hors_sequence(r: &Result<impl Sized, IpcError>) -> bool {
    matches!(r, Err(IpcError::OutOfSequence { .. } | IpcError::WrongDirection(_) | IpcError::SessionClosed))
}

// ---- Table des transitions --------------------------------------------------------------------

#[derive(Debug, PartialEq)]
enum Attendu {
    Accepte,
    /// Message valide mais refusé par la séquence ou la direction.
    HorsSequence,
    /// Message de la bonne famille pour l'état, mais refusé pour son contenu (épisode précis testé ailleurs).
    Contenu,
}

fn attendu_envoi(peer: Peer, etat: State, kind: Kind) -> Attendu {
    use Attendu::*;
    match kind {
        Kind::Hello if etat == State::AwaitMainHello => Accepte,
        Kind::Open if etat == State::Idle => Accepte,
        // Un seul `Open` par session : un déplacement est un `Seek` (époque contrôlée : « Contenu » pour une
        // époque non croissante, voir plus bas ; l'exemple a une époque supérieure, donc accepté).
        Kind::Seek if peer == Peer::Decode && matches!(etat, State::Streaming | State::EndOfStream) => Accepte,
        // Réservés : l'exemple porte l'époque 1, qui est la courante.
        Kind::Step | Kind::Rate | Kind::Stats
            if peer == Peer::Decode && matches!(etat, State::Streaming | State::EndOfStream) =>
        {
            Accepte
        }
        Kind::FrameRelease if peer == Peer::Decode && matches!(etat, State::Streaming | State::EndOfStream) => Contenu,
        _ => HorsSequence,
    }
}

fn attendu_reception(peer: Peer, etat: State, kind: Kind) -> Attendu {
    use Attendu::*;
    match kind {
        Kind::Error if etat != State::Closed => Accepte,
        Kind::Hello if etat == State::AwaitPeerHello => Accepte,
        Kind::Probe if peer == Peer::Analyze && etat == State::AwaitProbe => Accepte,
        Kind::PoolInit if peer == Peer::Decode && etat == State::AwaitPoolInit => Accepte,
        Kind::FrameReady | Kind::Eos if peer == Peer::Decode && etat == State::Streaming => Accepte,
        Kind::StatsReply if peer == Peer::Decode && matches!(etat, State::Streaming | State::EndOfStream) => Accepte,
        _ => HorsSequence,
    }
}

fn verifie(resultat: Result<impl Sized, IpcError>, attendu: Attendu, contexte: &str) {
    match attendu {
        Attendu::Accepte => assert!(resultat.is_ok(), "{contexte} : {:?}", resultat.err()),
        Attendu::HorsSequence => assert!(est_hors_sequence(&resultat), "{contexte} : {:?}", resultat.err()),
        Attendu::Contenu => {
            assert!(resultat.is_err() && !est_hors_sequence(&resultat), "{contexte} : {:?}", resultat.err())
        }
    }
}

#[test]
fn given_chaque_etat_when_chaque_message_est_envoye_ou_recu_then_seules_les_transitions_prevues_passent() {
    let cas: [(Peer, &[State]); 2] = [
        (
            Peer::Decode,
            &[
                State::AwaitMainHello,
                State::AwaitPeerHello,
                State::Idle,
                State::AwaitPoolInit,
                State::Streaming,
                State::EndOfStream,
                State::Closed,
            ],
        ),
        (
            Peer::Analyze,
            &[State::AwaitMainHello, State::AwaitPeerHello, State::Idle, State::AwaitProbe, State::Done, State::Closed],
        ),
    ];
    let mut transitions = 0;
    for (peer, etats) in cas {
        for &etat in etats {
            for &kind in Kind::ALL {
                let mut vers_fils = exemple(kind);
                if kind == Kind::Hello {
                    vers_fils = Message::Hello { role: Role::Main };
                }
                let mut du_fils = exemple(kind);
                if kind == Kind::Hello {
                    du_fils = hello_fils(peer);
                }
                let ctx = format!("{peer:?} / {etat:?} / envoi {kind:?}");
                verifie(session_en(peer, etat).send(&vers_fils), attendu_envoi(peer, etat, kind), &ctx);
                let ctx = format!("{peer:?} / {etat:?} / réception {kind:?}");
                verifie(session_en(peer, etat).receive(&du_fils), attendu_reception(peer, etat, kind), &ctx);
                transitions += 2;
            }
        }
    }
    assert_eq!(transitions, 2 * Kind::ALL.len() * (7 + 6));
}

// ---- Déroulement nominal ----------------------------------------------------------------------

#[test]
fn given_un_decodeur_when_la_session_se_deroule_normalement_then_chaque_message_est_livre() {
    let mut s = Session::new(Peer::Decode);
    assert_eq!(s.state(), State::AwaitMainHello);
    s.send(&Message::Hello { role: Role::Main }).unwrap();
    assert_eq!(s.state(), State::AwaitPeerHello);
    assert_eq!(s.receive(&hello_fils(Peer::Decode)), Ok(Verdict::Deliver));
    s.send(&open(7)).unwrap();
    assert_eq!(s.epoch(), Some(7));
    assert_eq!(s.receive(&pool(7, 5)), Ok(Verdict::Deliver));
    assert_eq!(s.pool_len(), 5);
    for (slot, fence) in [(0, 1), (1, 2), (2, 3)] {
        assert_eq!(s.receive(&ready(7, slot, fence)), Ok(Verdict::Deliver));
    }
    assert_eq!(s.held_count(), 3);
    s.send(&release(7, 1, 2)).unwrap();
    assert_eq!(s.held_count(), 2);
    assert_eq!(s.receive(&Message::Eos { epoch: 7 }), Ok(Verdict::Deliver));
    assert_eq!(s.state(), State::EndOfStream);
    s.send(&release(7, 0, 1)).unwrap(); // le principal peut encore rendre des emplacements après Eos
    s.send(&release(7, 2, 3)).unwrap();
    assert_eq!(s.held_count(), 0);
}

#[test]
fn given_un_analyseur_when_la_sonde_arrive_then_la_session_est_terminee() {
    let mut s = session_en(Peer::Analyze, State::AwaitProbe);
    assert_eq!(s.receive(&exemple(Kind::Probe)), Ok(Verdict::Deliver));
    assert_eq!(s.state(), State::Done);
    assert!(matches!(s.receive(&exemple(Kind::Probe)), Err(IpcError::OutOfSequence { .. })));
    assert_eq!(s.state(), State::Closed);
}

// ---- C15 : hors séquence ----------------------------------------------------------------------

#[test]
fn given_deux_pool_init_when_le_second_arrive_then_refuse_et_session_fermee() {
    let mut s = decodeur();
    assert_eq!(
        s.receive(&pool(1, 5)),
        Err(IpcError::OutOfSequence { message: Kind::PoolInit, state: State::Streaming })
    );
    assert_eq!(s.state(), State::Closed);
    assert_eq!(s.receive(&ready(1, 0, 1)), Err(IpcError::SessionClosed));
    assert_eq!(s.send(&release(1, 0, 1)), Err(IpcError::SessionClosed));
}

#[test]
fn given_un_frame_ready_avant_pool_init_when_il_arrive_then_refuse() {
    let mut s = session_en(Peer::Decode, State::AwaitPoolInit);
    assert_eq!(
        s.receive(&ready(1, 0, 1)),
        Err(IpcError::OutOfSequence { message: Kind::FrameReady, state: State::AwaitPoolInit })
    );
    assert_eq!(s.state(), State::Closed);
}

#[test]
fn given_un_eos_when_un_frame_ready_de_la_meme_epoque_suit_then_refuse() {
    let mut s = session_en(Peer::Decode, State::EndOfStream);
    assert_eq!(
        s.receive(&ready(1, 0, 1)),
        Err(IpcError::OutOfSequence { message: Kind::FrameReady, state: State::EndOfStream })
    );
}

#[test]
fn given_deux_eos_when_le_second_arrive_then_refuse() {
    let mut s = session_en(Peer::Decode, State::EndOfStream);
    assert!(matches!(s.receive(&Message::Eos { epoch: 1 }), Err(IpcError::OutOfSequence { .. })));
}

#[test]
fn given_un_frame_release_venu_du_fils_when_recu_then_refuse_par_direction() {
    let mut s = decodeur();
    assert_eq!(s.receive(&release(1, 0, 1)), Err(IpcError::WrongDirection(Kind::FrameRelease)));
    assert_eq!(s.state(), State::Closed);
    let mut s = decodeur();
    assert_eq!(s.receive(&open(2)), Err(IpcError::WrongDirection(Kind::Open)));
}

#[test]
fn given_un_fils_qui_parle_avant_la_poignee_de_main_when_il_envoie_then_refuse() {
    let mut s = Session::new(Peer::Decode);
    assert!(matches!(s.receive(&pool(1, 5)), Err(IpcError::OutOfSequence { state: State::AwaitMainHello, .. })));
}

#[test]
fn given_une_poignee_de_main_du_mauvais_role_when_recue_then_role_mismatch() {
    let mut s = session_en(Peer::Analyze, State::AwaitPeerHello);
    assert_eq!(s.receive(&Message::Hello { role: Role::Decode }), Err(IpcError::RoleMismatch));
    let mut s = session_en(Peer::Decode, State::AwaitPeerHello);
    assert_eq!(s.receive(&Message::Hello { role: Role::Main }), Err(IpcError::RoleMismatch));
}

#[test]
fn given_le_principal_when_il_envoie_un_message_du_fils_then_refuse_et_la_session_reste_utilisable() {
    let mut s = session_en(Peer::Decode, State::AwaitPoolInit);
    assert_eq!(s.send(&pool(1, 5)), Err(IpcError::WrongDirection(Kind::PoolInit)));
    assert_eq!(s.send(&open(2)), Err(IpcError::OutOfSequence { message: Kind::Open, state: State::AwaitPoolInit }));
    assert_eq!(s.state(), State::AwaitPoolInit, "un envoi refusé n'est pas émis et ne change rien");
    assert_eq!(s.receive(&pool(1, 5)), Ok(Verdict::Deliver));
}

#[test]
fn given_une_erreur_du_fils_when_recue_then_livree_puis_session_fermee() {
    let mut s = session_en(Peer::Decode, State::AwaitPoolInit);
    assert_eq!(s.receive(&Message::Error { code: ErrorCode::UnsupportedFormat }), Ok(Verdict::Deliver));
    assert_eq!(s.state(), State::Closed);
    assert_eq!(s.receive(&Message::Error { code: ErrorCode::Internal }), Err(IpcError::SessionClosed));
}

// ---- C16 : pool, fence, épochs ----------------------------------------------------------------

#[test]
fn given_un_slot_hors_du_pool_annonce_when_recu_then_refuse_sans_etre_utilise() {
    let mut s = session_en(Peer::Decode, State::AwaitPoolInit);
    s.receive(&pool(1, 3)).unwrap();
    assert_eq!(s.receive(&ready(1, 3, 1)), Err(IpcError::SlotOutOfPool { slot: 3, pool_len: 3 }));
    assert_eq!(s.held_count(), 0);
}

#[test]
fn given_un_slot_deja_tenu_par_le_principal_when_il_est_reannonce_then_refuse() {
    let mut s = decodeur();
    s.receive(&ready(1, 2, 1)).unwrap();
    assert_eq!(s.receive(&ready(1, 2, 2)), Err(IpcError::SlotBusy(2)));
}

#[test]
fn given_une_fence_regressive_ou_egale_when_un_frame_ready_arrive_then_refuse() {
    let mut s = decodeur();
    s.receive(&ready(1, 0, 10)).unwrap();
    assert_eq!(s.receive(&ready(1, 1, 9)), Err(IpcError::FenceRegression { last: 10, got: 9 }));
    let mut s = decodeur();
    s.receive(&ready(1, 0, 10)).unwrap();
    assert_eq!(s.receive(&ready(1, 1, 10)), Err(IpcError::FenceRegression { last: 10, got: 10 }));
    let mut s = decodeur();
    s.receive(&ready(1, 0, 10)).unwrap();
    assert_eq!(s.receive(&ready(1, 1, 11)), Ok(Verdict::Deliver));
}

#[test]
fn given_un_release_when_le_slot_n_est_pas_tenu_ou_la_fence_differe_then_refuse() {
    let mut s = decodeur();
    s.receive(&ready(1, 2, 5)).unwrap();
    assert_eq!(s.send(&release(1, 3, 5)), Err(IpcError::SlotNotHeld(3)));
    assert_eq!(s.send(&release(1, 2, 6)), Err(IpcError::FenceMismatch { slot: 2 }));
    assert_eq!(s.send(&release(9, 2, 5)), Err(IpcError::EpochMismatch { expected: 1, got: 9 }));
    assert_eq!(s.send(&release(1, 5, 5)), Err(IpcError::SlotOutOfPool { slot: 5, pool_len: 5 }));
    s.send(&release(1, 2, 5)).unwrap();
    assert_eq!(s.send(&release(1, 2, 5)), Err(IpcError::SlotNotHeld(2)), "double libération");
}

#[test]
fn given_un_pool_init_d_une_autre_epoque_when_recu_then_refuse() {
    let mut s = session_en(Peer::Decode, State::AwaitPoolInit);
    assert_eq!(s.receive(&pool(2, 5)), Err(IpcError::EpochMismatch { expected: 1, got: 2 }));
}

#[test]
fn given_un_message_d_une_epoque_anterieure_when_recu_apres_un_seek_then_jete_sans_effet() {
    let mut s = decodeur();
    s.receive(&ready(1, 0, 1)).unwrap();
    s.send(&seek(2)).unwrap();
    assert_eq!(s.epoch(), Some(2));
    assert_eq!(s.held_count(), 0, "le seek rend tous les emplacements");
    assert_eq!(s.receive(&ready(1, 1, 2)), Ok(Verdict::Stale));
    assert_eq!(s.receive(&Message::Eos { epoch: 1 }), Ok(Verdict::Stale));
    assert_eq!(s.state(), State::Streaming);
    assert_eq!(s.held_count(), 0, "une image périmée ne prend aucun emplacement");
    assert_eq!(s.receive(&ready(2, 1, 3)), Ok(Verdict::Deliver), "la fence périmée n'a pas fait avancer le compte");
}

#[test]
fn given_un_message_d_une_epoque_future_when_recu_then_refuse() {
    let mut s = decodeur();
    assert_eq!(s.receive(&ready(2, 0, 1)), Err(IpcError::EpochFromFuture { current: 1, got: 2 }));
}

#[test]
fn given_un_flot_de_messages_perimes_when_il_depasse_la_borne_then_refuse() {
    let mut s = decodeur();
    s.send(&seek(2)).unwrap();
    for i in 0..MAX_STALE_MESSAGES {
        assert_eq!(s.receive(&ready(1, 0, 1 + i as u64)), Ok(Verdict::Stale), "{i}");
    }
    assert_eq!(s.receive(&ready(1, 0, 100)), Err(IpcError::StaleFlood));
}

#[test]
fn given_un_seek_when_le_compteur_de_peremption_est_remis_a_zero_then_une_nouvelle_epoque_repart_de_zero() {
    let mut s = decodeur();
    s.send(&seek(2)).unwrap();
    for i in 0..MAX_STALE_MESSAGES {
        s.receive(&ready(1, 0, 1 + i as u64)).unwrap();
    }
    s.send(&seek(3)).unwrap();
    assert_eq!(s.receive(&ready(2, 0, 1)), Ok(Verdict::Stale));
}

// ---- Seek (C45, C46) ---------------------------------------------------------------------------

#[test]
fn given_un_seek_when_l_epoque_est_superieure_then_accepte_depuis_streaming_et_apres_eos() {
    let mut s = decodeur();
    s.receive(&Message::Eos { epoch: 1 }).unwrap();
    assert_eq!(s.state(), State::EndOfStream);
    s.send(&Message::Seek { epoch: 2, mode: SeekMode::Keyframe, target_us: 5_000_000 }).unwrap();
    assert_eq!(s.state(), State::Streaming);
    assert_eq!(s.epoch(), Some(2), "l'époque est incrémentée (C45)");
    assert_eq!(s.receive(&ready(2, 0, 1)), Ok(Verdict::Deliver));
    assert_eq!(s.receive(&Message::Eos { epoch: 2 }), Ok(Verdict::Deliver));
}

#[test]
fn given_un_seek_when_l_epoque_n_augmente_pas_then_refuse_et_la_session_est_inchangee() {
    let mut s = decodeur();
    assert_eq!(s.send(&seek(1)), Err(IpcError::EpochNotIncreasing { current: 1, got: 1 }));
    assert_eq!(s.send(&seek(0)), Err(IpcError::EpochNotIncreasing { current: 1, got: 0 }));
    assert_eq!(s.epoch(), Some(1));
    assert_eq!(s.state(), State::Streaming);
}

#[test]
fn given_un_seek_avant_open_ou_avant_le_pool_when_envoye_then_hors_sequence_et_session_inchangee() {
    for etat in [State::AwaitMainHello, State::AwaitPeerHello, State::Idle, State::AwaitPoolInit] {
        let mut s = session_en(Peer::Decode, etat);
        assert_eq!(s.send(&seek(2)), Err(IpcError::OutOfSequence { message: Kind::Seek, state: etat }), "{etat:?}");
        assert_eq!(s.state(), etat);
    }
}

#[test]
fn given_un_seek_when_la_session_est_celle_d_un_analyseur_then_refuse() {
    for etat in [State::Idle, State::AwaitProbe, State::Done] {
        assert!(matches!(session_en(Peer::Analyze, etat).send(&seek(2)), Err(IpcError::OutOfSequence { .. })));
    }
}

#[test]
fn given_un_second_open_when_la_lecture_est_en_cours_then_refuse_car_un_deplacement_est_un_seek() {
    let mut s = decodeur();
    assert_eq!(s.send(&open(2)), Err(IpcError::OutOfSequence { message: Kind::Open, state: State::Streaming }));
    assert_eq!(s.epoch(), Some(1));
}

#[test]
fn given_un_seek_venu_du_fils_when_recu_then_refuse_par_direction_et_session_fermee() {
    let mut s = decodeur();
    assert_eq!(s.receive(&seek(2)), Err(IpcError::WrongDirection(Kind::Seek)));
    assert_eq!(s.state(), State::Closed);
}

#[test]
fn given_un_seek_when_le_principal_tient_des_images_then_elles_sont_rendues_sans_release() {
    let mut s = decodeur();
    s.receive(&ready(1, 0, 1)).unwrap();
    s.receive(&ready(1, 1, 2)).unwrap();
    assert_eq!(s.held_count(), 2);
    s.send(&seek(2)).unwrap();
    assert_eq!(s.held_count(), 0);
}

// ---- Messages réservés : Step, Rate, Stats ---------------------------------------------------------

#[test]
fn given_un_message_reserve_when_la_lecture_est_en_cours_sous_l_epoque_courante_then_l_automate_l_accepte() {
    let mut s = decodeur();
    for msg in [Message::Step { epoch: 1 }, Message::Rate { epoch: 1, rate_permille: 500 }, Message::Stats { epoch: 1 }]
    {
        assert_eq!(s.send(&msg), Ok(()), "{msg:?}");
    }
    assert_eq!(s.state(), State::Streaming, "ils ne changent pas l'état");
}

#[test]
fn given_un_message_reserve_when_l_epoque_est_perimee_ou_la_lecture_pas_commencee_then_refuse() {
    let mut s = decodeur();
    assert_eq!(s.send(&Message::Step { epoch: 0 }), Err(IpcError::EpochMismatch { expected: 1, got: 0 }));
    assert_eq!(s.send(&Message::Stats { epoch: 2 }), Err(IpcError::EpochMismatch { expected: 1, got: 2 }));
    for state in [State::AwaitMainHello, State::AwaitPeerHello, State::Idle, State::AwaitPoolInit] {
        let mut s = session_en(Peer::Decode, state);
        assert!(matches!(s.send(&Message::Step { epoch: 1 }), Err(IpcError::OutOfSequence { .. })), "{state:?}");
    }
}

#[test]
fn given_un_message_reserve_venu_du_fils_when_recu_then_refuse_par_direction() {
    for msg in
        [Message::Step { epoch: 1 }, Message::Rate { epoch: 1, rate_permille: 1000 }, Message::Stats { epoch: 1 }]
    {
        let mut s = decodeur();
        assert_eq!(s.receive(&msg), Err(IpcError::WrongDirection(msg.kind())));
        assert_eq!(s.state(), State::Closed);
    }
}

// ---- StatsReply (2.16) -------------------------------------------------------------------------

#[test]
fn given_une_reponse_de_stats_when_la_lecture_est_en_cours_sous_l_epoque_courante_then_livree() {
    let mut s = decodeur();
    assert_eq!(
        s.receive(&Message::StatsReply { epoch: 1, video_bitrate_bps: 2_500_000, audio_bitrate_bps: 0 }),
        Ok(Verdict::Deliver)
    );
    assert_eq!(s.state(), State::Streaming, "ne change pas l'état");
}

#[test]
fn given_une_reponse_de_stats_when_l_epoque_est_perimee_then_jetee_sans_fermer_la_session() {
    let mut s = decodeur();
    s.send(&seek(2)).unwrap();
    assert_eq!(
        s.receive(&Message::StatsReply { epoch: 1, video_bitrate_bps: 0, audio_bitrate_bps: 0 }),
        Ok(Verdict::Stale)
    );
    assert_eq!(s.state(), State::Streaming);
}

#[test]
fn given_une_reponse_de_stats_when_envoyee_par_le_principal_then_refusee_par_direction() {
    let mut s = decodeur();
    let msg = Message::StatsReply { epoch: 1, video_bitrate_bps: 0, audio_bitrate_bps: 0 };
    assert_eq!(s.send(&msg), Err(IpcError::WrongDirection(msg.kind())));
}

#[test]
fn given_un_seek_when_les_fences_continuent_de_croitre_then_une_fence_ancienne_reste_refusee() {
    let mut s = decodeur();
    s.receive(&ready(1, 0, 10)).unwrap();
    s.send(&seek(2)).unwrap();
    assert_eq!(s.receive(&ready(2, 0, 5)), Err(IpcError::FenceRegression { last: 10, got: 5 }));
}

#[test]
fn given_un_analyseur_when_open_est_renvoye_then_refuse() {
    let mut s = session_en(Peer::Analyze, State::AwaitProbe);
    assert!(matches!(s.send(&open(2)), Err(IpcError::OutOfSequence { .. })));
}

// ---- Erreurs de décodage et cas limites ----------------------------------------------------------

#[test]
fn given_une_trame_hostile_refusee_par_read_message_when_la_session_est_fermee_then_plus_rien_ne_passe() {
    // C15 : toute erreur de décodage arrête le fils ; l'appelant ferme la session et le tue.
    let mut s = decodeur();
    let hostiles =
        [(u32::MAX).to_le_bytes().to_vec(), trame_brute(99, &[0]), trame(&exemple(Kind::FrameReady))[..10].to_vec()];
    for octets in hostiles {
        let erreur = read_message(&mut &octets[..]).unwrap_err();
        assert!(matches!(erreur, IpcError::FrameTooLarge(_) | IpcError::UnknownTag(99) | IpcError::Truncated));
    }
    s.close();
    assert_eq!(s.state(), State::Closed);
    assert_eq!(s.receive(&ready(1, 0, 1)), Err(IpcError::SessionClosed));
    assert_eq!(s.send(&release(1, 0, 1)), Err(IpcError::SessionClosed));
    s.close(); // idempotent
    assert_eq!(s.state(), State::Closed);
}

#[test]
fn given_une_erreur_du_fils_avant_la_poignee_de_main_when_recue_then_livree_et_session_fermee() {
    // Comportement voulu : un fils qui échoue à démarrer peut le dire avant toute poignée de main.
    for peer in [Peer::Analyze, Peer::Decode] {
        let mut s = Session::new(peer);
        assert_eq!(s.receive(&Message::Error { code: ErrorCode::Internal }), Ok(Verdict::Deliver));
        assert_eq!(s.state(), State::Closed);
        assert_eq!(s.send(&Message::Hello { role: Role::Main }), Err(IpcError::SessionClosed));
    }
}

#[test]
fn given_un_frame_ready_de_fence_maximale_when_recu_then_accepte_puis_plus_aucune_image_ne_passe() {
    let mut s = decodeur();
    assert_eq!(s.receive(&ready(1, 0, u64::MAX)), Ok(Verdict::Deliver));
    s.send(&release(1, 0, u64::MAX)).unwrap();
    assert_eq!(s.receive(&ready(1, 1, u64::MAX)), Err(IpcError::FenceRegression { last: u64::MAX, got: u64::MAX }));
    assert_eq!(s.state(), State::Closed, "une fence saturée ne peut plus croître : le fils est arrêté");
}
