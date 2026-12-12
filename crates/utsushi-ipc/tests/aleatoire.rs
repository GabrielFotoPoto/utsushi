//! Tests à l'aléatoire, déterministes (générateur maison à graine fixe, aucune dépendance) :
//! 10 000 trames par famille. Un échec se rejoue à l'identique avec la même graine.
mod commun;

use commun::*;
use utsushi_ipc::limits::*;
use utsushi_ipc::*;

const N: usize = 10_000;

#[test]
fn given_10000_messages_valides_aleatoires_when_encodes_puis_decodes_then_identiques() {
    let mut rng = Rng::new(0x5EED_0001);
    let mut flux = Vec::new();
    let mut attendus = Vec::new();
    for _ in 0..N {
        let msg = message_aleatoire(&mut rng);
        assert_eq!(msg.validate(), Ok(()), "le générateur ne produit que du valide : {msg:?}");
        let frame = trame(&msg);
        assert_eq!(decode_frame(&frame[4..]).as_ref(), Ok(&msg));
        assert!(frame.len() - 4 <= MAX_FRAME_LEN);
        flux.extend_from_slice(&frame);
        attendus.push(msg);
    }
    let mut lecteur = &flux[..];
    for attendu in attendus {
        assert_eq!(read_message(&mut lecteur).unwrap(), Some(attendu));
    }
    assert_eq!(read_message(&mut lecteur).unwrap(), None);
}

/// Altère une trame valide : octets retournés, troncature, ajout, longueur falsifiée.
fn altere(rng: &mut Rng, mut frame: Vec<u8>) -> Vec<u8> {
    match rng.below(5) {
        0 => {
            for _ in 0..rng.range(1, 4) {
                let i = rng.below(frame.len() as u64) as usize;
                frame[i] ^= 1 << rng.below(8);
            }
        }
        1 => frame.truncate(rng.below(frame.len() as u64) as usize),
        2 => frame.extend((0..rng.range(1, 40)).map(|_| rng.byte())),
        3 => {
            let len = rng.next_u64() as u32;
            frame[..4].copy_from_slice(&len.to_le_bytes());
        }
        _ => {
            let i = rng.below(frame.len() as u64) as usize;
            frame[i] = rng.byte();
        }
    }
    frame
}

/// Tout ce que le décodeur accepte est valide et stable ; tout le reste est une erreur typée, jamais une panique.
fn controle_decodage(octets: &[u8], acceptes: &mut usize, refuses: &mut usize) {
    let resultats = [read_message(&mut &octets[..]), {
        if octets.len() > 4 { decode_frame(&octets[4..]).map(Some) } else { Ok(None) }
    }];
    for resultat in resultats {
        match resultat {
            Ok(Some(msg)) => {
                assert_eq!(msg.validate(), Ok(()), "accepté mais hors bornes : {msg:?}");
                assert_eq!(decode_frame(&trame(&msg)[4..]).as_ref(), Ok(&msg), "réencodage instable : {msg:?}");
                *acceptes += 1;
            }
            Ok(None) => {}
            Err(_) => *refuses += 1,
        }
    }
}

#[test]
fn given_10000_trames_alterees_when_decodees_then_jamais_de_panique_et_tout_accepte_est_valide() {
    let mut rng = Rng::new(0x5EED_0002);
    let (mut acceptes, mut refuses) = (0, 0);
    for _ in 0..N {
        let origine = trame(&message_aleatoire(&mut rng));
        let frame = altere(&mut rng, origine);
        controle_decodage(&frame, &mut acceptes, &mut refuses);
    }
    assert!(refuses > N / 4, "le générateur d'altérations doit produire des refus ({refuses})");
    assert!(acceptes > 0, "et quelques altérations restent valides ({acceptes})");
}

#[test]
fn given_10000_suites_d_octets_aleatoires_when_decodees_then_jamais_de_panique() {
    let mut rng = Rng::new(0x5EED_0003);
    let (mut acceptes, mut refuses) = (0, 0);
    for _ in 0..N {
        let len = rng.below(300) as usize;
        let octets: Vec<u8> = (0..len).map(|_| rng.byte()).collect();
        controle_decodage(&octets, &mut acceptes, &mut refuses);
        // Même chose avec une longueur d'en-tête cohérente : on atteint les décodeurs de charge.
        if !octets.is_empty() {
            let mut frame = ((octets.len().min(MAX_FRAME_LEN)) as u32).to_le_bytes().to_vec();
            frame.extend_from_slice(&octets);
            controle_decodage(&frame, &mut acceptes, &mut refuses);
        }
    }
    assert!(refuses > 0);
}

#[test]
fn given_10000_trames_valides_tronquees_au_hasard_when_lues_then_toujours_truncated() {
    let mut rng = Rng::new(0x5EED_0004);
    for _ in 0..N {
        let frame = trame(&message_aleatoire(&mut rng));
        let k = rng.range(1, frame.len() as u64 - 1) as usize;
        assert_eq!(read_message(&mut &frame[..k]), Err(IpcError::Truncated));
    }
}

// ---- Automate : suites de messages aléatoires, contrôlées contre un modèle ----------------------

#[derive(Default)]
struct Modele {
    tenus: [Option<u64>; MAX_POOL_SLOTS],
    fence: u64,
    pool: usize,
}

impl Modele {
    fn nombre(&self) -> usize {
        self.tenus.iter().flatten().count()
    }
}

#[derive(Default, Debug)]
struct Bilan {
    livres: usize,
    peremptions: usize,
    refus: usize,
    liberations: usize,
    reouvertures: usize,
    fermetures: usize,
}

