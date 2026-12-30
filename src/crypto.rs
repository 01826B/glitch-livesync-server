use crate::engine::{Error, Result};
use argon2::{Algorithm, Argon2, Params, Version};
use base64::{Engine, engine::general_purpose::STANDARD_NO_PAD};
use subtle::ConstantTimeEq;

fn argon() -> Argon2<'static> {
    Argon2::new(
        Algorithm::Argon2id,
        Version::V0x13,
        Params::new(19456, 2, 1, Some(32)).expect("fixed Argon2 parameters"),
    )
}
pub fn hash_password(password: &str) -> String {
    let mut salt = [0; 16];
    getrandom::fill(&mut salt).expect("system random source unavailable");
    let mut hash = [0; 32];
    argon()
        .hash_password_into(password.as_bytes(), &salt, &mut hash)
        .expect("fixed output length");
    format!(
        "$argon2id$v=19$m=19456,t=2,p=1${}${}",
        STANDARD_NO_PAD.encode(salt),
        STANDARD_NO_PAD.encode(hash)
    )
}
pub fn check_password(password: &str, encoded: &str) -> bool {
    let parts: Vec<_> = encoded.split('$').collect();
    if parts.len() != 6
        || parts[1] != "argon2id"
        || parts[2] != "v=19"
        || parts[3] != "m=19456,t=2,p=1"
    {
        return false;
    }
    let (Ok(salt), Ok(hash)) = (
        STANDARD_NO_PAD.decode(parts[4]),
        STANDARD_NO_PAD.decode(parts[5]),
    ) else {
        return false;
    };
    if salt.len() != 16 || hash.len() != 32 {
        return false;
    }
    let mut actual = [0; 32];
    argon()
        .hash_password_into(password.as_bytes(), &salt, &mut actual)
        .is_ok()
        && bool::from(actual.ct_eq(&hash))
}
fn stopped(_: tokio::task::JoinError) -> Error {
    Error::Protocol(503, "unavailable")
}
pub async fn hash_password_blocking(password: String) -> Result<String> {
    tokio::task::spawn_blocking(move || hash_password(&password))
        .await
        .map_err(stopped)
}
pub async fn check_password_blocking(password: String, encoded: String) -> Result<bool> {
    tokio::task::spawn_blocking(move || check_password(&password, &encoded))
        .await
        .map_err(stopped)
}
pub fn valid_password(s: &str) -> bool {
    s.chars().count() >= 15 && s.len() <= 1024
}
