//! Heure du poste : secondes Unix pour le stockage (dates des récents et de la reprise) et date locale affichée.
#![allow(unsafe_code)]

use std::time::{SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};

/// Secondes écoulées depuis le 1er janvier 1970 (UTC) ; 0 si l'horloge est avant 1970.
pub fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_secs())
}

/// Secondes entre 1601 (origine de FILETIME) et 1970.
const UNIX_TO_FILETIME_SECS: u64 = 11_644_473_600;

/// La date locale d'un instant, au format `jj/mm/aaaa` de la maquette ; `--/--/----` si Windows ne la donne pas.
pub fn local_date(unix_secs: u64) -> String {
    local_parts(unix_secs)
        .map_or_else(|| "--/--/----".to_owned(), |(year, month, day)| format!("{day:02}/{month:02}/{year:04}"))
}

fn local_parts(unix_secs: u64) -> Option<(u16, u16, u16)> {
    let ticks = unix_secs.checked_add(UNIX_TO_FILETIME_SECS)?.checked_mul(10_000_000)?;
    let file_time = FILETIME { dwLowDateTime: (ticks & 0xFFFF_FFFF) as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    // SAFETY : structures locales initialisées ; les deux appels n'écrivent que dans `utc` et `local`.
    unsafe {
        FileTimeToSystemTime(&file_time, &mut utc).ok()?;
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).ok()?;
    }
    Some((local.wYear, local.wMonth, local.wDay))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_a_known_instant_when_formatted_then_the_local_date_is_day_month_year() {
        // 2027-01-15 08:00 UTC : le jour local varie de 14 à 16 selon le fuseau, le mois et l'année non.
        let text = local_date(1_800_000_000);
        assert_eq!(text.len(), 10, "{text}");
        assert!(text.ends_with("/01/2027"), "{text}");
        let day: u32 = text[..2].parse().expect("jour");
        assert!((14..=16).contains(&day), "{text}");
    }

    #[test]
    fn given_an_instant_out_of_range_when_formatted_then_a_placeholder_is_shown_and_nothing_fails() {
        assert_eq!(local_date(u64::MAX), "--/--/----");
    }

    #[test]
    fn given_the_clock_when_read_then_it_is_after_the_start_of_the_project() {
        assert!(unix_now() > 1_790_000_000);
    }
}
