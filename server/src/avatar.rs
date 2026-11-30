//! Images perso : soit une image dessinée livrée avec l'appli (`preset:<id>`), soit une image importée
//! (`img:<empreinte>`), stockée ici et servie seulement à son propriétaire et à ses contacts acceptés.
//!
//! Sécurité : formats bitmap uniquement (PNG, JPEG, GIF, WebP), reconnus par leurs premiers octets et
//! jamais d'après ce que dit le client. Pas de SVG (il peut contenir du script). Servies avec `nosniff`
//! et une CSP qui interdit tout, au cas où quelqu'un ouvrirait l'adresse directement.

use axum::{
    body::Bytes,
    extract::{Path, State},
    http::{header, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;

use crate::{
    auth::{publish_profile, AuthUser},
    db,
    error::{AppError, AppResult},
    AppState,
};

/// Taille maximale d'une image perso (un GIF animé de 96×96 tient largement).
pub const MAX_BYTES: usize = 512 * 1024;

/// Type d'image d'après la signature du fichier.
fn sniff(data: &[u8]) -> Option<&'static str> {
    match data {
        [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, ..] => Some("image/png"),
        [0xFF, 0xD8, 0xFF, ..] => Some("image/jpeg"),
        [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..] => Some("image/gif"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("image/webp"),
        _ => None,
    }
}

/// Image dessinée : identifiant court, lettres minuscules, chiffres et tirets.
pub async fn set_preset(db: &SqlitePool, user_id: i64, id: &str) -> AppResult<()> {
    let ok = !id.is_empty() && id.len() <= 32 && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !ok {
        return Err(AppError::bad("Image perso inconnue."));
    }
    let mut tx = db.begin().await?;
    sqlx::query("UPDATE users SET avatar = ? WHERE id = ?").bind(format!("preset:{id}")).bind(user_id).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM avatar_images WHERE user_id = ?").bind(user_id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

/// `PUT /api/me/avatar` : le corps de la requête est l'image elle-même.
pub async fn upload(State(st): State<AppState>, user: AuthUser, body: Bytes) -> AppResult<Json<Value>> {
    if body.len() > MAX_BYTES {
        return Err(AppError::bad("Image trop lourde (512 Ko maximum)."));
    }
    let mime = sniff(&body).ok_or_else(|| AppError::bad("Format non accepté : PNG, JPEG, GIF ou WebP."))?;
    // L'empreinte sert de numéro de version : l'appli peut garder l'image en cache tant qu'elle ne change pas.
    let version = hex::encode(&Sha256::digest(&body)[..8]);
    let mut tx = st.db.begin().await?;
    sqlx::query("INSERT INTO avatar_images (user_id, mime, data) VALUES (?, ?, ?)
                 ON CONFLICT(user_id) DO UPDATE SET mime = excluded.mime, data = excluded.data")
        .bind(user.id)
        .bind(mime)
        .bind(body.as_ref())
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE users SET avatar = ? WHERE id = ?").bind(format!("img:{version}")).bind(user.id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(publish_profile(&st, user.id).await?))
}

/// `GET /api/avatar/{identifiant}` : réservé au propriétaire et à ses contacts acceptés.
pub async fn get(State(st): State<AppState>, user: AuthUser, Path(username): Path<String>) -> AppResult<Response> {
    let not_found = || AppError::not_found("Pas d'image perso.");
    let (owner_id, ..) = db::user_by_name(&st.db, &username.to_lowercase()).await?.ok_or_else(not_found)?;
    if owner_id != user.id {
        match db::contact_state(&st.db, user.id, owner_id).await? {
            Some((_, status)) if status == "accepted" && !db::is_blocked(&st.db, owner_id, user.id).await? => {}
            _ => return Err(not_found()), // même réponse qu'un compte inexistant : pas d'énumération
        }
    }
    let (mime, data): (String, Vec<u8>) = sqlx::query_as("SELECT mime, data FROM avatar_images WHERE user_id = ?")
        .bind(owner_id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(not_found)?;
    let mime = HeaderValue::from_str(&mime).map_err(|e| AppError::Internal(e.to_string()))?;
    Ok((
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, mime),
            (header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff")),
            (header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("default-src 'none'")),
            // L'adresse porte la version (?v=…) : l'appli peut la garder en cache.
            (header::CACHE_CONTROL, HeaderValue::from_static("private, max-age=31536000, immutable")),
        ],
        data,
    )
        .into_response())
}
