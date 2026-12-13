//! Confier une commande au fil de l'interface, avec **une seule issue**, décidée par un seul geste atomique : soit
//! l'interface la **prend** (`Taker::take`), soit le serveur l'**abandonne** (délai, fermeture). Une commande prise est
//! acceptée pour toujours : le serveur répond « prise en charge » dès la prise, sans attendre l'exécution (qui peut durer,
//! par exemple une sauvegarde disque synchrone), et aucun délai ne la refuse plus. Une commande abandonnée n'est jamais
//! exécutée après coup. Le fichier s'ouvre donc une fois : dans l'instance (commande prise) ou dans le second lancement
//! (commande abandonnée, ce que le serveur lui répond expressément : le second lancement n'ouvre jamais sur un simple
//! délai), jamais dans les deux.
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
    taken: Sender<()>,
}

impl Taker {
    /// `true` : la commande est à vous et le serveur la déclare prise en charge ; exécutez-la, sans délai à tenir.
    /// `false` : le serveur l'a abandonnée, ne faites rien. À appeler **avant** tout travail long.
    pub fn take(self) -> bool {
        let won = self.state.compare_exchange(PENDING, TAKEN, Ordering::SeqCst, Ordering::SeqCst).is_ok();
        if won {
            let _ = self.taken.send(());
        }
        won
    }
}

/// Poste la commande (`post` reçoit le [`Taker`] et dit s'il a pu la mettre en file), puis attend la prise au plus `wait`,
/// ou jusqu'à la fermeture. Rend `true` seulement si l'interface a pris la commande (elle l'exécutera) ; `false` si elle
/// est abandonnée (elle ne sera jamais exécutée).
pub fn hand_over(wait: Duration, closing: &AtomicBool, post: impl FnOnce(Taker) -> bool) -> bool {
    let state = Arc::new(AtomicU8::new(PENDING));
    let (taken, was_taken) = mpsc::channel();
    if !post(Taker { state: state.clone(), taken }) {
        // Rien n'est parti : la commande ne peut plus être prise.
        state.store(ABANDONED, Ordering::SeqCst);
        return false;
    }
    let deadline = Instant::now() + wait;
    loop {
        let slice = POLL.min(deadline.saturating_duration_since(Instant::now()));
        match was_taken.recv_timeout(slice) {
            Ok(()) => return true,
            // Le `Taker` a été jeté sans prendre (file vidée) : plus personne ne peut la prendre.
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
        if closing.load(Ordering::SeqCst) || Instant::now() >= deadline {
            break;
        }
    }
    // L'abandon n'a lieu que si l'interface n'a rien pris. Si la prise a gagné la course, la commande est acceptée.
    state.compare_exchange(PENDING, ABANDONED, Ordering::SeqCst, Ordering::SeqCst).is_err()
}

#[cfg(test)]
mod tests {
    use super::*;

    const WAIT: Duration = Duration::from_millis(300);

    #[test]
    fn given_an_interface_that_takes_in_time_when_handed_over_then_it_is_accepted_at_once() {
        let closing = AtomicBool::new(false);
        let started = Instant::now();
        let accepted = hand_over(WAIT, &closing, |taker| {
            std::thread::spawn(move || {
                assert!(taker.take());
            });
            true
        });
        assert!(accepted);
        assert!(started.elapsed() < Duration::from_millis(150), "{:?}", started.elapsed());
    }

    #[test]
    fn given_an_interface_that_is_late_when_handed_over_then_the_late_command_is_never_executed() {
        let closing = AtomicBool::new(false);
        let (late, taken_late) = mpsc::channel();
        let started = Instant::now();
        let accepted = hand_over(Duration::from_millis(100), &closing, |taker| {
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(400));
                let _ = late.send(taker.take());
            });
            true
        });
        assert!(!accepted, "pas prise dans le délai : abandonnée");
        assert!(started.elapsed() < Duration::from_millis(350), "{:?}", started.elapsed());
        assert_eq!(
            taken_late.recv_timeout(Duration::from_secs(2)),
            Ok(false),
            "la commande tardive n'est pas exécutée"
        );
    }

    #[test]
    fn given_a_taken_command_that_executes_for_longer_than_every_delay_when_handed_over_then_it_is_still_accepted() {
        // Une commande prise sera exécutée : le second lancement doit le savoir tout de suite, même si l'exécution
        // (sauvegarde disque synchrone, par exemple) dure plus que tous les délais du serveur et du client.
        let closing = AtomicBool::new(false);
        let started = Instant::now();
        let (executed, done) = mpsc::channel();
        let accepted = hand_over(Duration::from_millis(200), &closing, |taker| {
            std::thread::spawn(move || {
                assert!(taker.take(), "prise dans le délai");
                std::thread::sleep(Duration::from_millis(900));
                let _ = executed.send(());
            });
            true
        });
        assert!(accepted, "prise = acceptée, quelle que soit la durée d'exécution");
        assert!(started.elapsed() < Duration::from_millis(150), "acquittée dès la prise : {:?}", started.elapsed());
        assert_eq!(done.recv_timeout(Duration::from_secs(3)), Ok(()), "et elle est bien exécutée");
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
                let _ = late.send(taker.take());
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
    fn given_a_dropped_taker_when_handed_over_then_it_is_abandoned_without_waiting_for_the_delay() {
        let closing = AtomicBool::new(false);
        let started = Instant::now();
        assert!(!hand_over(Duration::from_secs(5), &closing, |taker| {
            drop(taker);
            true
        }));
        assert!(started.elapsed() < Duration::from_millis(200));
    }

    #[test]
    fn given_a_closing_window_when_the_command_is_already_taken_then_it_stays_accepted_even_if_never_executed() {
        // Le serveur accepte puis la fenêtre se ferme avant l'ouverture : la commande reste acceptée (le second lancement
        // sort sans ouvrir le fichier). Jamais deux ouvertures ; au pire aucune, et l'utilisateur a fermé le lecteur.
        let closing = AtomicBool::new(true);
        let accepted = hand_over(Duration::from_millis(500), &closing, |taker| {
            assert!(taker.take(), "encore en attente");
            true
        });
        assert!(accepted);
    }
}
