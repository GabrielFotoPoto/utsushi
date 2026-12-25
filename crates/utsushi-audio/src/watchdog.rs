//! Surveillance du décodeur AAC de Windows, qui peut ne jamais rendre la main sur un paquet abîmé. Seul le fils sait
//! s'il est bloqué dans le décodeur ou simplement lent à lire : il se termine alors lui-même avec
//! [`EXIT_DECODER_STUCK`](crate::EXIT_DECODER_STUCK), et le principal relance le son.
//!
//! Armée dans le seul processus fils ([`arm`]) : ailleurs, [`enter`] ne coûte qu'un compteur.
#![allow(unsafe_code)]

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use windows::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, FILETIME, HANDLE};
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentThread, GetThreadTimes, TerminateProcess};

/// La durée se compte en réveils de ce fil, pas à l'horloge : une mise en veille du PC n'en ajoute qu'un.
const TICK: Duration = Duration::from_millis(100);
/// Le blocage observé est une boucle qui consomme le processeur : environ 2 s dans le même appel, dont l'essentiel à
/// calculer. Sous forte charge le temps de calcul s'accumule moins vite, et la sortie attend d'autant.
const BUSY_TICKS: u32 = 20;
const BUSY_CPU_MS: u64 = 1_500;
/// Un appel qui attend sans calculer : bien plus de patience.
const IDLE_TICKS: u32 = 100;
const STACK_BYTES: usize = 64 * 1024;

/// Impair : un appel au décodeur est en cours.
static CALLS: AtomicU64 = AtomicU64::new(0);

/// Un appel au décodeur, à garder le temps qu'il dure. Le décodage tient sur un seul fil.
pub(crate) struct Call;

pub(crate) fn enter() -> Call {
    CALLS.fetch_add(1, Ordering::Release);
    Call
}

impl Drop for Call {
    fn drop(&mut self) {
        CALLS.fetch_add(1, Ordering::Release);
    }
}

/// Surveille le fil courant. Sans fil de surveillance (échec de création), le décodage continue sans lui.
pub(crate) fn arm() {
    let mut handle = HANDLE::default();
    // SAFETY : duplique la pseudo-poignée du fil courant en une poignée lisible d'un autre fil, jamais fermée : elle
    // vit autant que le processus.
    let duplicated = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            GetCurrentThread(),
            GetCurrentProcess(),
            &mut handle,
            0,
            false,
            DUPLICATE_SAME_ACCESS,
        )
    };
    if duplicated.is_err() {
        return;
    }
    let decoding = handle.0 as isize;
    let _ = std::thread::Builder::new().stack_size(STACK_BYTES).spawn(move || watch(decoding));
}

fn watch(decoding: isize) {
    let mut stall = Stall::default();
    loop {
        std::thread::sleep(TICK);
        if stall.observe(CALLS.load(Ordering::Acquire), cpu_ms(decoding)) {
            // SAFETY : arrêt du processus courant. `TerminateProcess` et non `exit` : aucun détachement de DLL, qui
            // attendrait un verrou tenu par le fil coincé.
            let _ = unsafe { TerminateProcess(GetCurrentProcess(), crate::EXIT_DECODER_STUCK) };
        }
    }
}

/// Temps de calcul du fil, en millisecondes ; 0 s'il est illisible (seule la patience longue joue alors).
fn cpu_ms(thread: isize) -> u64 {
    let (mut created, mut exited) = (FILETIME::default(), FILETIME::default());
    let (mut kernel, mut user) = (FILETIME::default(), FILETIME::default());
    // SAFETY : poignée de fil valide (voir `arm`), sorties locales.
    let read = unsafe { GetThreadTimes(HANDLE(thread as *mut _), &mut created, &mut exited, &mut kernel, &mut user) };
    let ms = |t: FILETIME| ((u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)) / 10_000;
    if read.is_ok() { ms(kernel) + ms(user) } else { 0 }
}

/// Depuis combien de réveils le même appel est en cours.
#[derive(Debug, Default)]
struct Stall {
    call: u64,
    ticks: u32,
    cpu_at_start: u64,
}

impl Stall {
    fn observe(&mut self, call: u64, cpu_ms: u64) -> bool {
        if call != self.call || call.is_multiple_of(2) {
            *self = Stall { call, ticks: 0, cpu_at_start: cpu_ms };
            return false;
        }
        self.ticks = self.ticks.saturating_add(1);
        let computed = cpu_ms.saturating_sub(self.cpu_at_start);
        (self.ticks >= BUSY_TICKS && computed >= BUSY_CPU_MS) || self.ticks >= IDLE_TICKS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Premier réveil auquel un appel unique, qui calcule `cpu_per_tick` ms par réveil, est tenu pour bloqué.
    fn stuck_at(cpu_per_tick: u64) -> Option<u64> {
        let mut stall = Stall::default();
        (0..=1_000).find(|tick| stall.observe(1, tick * cpu_per_tick))
    }

    #[test]
    fn chaque_appel_au_decodeur_aac_du_systeme_est_surveille() {
        // AudioSpecificConfig AAC-LC 48 kHz stéréo ; le paquet de synthèse n'a pas besoin d'être décodable.
        let mut decoder = crate::mft_aac::MftAacDecoder::new(48_000, 2, &[0x11, 0x90]).expect("décodeur AAC");
        let mut out = Vec::new();
        let counted = |call: &mut dyn FnMut()| {
            let before = CALLS.load(Ordering::Acquire);
            call();
            CALLS.load(Ordering::Acquire) - before
        };
        // Une entrée et une sortie par appel.
        assert_eq!(
            counted(&mut || {
                let _ = decoder.decode_packet(&[0; 8], &mut out);
            }),
            2,
            "decode_packet"
        );
        assert_eq!(
            counted(&mut || {
                let _ = decoder.finish(&mut out);
            }),
            2,
            "finish"
        );
        assert_eq!(
            counted(&mut || {
                let _ = decoder.reset();
            }),
            2,
            "reset"
        );
    }

    #[test]
    fn un_appel_qui_boucle_est_bloque_apres_deux_secondes() {
        assert_eq!(stuck_at(100), Some(u64::from(BUSY_TICKS)));
    }

    #[test]
    fn sous_forte_charge_on_attend_le_temps_de_calcul() {
        assert_eq!(stuck_at(30), Some(50));
    }

    #[test]
    fn un_appel_qui_attend_a_dix_secondes() {
        assert_eq!(stuck_at(0), Some(u64::from(IDLE_TICKS)));
    }

    #[test]
    fn des_appels_qui_se_suivent_ou_aucun_appel_ne_sont_jamais_bloques() {
        let mut stall = Stall::default();
        // Un appel différent à chaque réveil, puis 225 s à lire le disque hors du décodeur.
        assert!((0..500u64).all(|i| !stall.observe(2 * i + 1, i * 100)));
        assert!((0..2_250u64).all(|i| !stall.observe(1_000, i * 100)));
    }
}
