//! Fusion des seeks (C40) : au plus un seek en cours, le dernier demandé l'emporte.
//!
//! Un seek repositionne le lecteur côté décodage (1.4, sur place depuis l'issue #165) : vingt crans de molette en 100 ms ne doivent pas lancer vingt
//! recréations. La porte garde une seule demande en attente ; quand le seek en cours est terminé (première image
//! de la nouvelle époque, ou fin de flux), la demande en attente part, et elle seule.

/// Cible d'un seek, en microsecondes.
pub type Target = i64;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SeekGate {
    in_flight: bool,
    pending: Option<Target>,
}

impl SeekGate {
    pub fn new() -> SeekGate {
        SeekGate::default()
    }

    /// Une demande de seek. Renvoie la cible à envoyer **maintenant** (aucun seek en cours), sinon la garde en
    /// attente (elle remplace toute demande déjà en attente).
    #[must_use]
    pub fn request(&mut self, target: Target) -> Option<Target> {
        if self.in_flight {
            self.pending = Some(target);
            None
        } else {
            self.in_flight = true;
            Some(target)
        }
    }

    /// Le seek en cours est terminé. Renvoie la demande en attente, à envoyer maintenant (le seek suivant est alors
    /// en cours).
    #[must_use]
    pub fn completed(&mut self) -> Option<Target> {
        match self.pending.take() {
            Some(target) => Some(target),
            None => {
                self.in_flight = false;
                None
            }
        }
    }

    /// Abandonne tout (nouveau fichier, arrêt).
    pub fn reset(&mut self) {
        *self = SeekGate::default();
    }

    pub fn is_in_flight(&self) -> bool {
        self.in_flight
    }

    pub fn pending(&self) -> Option<Target> {
        self.pending
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_no_seek_in_flight_when_requested_then_it_is_sent_at_once() {
        let mut gate = SeekGate::new();
        assert_eq!(gate.request(5_000_000), Some(5_000_000));
        assert!(gate.is_in_flight());
    }

    #[test]
    fn given_20_requests_in_a_burst_when_the_first_seek_completes_then_only_two_seeks_are_sent_and_the_last_wins() {
        let mut gate = SeekGate::new();
        let mut sent = Vec::new();
        for notch in 1..=20 {
            sent.extend(gate.request(notch * 5_000_000));
        }
        assert_eq!(sent, [5_000_000], "un seul seek en cours pendant la rafale");
        assert_eq!(gate.pending(), Some(100_000_000));
        sent.extend(gate.completed());
        assert_eq!(sent, [5_000_000, 100_000_000], "le dernier l'emporte");
        assert_eq!(gate.completed(), None);
        assert!(!gate.is_in_flight());
    }

    #[test]
    fn given_a_seek_in_flight_when_several_complete_calls_come_then_nothing_is_replayed() {
        let mut gate = SeekGate::new();
        let _ = gate.request(1);
        assert_eq!(gate.completed(), None);
        assert_eq!(gate.completed(), None);
        assert_eq!(gate.request(2), Some(2), "après la fin, une nouvelle demande repart aussitôt");
    }

    #[test]
    fn given_a_pending_request_when_reset_then_it_is_forgotten() {
        let mut gate = SeekGate::new();
        let _ = gate.request(1);
        let _ = gate.request(2);
        gate.reset();
        assert_eq!(gate.pending(), None);
        assert_eq!(gate.request(3), Some(3));
    }

    #[test]
    fn given_a_chain_of_pending_requests_when_each_completes_then_the_latest_is_always_the_one_sent() {
        let mut gate = SeekGate::new();
        assert_eq!(gate.request(1), Some(1));
        assert_eq!(gate.request(2), None);
        assert_eq!(gate.completed(), Some(2));
        assert_eq!(gate.request(3), None);
        assert_eq!(gate.request(4), None);
        assert_eq!(gate.completed(), Some(4));
        assert_eq!(gate.completed(), None);
    }
}
