//! D5 : HMAC-SHA256 par Windows CNG et clé locale de 32 octets. Vecteurs de la RFC 4231.
#![cfg(any(windows, target_os = "macos"))]

use utsushi_store::crypto::{KEY_LEN, hmac_sha256, random_key};

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn rfc4231_cas_1() {
    let mac = hmac_sha256(&[0x0b; 20], b"Hi There").expect("hmac");
    assert_eq!(hex(&mac), "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7");
}

#[test]
fn rfc4231_cas_2() {
    let mac = hmac_sha256(b"Jefe", b"what do ya want for nothing?").expect("hmac");
    assert_eq!(hex(&mac), "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
}

#[test]
fn rfc4231_cas_3() {
    let mac = hmac_sha256(&[0xaa; 20], &[0xdd; 50]).expect("hmac");
    assert_eq!(hex(&mac), "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe");
}

#[test]
fn rfc4231_cas_6_cle_plus_longue_que_le_bloc() {
    let mac = hmac_sha256(&[0xaa; 131], b"Test Using Larger Than Block-Size Key - Hash Key First").expect("hmac");
    assert_eq!(hex(&mac), "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54");
}

#[test]
fn la_cle_locale_fait_32_octets_et_change_a_chaque_tirage() {
    let first = random_key().expect("clé");
    let second = random_key().expect("clé");
    assert_eq!(first.len(), KEY_LEN);
    assert_eq!(KEY_LEN, 32);
    assert_ne!(first, second, "deux tirages identiques : générateur défaillant");
    assert_ne!(first, [0u8; KEY_LEN], "clé nulle");
}

#[test]
fn deux_cles_donnent_deux_identifiants_pour_le_meme_texte() {
    let a = hmac_sha256(&[1u8; 32], b"c:\\videos\\film.mp4").expect("hmac");
    let b = hmac_sha256(&[2u8; 32], b"c:\\videos\\film.mp4").expect("hmac");
    assert_ne!(a, b);
}
