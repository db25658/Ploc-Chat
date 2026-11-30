//! Annuaire des clés publiques de chiffrement (KeyPackages MLS).
//!
//! Chaque appli dépose des KeyPackages : des clés publiques à usage unique, signées par l'appareil.
//! Pour ouvrir une conversation chiffrée, un contact en récupère un (et il est aussitôt supprimé).
//! Un KeyPackage « de dernier recours » est gardé et resservi quand il n'y a plus que lui.
//!
//! Le serveur ne peut ni lire ni fabriquer ces clés : il les stocke et les distribue. S'il en
//! substituait une, l'appli de l'autre côté le verrait (identité vérifiée, clé épinglée).

use axum::{
    extract::{Path, State},
    Json,
};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{
    auth::AuthUser,
    db,
    error::{AppError, AppResult},
    now, AppState,
};

const MAX_STORED: i64 = 100;
const MAX_BYTES: usize = 8 * 1024;
/// En dessous, l'appli du propriétaire est invitée à en redéposer
pub const LOW_WATER: i64 = 10;

#[derive(Deserialize)]
pub struct UploadReq {
    #[serde(default)]
    key_packages: Vec<String>,
    #[serde(default)]
    last_resort: Option<String>,
    /// Nouvel appareil : les anciens KeyPackages (dont il n'a pas les clés privées) sont supprimés
    #[serde(default)]
    replace: bool,
}

fn decode(s: &str) -> AppResult<Vec<u8>> {
    let b = B64.decode(s).map_err(|_| AppError::bad("KeyPackage mal encodé."))?;
    if b.is_empty() || b.len() > MAX_BYTES {
        return Err(AppError::bad("KeyPackage de taille invalide."));
    }
    Ok(b)
}

async fn count(db: &sqlx::SqlitePool, user_id: i64) -> sqlx::Result<(i64, bool)> {
    let (n, lr): (i64, i64) = sqlx::query_as(
        "SELECT COALESCE(SUM(last_resort = 0), 0), COALESCE(SUM(last_resort = 1), 0) FROM key_packages WHERE user_id = ?",
    )
    .bind(user_id)
    .fetch_one(db)
    .await?;
    Ok((n, lr > 0))
}

pub async fn status(State(st): State<AppState>, user: AuthUser) -> AppResult<Json<Value>> {
    let (n, lr) = count(&st.db, user.id).await?;
    Ok(Json(json!({ "count": n, "last_resort": lr })))
}

pub async fn upload(State(st): State<AppState>, user: AuthUser, Json(req): Json<UploadReq>) -> AppResult<Json<Value>> {
    let list = req.key_packages.iter().map(|k| decode(k)).collect::<AppResult<Vec<_>>>()?;
    let lr = req.last_resort.as_deref().map(decode).transpose()?;
    if list.len() as i64 > MAX_STORED {
        return Err(AppError::bad("Trop de KeyPackages d'un coup."));
    }
    let mut tx = st.db.begin().await?;
    if req.replace {
        sqlx::query("DELETE FROM key_packages WHERE user_id = ?").bind(user.id).execute(&mut *tx).await?;
    }
    let (existing,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM key_packages WHERE user_id = ? AND last_resort = 0")
        .bind(user.id)
        .fetch_one(&mut *tx)
        .await?;
    let room = (MAX_STORED - existing).max(0) as usize;
    let t = now();
    for kp in list.into_iter().take(room) {
        sqlx::query("INSERT INTO key_packages (user_id, data, last_resort, created_at) VALUES (?, ?, 0, ?)")
            .bind(user.id)
            .bind(kp)
            .bind(t)
            .execute(&mut *tx)
            .await?;
    }
    if let Some(kp) = lr {
        sqlx::query("DELETE FROM key_packages WHERE user_id = ? AND last_resort = 1").bind(user.id).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO key_packages (user_id, data, last_resort, created_at) VALUES (?, ?, 1, ?)")
            .bind(user.id)
            .bind(kp)
            .bind(t)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    let (n, lr) = count(&st.db, user.id).await?;
    Ok(Json(json!({ "count": n, "last_resort": lr })))
}

/// Récupère un KeyPackage d'un contact accepté (et le supprime, sauf celui de dernier recours).
pub async fn claim(State(st): State<AppState>, user: AuthUser, Path(username): Path<String>) -> AppResult<Json<Value>> {
    let none = || AppError::not_found("Ce contact n'a pas encore de clés de chiffrement : il doit se connecter une fois avec la dernière version de Ploc.");
    let (owner, ..) = db::user_by_name(&st.db, &username.to_lowercase()).await?.ok_or_else(none)?;
    if owner == user.id || !db::are_contacts(&st.db, user.id, owner).await? || db::is_blocked(&st.db, owner, user.id).await? {
        return Err(none());
    }
    // DELETE … RETURNING : atomique, deux demandes simultanées ne reçoivent jamais le même
    let one: Option<(Vec<u8>,)> = sqlx::query_as(
        "DELETE FROM key_packages WHERE id = (SELECT id FROM key_packages WHERE user_id = ? AND last_resort = 0 ORDER BY id LIMIT 1)
         RETURNING data",
    )
    .bind(owner)
    .fetch_optional(&st.db)
    .await?;
    let data = match one {
        Some((d,)) => d,
        None => {
            let lr: Option<(Vec<u8>,)> =
                sqlx::query_as("SELECT data FROM key_packages WHERE user_id = ? AND last_resort = 1 LIMIT 1")
                    .bind(owner)
                    .fetch_optional(&st.db)
                    .await?;
            lr.ok_or_else(none)?.0
        }
    };
    let (left, _) = count(&st.db, owner).await?;
    if left < LOW_WATER {
        st.hub.send_to(owner, &json!({ "type": "keypackages_low", "count": left })).await;
    }
    Ok(Json(json!({ "key_package": B64.encode(data) })))
}

