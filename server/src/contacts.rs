//! Contacts, à l'ancienne : on invite quelqu'un par son identifiant, il accepte ou refuse.
//! Tant qu'il n'a pas accepté, il est impossible de lui écrire.

use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{
    auth::AuthUser,
    db,
    error::{AppError, AppResult},
    now, AppState,
};

/// Contacts acceptés (avec leur statut en direct), invitations reçues et invitations envoyées.
pub async fn list(State(st): State<AppState>, user: AuthUser) -> AppResult<Json<Value>> {
    let rows: Vec<(i64, String, String, String, String, String, i64)> = sqlx::query_as(
        "SELECT u.id, u.username, u.display_name, u.personal_message, u.avatar, c.status, c.requester_id
         FROM contacts c
         JOIN users u ON u.id = CASE WHEN c.requester_id = ? THEN c.addressee_id ELSE c.requester_id END
         WHERE c.requester_id = ? OR c.addressee_id = ?
         ORDER BY u.username",
    )
    .bind(user.id)
    .bind(user.id)
    .bind(user.id)
    .fetch_all(&st.db)
    .await?;

    let blocked_by_me: Vec<(i64, String)> = sqlx::query_as(
        "SELECT u.id, u.username FROM blocks b JOIN users u ON u.id = b.blocked_id WHERE b.blocker_id = ? ORDER BY u.username",
    )
    .bind(user.id)
    .fetch_all(&st.db)
    .await?;
    let (mut contacts, mut incoming, mut outgoing) = (Vec::new(), Vec::new(), Vec::new());
    for (id, username, display_name, personal_message, avatar, status, requester) in rows {
        if status == "accepted" {
            // Quelqu'un qui m'a bloqué m'apparaît toujours hors ligne
            let status = if db::is_blocked(&st.db, id, user.id).await? { "offline".into() } else { st.hub.visible_status(id).await };
            let last_seen = if status == "offline" { db::last_seen_for(&st.db, user.id, id).await? } else { None };
            contacts.push(json!({
                "last_seen": last_seen,
                "username": username,
                "display_name": display_name,
                "personal_message": personal_message,
                "avatar": avatar,
                "status": status,
                "blocked": blocked_by_me.iter().any(|(b, _)| *b == id),
            }));
        } else if requester == user.id {
            outgoing.push(json!({ "username": username, "display_name": display_name }));
        } else {
            incoming.push(json!({ "username": username, "display_name": display_name }));
        }
    }
    let blocked: Vec<&String> = blocked_by_me.iter().map(|(_, u)| u).collect();
    Ok(Json(json!({ "contacts": contacts, "incoming": incoming, "outgoing": outgoing, "blocked": blocked })))
}

#[derive(Deserialize)]
pub struct AddReq {
    username: String,
}

/// Inviter quelqu'un. S'il nous avait déjà invités, ça vaut acceptation.
pub async fn request(State(st): State<AppState>, user: AuthUser, Json(req): Json<AddReq>) -> AppResult<Json<Value>> {
    let target = req.username.trim().to_lowercase();
    if target == user.username {
        return Err(AppError::bad("Tu ne peux pas t'ajouter toi-même… même si tu es très sympa."));
    }
    let Some((target_id, target_name, _, _)) = db::user_by_name(&st.db, &target).await? else {
        return Err(AppError::not_found("Aucun compte avec cet identifiant."));
    };
    if db::is_blocked(&st.db, user.id, target_id).await? {
        return Err(AppError::conflict("Tu as bloqué ce compte : débloque-le d'abord."));
    }
    // Bloqué par la cible : on répond comme si l'invitation était partie (elle ne l'apprend pas,
    // et toi non plus), mais rien n'est enregistré ni envoyé.
    if db::is_blocked(&st.db, target_id, user.id).await? {
        return Ok(Json(json!({ "state": "pending" })));
    }

    match db::contact_state(&st.db, user.id, target_id).await? {
        Some((_, status)) if status == "accepted" => Err(AppError::conflict("Vous êtes déjà en contact.")),
        Some((requester, _)) if requester == user.id => {
            Err(AppError::conflict("Invitation déjà envoyée, en attente de réponse."))
        }
        Some(_) => {
            let status = accept_pair(&st, target_id, user.id, &user.username).await?;
            Ok(Json(json!({ "state": "accepted", "status": status })))
        }
        None => {
            sqlx::query("INSERT INTO contacts (requester_id, addressee_id, status, created_at) VALUES (?, ?, 'pending', ?)")
                .bind(user.id)
                .bind(target_id)
                .bind(now())
                .execute(&st.db)
                .await?;
            let me = db::user_by_id(&st.db, user.id).await?.map(|u| u.2).unwrap_or_default();
            st.hub
                .send_to(target_id, &json!({ "type": "contact_request", "from": user.username, "display_name": me }))
                .await;
            tracing::debug!("invitation {} -> {}", user.username, target_name);
            Ok(Json(json!({ "state": "pending" })))
        }
    }
}

