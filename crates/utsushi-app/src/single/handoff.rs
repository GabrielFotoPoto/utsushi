//! Confier une commande au fil de l'interface, avec **une seule issue** : soit l'interface la prend et répond, soit le
//! serveur l'abandonne (délai, fermeture) et l'interface ne la fera jamais. Sans cela, une commande restée en file après
//! le délai ouvrirait le fichier dans l'instance alors que le second lancement, sans réponse, a démarré seul : le même
//! fichier s'ouvrirait deux fois.
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

const PENDING: u8 = 0;
const TAKEN: u8 = 1;
const ABANDONED: u8 = 2;

/// Pas d'interrogation de la fermeture pendant l'attente : une fermeture de la fenêtre libère le serveur en un instant.
const POLL: Duration = Duration::from_millis(20);

/// Côté interface : la commande à prendre, ou à laisser si le serveur l'a abandonnée.
pub struct Taker {
    state: Arc<AtomicU8>,
    reply: Sender<bool>,
}

/// Le droit de répondre, donné à qui a pris la commande.
pub struct Reply(Sender<bool>);

impl Taker {
    /// `Some` : la commande est à vous, exécutez-la puis répondez. `None` : le serveur l'a abandonnée, ne faites rien.
    pub fn take(self) -> Option<Reply> {
        self.state.compare_exchange(PENDING, TAKEN, Ordering::SeqCst, Ordering::SeqCst).ok()?;
        Some(Reply(self.reply))
    }
}

impl Reply {
    pub fn send(self, accepted: bool) {
        let _ = self.0.send(accepted);
    }
}

/// Poste la commande (`post` reçoit le [`Taker`] et dit s'il a pu la mettre en file), puis attend la réponse au plus
/// `wait`, ou jusqu'à la fermeture. Rend `true` seulement si l'interface a pris la commande et l'a acceptée.
pub fn hand_over(wait: Duration, closing: &AtomicBool, post: impl FnOnce(Taker) -> bool) -> bool {
    let state = Arc::new(AtomicU8::new(PENDING));
    let (reply, answered) = mpsc::channel();
    if !post(Taker { state: state.clone(), reply }) {
        // Rien n'est parti : la commande ne peut plus être prise.
        state.store(ABANDONED, Ordering::SeqCst);
        return false;
    }
    let deadline = Instant::now() + wait;
    loop {
        let slice = POLL.min(deadline.saturating_duration_since(Instant::now()));
        match answered.recv_timeout(slice) {
            Ok(accepted) => return accepted,
            Err(RecvTimeoutError::Disconnected) => return false,
            Err(RecvTimeoutError::Timeout) => {}
        }
        if closing.load(Ordering::SeqCst) || Instant::now() >= deadline {
            break;
        }
    }
    // L'abandon n'a lieu que si l'interface n'a rien pris ; sinon elle exécute déjà la commande et on attend sa réponse
    // (elle rend la main vite : c'est elle qui exécute, elle ne peut pas attendre ce serveur). Cette seconde attente est
    // bornée à la moitié du délai, pour rester sous les 2 s du second lancement.
    match state.compare_exchange(PENDING, ABANDONED, Ordering::SeqCst, Ordering::SeqCst) {
        Ok(_) => false,
        Err(_) => answered.recv_timeout(wait / 2).unwrap_or(false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WAIT: Duration = Duration::from_millis(300);

    #[test]
    fn given_an_interface_that_answers_in_time_when_handed_over_then_the_answer_comes_back() {
        let closing = AtomicBool::new(false);
        let accepted = hand_over(WAIT, &closing, |taker| {
            std::thread::spawn(move || {
                if let Some(reply) = taker.take() {
                    reply.send(true);
                }
            });
            true
        });
        assert!(accepted);
        let refused = hand_over(WAIT, &closing, |taker| {
            std::thread::spawn(move || {
                if let Some(reply) = taker.take() {
                    reply.send(false);
                }
            });
            true
        });
        assert!(!refused, "une commande que l'interface refuse reste refusée");
    }

    #[test]
    fn given_an_interface_that_is_late_when_handed_over_then_the_late_command_is_never_executed() {
        let closing = AtomicBool::new(false);
        let (late, taken_late) = mpsc::channel();
        let started = Instant::now();
        let accepted = hand_over(Duration::from_millis(100), &closing, |taker| {
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(400));
                let _ = late.send(taker.take().is_some());
            });
            true
        });
        assert!(!accepted, "pas de réponse dans le délai : refusé");
        assert!(started.elapsed() < Duration::from_millis(350), "{:?}", started.elapsed());
        assert_eq!(
            taken_late.recv_timeout(Duration::from_secs(2)),
            Ok(false),
            "la commande tardive n'est pas exécutée"
        );
    }

    #[test]
    fn given_an_interface_already_executing_when_the_delay_passes_then_the_answer_is_still_awaited() {
        // Une commande prise ne s'abandonne plus : le fichier s'ouvre, le second lancement doit donc être renseigné.
        let closing = AtomicBool::new(false);
        let accepted = hand_over(Duration::from_millis(200), &closing, |taker| {
            std::thread::spawn(move || {
                let reply = taker.take().expect("prise dans le délai");
                std::thread::sleep(Duration::from_millis(250));
                reply.send(true);
            });
            true
        });
        assert!(accepted);
    }

    #[test]
    fn given_a_closing_window_when_handed_over_then_the_server_is_released_at_once_and_nothing_runs_afterwards() {
        let closing = Arc::new(AtomicBool::new(false));
        let (late, taken_late) = mpsc::channel();
        let flag = closing.clone();
        let closer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(60));
            flag.store(true, Ordering::SeqCst);
        });
        let started = Instant::now();
        let accepted = hand_over(Duration::from_secs(5), &closing, |taker| {
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(500));
                let _ = late.send(taker.take().is_some());
            });
            true
        });
        closer.join().unwrap();
        assert!(!accepted);
        assert!(
            started.elapsed() < Duration::from_millis(400),
            "libéré à la fermeture, pas au délai : {:?}",
            started.elapsed()
        );
        assert_eq!(taken_late.recv_timeout(Duration::from_secs(2)), Ok(false));
    }

    #[test]
    fn given_a_queue_that_is_gone_when_handed_over_then_it_is_refused_without_waiting() {
        let closing = AtomicBool::new(false);
        let started = Instant::now();
        assert!(!hand_over(Duration::from_secs(5), &closing, |_taker| false));
        assert!(started.elapsed() < Duration::from_millis(200));
    }

    #[test]
    fn given_a_closing_window_when_the_command_is_already_taken_then_it_is_answered_not_dropped() {
        let closing = AtomicBool::new(true);
        let accepted = hand_over(Duration::from_millis(500), &closing, |taker| {
            // Prise avant que le serveur ne regarde la fermeture : la commande s'exécute, on le dit.
            let reply = taker.take().expect("encore en attente");
            reply.send(true);
            true
        });
        assert!(accepted);
    }
}
