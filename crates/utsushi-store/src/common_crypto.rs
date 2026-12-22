//! CommonCrypto (macOS) : clé aléatoire et HMAC-SHA256, avec les mêmes fonctions que `cng.rs` sous Windows. Seul fichier
//! macOS de la crate qui contient du `unsafe`.

#![allow(unsafe_code)]

use crate::error::StoreError;
use std::ffi::c_void;

/// Taille de la clé locale, en octets.
pub const KEY_LEN: usize = 32;
/// Taille d'un HMAC-SHA256, en octets.
pub const MAC_LEN: usize = 32;

/// `kCCHmacAlgSHA256` (`CommonCrypto/CommonHMAC.h`).
const HMAC_SHA256: u32 = 2;

// Dans libSystem, que tout programme macOS charge déjà.
unsafe extern "C" {
    fn CCRandomGenerateBytes(bytes: *mut c_void, count: usize) -> i32;
    fn CCHmac(
        algorithm: u32,
        key: *const c_void,
        key_length: usize,
        data: *const c_void,
        data_length: usize,
        mac_out: *mut c_void,
    );
}

/// Tire 32 octets du générateur aléatoire du système.
pub fn random_key() -> Result<[u8; KEY_LEN], StoreError> {
    let mut key = [0u8; KEY_LEN];
    // SAFETY : le tampon est valide pour la longueur donnée.
    let status = unsafe { CCRandomGenerateBytes(key.as_mut_ptr().cast(), key.len()) };
    if status == 0 { Ok(key) } else { Err(StoreError::Crypto(status)) }
}

/// HMAC-SHA256 de `data` avec `key`. Ne peut pas échouer ici ; `Result` pour la même signature que sous Windows.
pub fn hmac_sha256(key: &[u8], data: &[u8]) -> Result<[u8; MAC_LEN], StoreError> {
    let mut mac = [0u8; MAC_LEN];
    // SAFETY : `key` et `data` sont valides pour leur longueur, et SHA-256 écrit exactement `MAC_LEN` octets.
    unsafe {
        CCHmac(HMAC_SHA256, key.as_ptr().cast(), key.len(), data.as_ptr().cast(), data.len(), mac.as_mut_ptr().cast());
    }
    Ok(mac)
}
