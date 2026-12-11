//! Windows CNG : clé aléatoire et HMAC-SHA256 (D5). Seul fichier de la crate qui contient du `unsafe`.
//!
//! `BCryptHash` avec le pseudo-handle `BCRYPT_HMAC_SHA256_ALG_HANDLE` calcule le HMAC en un appel, sans
//! fournisseur ouvert ni poignée à refermer (équivalent de `BCRYPT_ALG_HANDLE_HMAC_FLAG` du cadrage, Windows 10 et suivants).

#![allow(unsafe_code)]

use crate::error::StoreError;
use windows::Win32::Security::Cryptography::{
    BCRYPT_HMAC_SHA256_ALG_HANDLE, BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom, BCryptHash,
};

/// Taille de la clé locale, en octets.
pub const KEY_LEN: usize = 32;
/// Taille d'un HMAC-SHA256, en octets.
pub const MAC_LEN: usize = 32;

/// Tire 32 octets du générateur aléatoire du système.
pub fn random_key() -> Result<[u8; KEY_LEN], StoreError> {
    let mut key = [0u8; KEY_LEN];
    // SAFETY: le tampon est valide pour sa longueur ; le générateur du système n'exige aucun fournisseur.
    let status = unsafe { BCryptGenRandom(None, &mut key, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    if status.is_ok() { Ok(key) } else { Err(StoreError::Crypto(status.0)) }
}

/// HMAC-SHA256 de `data` avec `key`.
pub fn hmac_sha256(key: &[u8], data: &[u8]) -> Result<[u8; MAC_LEN], StoreError> {
    let mut mac = [0u8; MAC_LEN];
    // SAFETY: les trois tampons sont valides pour leur longueur ; le pseudo-handle est une constante du système.
    let status = unsafe { BCryptHash(BCRYPT_HMAC_SHA256_ALG_HANDLE, Some(key), data, &mut mac) };
    if status.is_ok() { Ok(mac) } else { Err(StoreError::Crypto(status.0)) }
}
