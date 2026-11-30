//! Double authentification par application (Google Authenticator, Aegis, 2FAS…) : TOTP, RFC 6238.
//! SHA-1, 6 chiffres, pas de 30 s : les réglages par défaut que toutes les applis comprennent.
//!
//! - activation en deux temps : `setup` (mot de passe) génère un secret « en attente » et son QR code,
//!   `confirm` (premier code) l'active ; un secret jamais confirmé ne sert à rien ;
//! - désactivation : mot de passe + code ;
//! - anti-rejeu : un code accepté ne peut plus resservir (on retient le dernier pas de temps utilisé) ;
//! - la phrase de récupération reste la clé maîtresse : `recover` désactive aussi la 2FA.

use axum::{extract::State, http::StatusCode, Json};
use data_encoding::BASE32_NOPAD;
use hmac::{Hmac, Mac};
use serde::Deserialize;
use serde_json::{json, Value};
use sha1::Sha1;
use sqlx::SqlitePool;

use crate::{
    auth::{rand_bytes, verify_password_of, AuthUser},
    error::{AppError, AppResult},
    now, AppState,
};

const STEP: i64 = 30;
const DIGITS: u32 = 6;

fn code_at(secret: &[u8], step: i64) -> u32 {
    let mut mac = Hmac::<Sha1>::new_from_slice(secret).expect("HMAC accepte toute taille de clé");
    mac.update(&(step as u64).to_be_bytes());
    let h = mac.finalize().into_bytes();
    let off = (h[19] & 0x0f) as usize;
    let bin = u32::from_be_bytes([h[off] & 0x7f, h[off + 1], h[off + 2], h[off + 3]]);
    bin % 10u32.pow(DIGITS)
}

/// Pas de temps du code s'il est valide (±1 pas, pour les horloges un peu décalées).
fn matching_step(secret_b32: &str, code: &str, at: i64) -> Option<i64> {
    let code = code.trim().replace(' ', "");
    if code.len() != DIGITS as usize || !code.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let want: u32 = code.parse().ok()?;
    let secret = BASE32_NOPAD.decode(secret_b32.as_bytes()).ok()?;
    let now_step = at / STEP;
    // Comparaison sur les trois pas, sans sortie anticipée sur le résultat
    let mut found = None;
    for s in [now_step - 1, now_step, now_step + 1] {
        if code_at(&secret, s) == want && found.is_none() {
            found = Some(s);
        }
    }
    found
}

/// Vérifie un code pour un compte et le « consomme ». `Ok(false)` : code faux ou déjà utilisé.
pub async fn check_and_consume(db: &SqlitePool, user_id: i64, secret: &str, code: &str) -> sqlx::Result<bool> {
    let Some(step) = matching_step(secret, code, now()) else { return Ok(false) };
    // Mise à jour conditionnelle : atomique, donc deux connexions simultanées ne peuvent pas réutiliser le même code
    let r = sqlx::query("UPDATE users SET totp_last_step = ? WHERE id = ? AND totp_last_step < ?")
        .bind(step)
        .bind(user_id)
        .bind(step)
        .execute(db)
        .await?;
    Ok(r.rows_affected() == 1)
}

/// Secret actif d'un compte (None = 2FA désactivée).
pub async fn secret_of(db: &SqlitePool, user_id: i64) -> sqlx::Result<Option<String>> {
    let row: Option<(Option<String>,)> =
        sqlx::query_as("SELECT totp_secret FROM users WHERE id = ?").bind(user_id).fetch_optional(db).await?;
    Ok(row.and_then(|r| r.0))
}

pub async fn status(State(st): State<AppState>, user: AuthUser) -> AppResult<Json<Value>> {
    Ok(Json(json!({ "enabled": secret_of(&st.db, user.id).await?.is_some() })))
}

#[derive(Deserialize)]
pub struct PasswordReq {
    password: String,
}