fn pas(rng: &mut Rng, s: &mut Session, m: &mut Modele, b: &mut Bilan) {
    let epoque = s.epoch().unwrap_or(0);
    // 90 % : un message légitime pour l'état courant (avec des variantes fautives) ; 10 % : du bruit valide.
    let (vers_le_fils, msg) = if rng.below(10) < 9 {
        match s.state() {
            State::AwaitMainHello => (true, Message::Hello { role: Role::Main }),
            State::AwaitPeerHello => (false, Message::Hello { role: Role::Decode }),
            State::Idle => (true, Message::Open { epoch: 1 + rng.below(3) as u32, file_handle: 0x1A4, start_us: 0 }),
            State::AwaitPoolInit => {
                let n = rng.range(1, MAX_POOL_SLOTS as u64) as usize;
                m.pool = n;
                (
                    false,
                    Message::PoolInit(PoolInit {
                        epoch: epoque,
                        handles: (1..=n as u64).collect(),
                        fence: 1000,
                        ..exemple_pool()
                    }),
                )
            }
            State::Streaming | State::EndOfStream => match rng.below(6) {
                0..=2 => {
                    let e = if rng.below(8) == 0 { epoque.wrapping_sub(1) } else { epoque };
                    (
                        false,
                        Message::FrameReady {
                            epoch: e,
                            slot: rng.below(m.pool as u64 + 1) as u32,
                            fence_val: m.fence + 1 + rng.below(2),
                            pts_us: 0,
                        },
                    )
                }
                3 => {
                    let slot = rng.below(m.pool as u64) as u32;
                    let fence_val = m.tenus[slot as usize].unwrap_or(1);
                    (true, Message::FrameRelease { epoch: epoque, slot, fence_val })
                }
                4 => (false, Message::Eos { epoch: epoque }),
                _ => (
                    true,
                    Message::Seek { epoch: epoque + rng.below(2) as u32, mode: rng.pick(SeekMode::ALL), target_us: 0 },
                ),
            },
            _ => (false, message_aleatoire(rng)),
        }
    } else {
        (rng.coin(), message_aleatoire(rng))
    };

    let avant = s.state();
    let resultat = if vers_le_fils { s.send(&msg).map(|()| Verdict::Deliver) } else { s.receive(&msg) };
    match (&resultat, &msg) {
        (Ok(Verdict::Deliver), Message::FrameReady { slot, fence_val, .. }) if !vers_le_fils => {
            m.tenus[*slot as usize] = Some(*fence_val);
            m.fence = *fence_val;
            b.livres += 1;
        }
        (Ok(Verdict::Stale), _) => b.peremptions += 1,
        (Ok(_), Message::FrameRelease { slot, .. }) if vers_le_fils => {
            m.tenus[*slot as usize] = None;
            b.liberations += 1;
        }
        (Ok(_), Message::Seek { .. }) if vers_le_fils && matches!(avant, State::Streaming | State::EndOfStream) => {
            m.tenus = Default::default();
            b.reouvertures += 1;
        }
        (Ok(_), _) => {}
        (Err(_), _) => b.refus += 1,
    }
    if s.state() == State::Closed {
        b.fermetures += 1;
    }
    assert_eq!(s.held_count(), m.nombre(), "écart avec le modèle après {msg:?} ({resultat:?})");
    assert!(s.held_count() <= s.pool_len() && s.pool_len() <= MAX_POOL_SLOTS);
}

#[test]
fn given_10000_messages_aleatoires_dans_des_sessions_when_traites_then_l_automate_suit_le_modele() {
    let mut rng = Rng::new(0x5EED_0005);
    let mut bilan = Bilan::default();
    let mut total = 0;
    while total < N {
        let mut s = Session::new(Peer::Decode);
        let mut m = Modele::default();
        for _ in 0..60 {
            if s.state() == State::Closed {
                // Session fermée : plus rien ne passe, dans aucun sens.
                let msg = message_aleatoire(&mut rng);
                assert_eq!(s.receive(&msg), Err(IpcError::SessionClosed));
                assert_eq!(s.send(&msg), Err(IpcError::SessionClosed));
                break;
            }
            pas(&mut rng, &mut s, &mut m, &mut bilan);
            total += 1;
        }
    }
    // Le générateur doit atteindre les états profonds, sinon le test ne prouve rien.
    assert!(bilan.livres > 200, "{bilan:?}");
    assert!(bilan.peremptions > 0, "{bilan:?}");
    assert!(bilan.liberations > 20, "{bilan:?}");
    assert!(bilan.reouvertures > 10, "{bilan:?}");
    assert!(bilan.refus > 200, "{bilan:?}");
    assert!(bilan.fermetures > 50, "{bilan:?}");
}

#[test]
fn given_des_sessions_d_analyse_aleatoires_when_traitees_then_jamais_de_panique_et_fermeture_definitive() {
    let mut rng = Rng::new(0x5EED_0006);
    for _ in 0..1000 {
        let mut s = Session::new(Peer::Analyze);
        for _ in 0..10 {
            let msg = message_aleatoire(&mut rng);
            let _ = if rng.coin() { s.send(&msg).map(|()| Verdict::Deliver) } else { s.receive(&msg) };
            assert!(s.held_count() == 0 && s.pool_len() == 0);
            if s.state() == State::Closed {
                assert_eq!(s.receive(&msg), Err(IpcError::SessionClosed));
                break;
            }
        }
    }
}