/// Accepter l'invitation de `username`.
pub async fn accept(State(st): State<AppState>, user: AuthUser, Path(username): Path<String>) -> AppResult<Json<Value>> {
    let other = username.trim().to_lowercase();
    let Some((other_id, ..)) = db::user_by_name(&st.db, &other).await? else {
        return Err(AppError::not_found("Aucun compte avec cet identifiant."));
    };
    match db::contact_state(&st.db, user.id, other_id).await? {
        Some((requester, status)) if requester == other_id && status == "pending" => {
            let status = accept_pair(&st, other_id, user.id, &user.username).await?;
            Ok(Json(json!({ "state": "accepted", "status": status })))
        }
        _ => Err(AppError::not_found("Aucune invitation de ce compte.")),
    }
}

/// Valide le lien, prévient celui qui avait invité, et renvoie son statut actuel.
async fn accept_pair(st: &AppState, requester_id: i64, accepter_id: i64, accepter_name: &str) -> AppResult<String> {
    sqlx::query("UPDATE contacts SET status = 'accepted' WHERE requester_id = ? AND addressee_id = ?")
        .bind(requester_id)
        .bind(accepter_id)
        .execute(&st.db)
        .await?;
    let accepter_status = st.hub.visible_status(accepter_id).await;
    st.hub
        .send_to(requester_id, &json!({ "type": "contact_accepted", "user": accepter_name, "status": accepter_status }))
        .await;
    Ok(st.hub.visible_status(requester_id).await)
}

/// Bloquer un compte : il ne peut plus m'écrire, m'inviter, ouvrir une conversation chiffrée avec moi,
/// ni voir ma présence, mon profil ou mon image. Il n'en est pas prévenu. Une invitation de sa part
/// est refusée au passage. Le lien de contact est gardé : débloquer remet tout comme avant.
pub async fn block(State(st): State<AppState>, user: AuthUser, Path(username): Path<String>) -> AppResult<StatusCode> {
    let other = username.trim().to_lowercase();
    let Some((other_id, ..)) = db::user_by_name(&st.db, &other).await? else {
        return Err(AppError::not_found("Aucun compte avec cet identifiant."));
    };
    if other_id == user.id {
        return Err(AppError::bad("Impossible de se bloquer soi-même."));
    }
    sqlx::query("INSERT OR IGNORE INTO blocks (blocker_id, blocked_id, created_at) VALUES (?, ?, ?)")
        .bind(user.id)
        .bind(other_id)
        .bind(now())
        .execute(&st.db)
        .await?;
    sqlx::query("DELETE FROM contacts WHERE requester_id = ? AND addressee_id = ? AND status = 'pending'")
        .bind(other_id)
        .bind(user.id)
        .execute(&st.db)
        .await?;
    // Ses messages déjà en attente pour moi ne seront pas livrés
    sqlx::query("DELETE FROM pending_messages WHERE recipient_id = ? AND sender_id = ?")
        .bind(user.id)
        .bind(other_id)
        .execute(&st.db)
        .await?;
    // De son côté, je passe simplement hors ligne
    st.hub.send_to(other_id, &json!({ "type": "presence", "user": user.username, "status": "offline" })).await;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn unblock(State(st): State<AppState>, user: AuthUser, Path(username): Path<String>) -> AppResult<StatusCode> {
    let other = username.trim().to_lowercase();
    let Some((other_id, ..)) = db::user_by_name(&st.db, &other).await? else {
        return Err(AppError::not_found("Aucun compte avec cet identifiant."));
    };
    sqlx::query("DELETE FROM blocks WHERE blocker_id = ? AND blocked_id = ?").bind(user.id).bind(other_id).execute(&st.db).await?;
    if db::are_contacts(&st.db, user.id, other_id).await? {
        let status = st.hub.visible_status(user.id).await;
        st.hub.send_to(other_id, &json!({ "type": "presence", "user": user.username, "status": status })).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Refuser une invitation, annuler la sienne, ou retirer un contact.
pub async fn remove(State(st): State<AppState>, user: AuthUser, Path(username): Path<String>) -> AppResult<StatusCode> {
    let other = username.trim().to_lowercase();
    let Some((other_id, ..)) = db::user_by_name(&st.db, &other).await? else {
        return Err(AppError::not_found("Aucun compte avec cet identifiant."));
    };
    let done = sqlx::query(
        "DELETE FROM contacts WHERE (requester_id = ? AND addressee_id = ?) OR (requester_id = ? AND addressee_id = ?)",
    )
    .bind(user.id)
    .bind(other_id)
    .bind(other_id)
    .bind(user.id)
    .execute(&st.db)
    .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::not_found("Ce compte n'est pas dans tes contacts."));
    }
    st.hub.send_to(other_id, &json!({ "type": "contact_removed", "user": user.username })).await;
    Ok(StatusCode::NO_CONTENT)
}