pub async fn setup(State(st): State<AppState>, user: AuthUser, Json(req): Json<PasswordReq>) -> AppResult<Json<Value>> {
    verify_password_of(&st, user.id, &user.username, req.password).await?;
    if secret_of(&st.db, user.id).await?.is_some() {
        return Err(AppError::conflict("La double authentification est déjà activée."));
    }
    let secret = BASE32_NOPAD.encode(&rand_bytes::<20>());
    sqlx::query("UPDATE users SET totp_pending = ? WHERE id = ?").bind(&secret).bind(user.id).execute(&st.db).await?;
    // Identifiant : uniquement [a-z0-9_.], rien à encoder dans l'adresse
    let uri = format!(
        "otpauth://totp/Ploc:{u}?secret={secret}&issuer=Ploc&algorithm=SHA1&digits={DIGITS}&period={STEP}",
        u = user.username
    );
    let qr = qrcode::QrCode::new(uri.as_bytes())
        .map_err(|e| AppError::Internal(e.to_string()))?
        .render::<qrcode::render::svg::Color>()
        .min_dimensions(180, 180)
        .quiet_zone(true)
        .build();
    Ok(Json(json!({ "secret": secret, "uri": uri, "qr_svg": qr })))
}

#[derive(Deserialize)]
pub struct CodeReq {
    code: String,
}

pub async fn confirm(State(st): State<AppState>, user: AuthUser, Json(req): Json<CodeReq>) -> AppResult<StatusCode> {
    let key = format!("2fa:{}", user.username);
    if !st.limiter.allowed(&key) {
        return Err(AppError::TooManyRequests("Trop de tentatives. Réessaie dans 15 minutes.".into()));
    }
    let (pending,): (Option<String>,) =
        sqlx::query_as("SELECT totp_pending FROM users WHERE id = ?").bind(user.id).fetch_one(&st.db).await?;
    let Some(secret) = pending else {
        return Err(AppError::bad("Recommence l'activation depuis le début."));
    };
    if !check_and_consume(&st.db, user.id, &secret, &req.code).await? {
        st.limiter.fail(&key);
        return Err(AppError::bad("Code incorrect. Vérifie l'heure de ton téléphone et réessaie."));
    }
    st.limiter.reset(&key);
    sqlx::query("UPDATE users SET totp_secret = totp_pending, totp_pending = NULL WHERE id = ?")
        .bind(user.id)
        .execute(&st.db)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct DisableReq {
    password: String,
    code: String,
}

pub async fn disable(State(st): State<AppState>, user: AuthUser, Json(req): Json<DisableReq>) -> AppResult<StatusCode> {
    verify_password_of(&st, user.id, &user.username, req.password).await?;
    let Some(secret) = secret_of(&st.db, user.id).await? else { return Ok(StatusCode::NO_CONTENT) };
    let key = format!("2fa:{}", user.username);
    if !st.limiter.allowed(&key) {
        return Err(AppError::TooManyRequests("Trop de tentatives. Réessaie dans 15 minutes.".into()));
    }
    if !check_and_consume(&st.db, user.id, &secret, &req.code).await? {
        st.limiter.fail(&key);
        return Err(AppError::bad("Code incorrect."));
    }
    st.limiter.reset(&key);
    sqlx::query("UPDATE users SET totp_secret = NULL, totp_pending = NULL WHERE id = ?").bind(user.id).execute(&st.db).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Vecteurs officiels de la RFC 6238 (annexe B), en SHA-1, tronqués à 6 chiffres.
    #[test]
    fn vecteurs_rfc6238() {
        let key = b"12345678901234567890";
        for (t, code) in [(59, 287082), (1111111109, 81804), (1111111111, 50471), (1234567890, 5924), (2000000000, 279037)] {
            assert_eq!(code_at(key, t / STEP), code, "t = {t}");
        }
    }

    #[test]
    fn fenetre_et_format() {
        let b32 = BASE32_NOPAD.encode(b"12345678901234567890");
        assert_eq!(matching_step(&b32, "287082", 59), Some(1));
        assert_eq!(matching_step(&b32, "287 082", 59 + 30), Some(1)); // 30 s de retard : accepté
        assert_eq!(matching_step(&b32, "287082", 59 + 90), None); // trop vieux
        assert_eq!(matching_step(&b32, "28708", 59), None);
        assert_eq!(matching_step(&b32, "abcdef", 59), None);
    }
}
