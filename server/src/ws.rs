//! Le temps réel : un WebSocket par appli connectée.
//!
//! 1. L'appli ouvre `/ws` et envoie d'abord `{"type":"auth","token":"…","status":"online"}`
//!    (dans les 10 secondes ; le jeton ne passe jamais dans l'adresse, pour ne pas finir dans des journaux).
//! 2. Le serveur répond `{"type":"ready"}`, livre les messages reçus pendant l'absence, puis prévient
//!    les contacts du nouveau statut.
//! 3. Ensuite, messages acceptés :
//!    - `{"type":"presence","status":"busy"}` : en ligne / occupé / absent / hors ligne (apparaître hors ligne) ;
//!    - `{"type":"send","to":"kevin93","id":"…","payload":"…"}` : relaie un message à un contact ;
//!      avec `"ephemeral":true` (ex. « est en train d'écrire »), il n'est jamais mis en attente :
//!      livré tout de suite, ou oublié si le contact est déconnecté ;
//!    - `{"type":"ping"}`.
//!
//! Le `payload` est opaque pour le serveur (il sera chiffré de bout en bout par MLS). S'il ne peut pas
//! être livré tout de suite, il attend dans la base, puis est supprimé dès sa livraison.

use std::{
    collections::HashMap,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        State,
    },
    response::Response,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::{mpsc, RwLock};

use crate::{auth, db, now, AppState};

pub const STATUSES: &[&str] = &["online", "busy", "away", "offline"];
const MAX_PAYLOAD_BYTES: usize = 64 * 1024;
const MAX_CLIENT_ID: usize = 64;

struct Conn {
    conn_id: u64,
    tx: mpsc::UnboundedSender<String>,
    status: String,
}

/// Les applis connectées en ce moment (une par compte en V1 ; le multi-appareil viendra en V2).
#[derive(Default)]
pub struct Hub {
    conns: RwLock<HashMap<i64, Conn>>,
    next_id: AtomicU64,
}

impl Hub {
    async fn register(&self, user_id: i64, tx: mpsc::UnboundedSender<String>, status: String) -> u64 {
        let conn_id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let old = self.conns.write().await.insert(user_id, Conn { conn_id, tx, status });
        if let Some(old) = old {
            // Connexion depuis un autre endroit : l'ancienne est prévenue puis fermée.
            let _ = old.tx.send(json!({ "type": "replaced" }).to_string());
        }
        conn_id
    }

    /// Renvoie `true` si c'était bien la connexion active (pas une ancienne déjà remplacée).
    /// Retire la connexion si c'est bien la courante ; rend le statut qu'elle avait.
    async fn unregister(&self, user_id: i64, conn_id: u64) -> Option<String> {
        let mut conns = self.conns.write().await;
        if conns.get(&user_id).is_some_and(|c| c.conn_id == conn_id) {
            conns.remove(&user_id).map(|c| c.status)
        } else {
            None
        }
    }

    /// Change le statut ; rend l'ancien.
    async fn set_status(&self, user_id: i64, status: String) -> Option<String> {
        self.conns.write().await.get_mut(&user_id).map(|c| std::mem::replace(&mut c.status, status))
    }

    /// Coupe la connexion d'un compte (sessions révoquées). Renvoie `true` s'il était connecté.
    pub async fn kick(&self, user_id: i64) -> bool {
        match self.conns.write().await.remove(&user_id) {
            Some(c) => {
                // L'appli revient à l'écran de connexion ; le canal fermé termine la connexion.
                let _ = c.tx.send(json!({ "type": "error", "error": "auth" }).to_string());
                true
            }
            None => false,
        }
    }

    /// Envoie un événement à un compte s'il est connecté. Renvoie `false` sinon.
    pub async fn send_to(&self, user_id: i64, msg: &Value) -> bool {
        self.conns.read().await.get(&user_id).is_some_and(|c| c.tx.send(msg.to_string()).is_ok())
    }

    /// Le statut que voient les contacts ("offline" si déconnecté ou en mode « apparaître hors ligne »).
    pub async fn visible_status(&self, user_id: i64) -> String {
        self.conns.read().await.get(&user_id).map(|c| c.status.clone()).unwrap_or_else(|| "offline".into())
    }
}

/// Envoie un événement à tous les contacts acceptés d'un compte.
pub async fn notify_contacts(st: &AppState, user_id: i64, msg: &Value) {
    match db::contact_ids(&st.db, user_id).await {
        Ok(ids) => {
            for id in ids {
                st.hub.send_to(id, msg).await;
            }
        }
        Err(e) => tracing::error!("liste des contacts : {e}"),
    }
}

/// Le compte devient invisible pour ses contacts (déconnexion, ou « apparaître hors ligne ») : on note
/// l'heure, et chaque contact reçoit « hors ligne » avec le « vu il y a » qu'il a le droit de voir.
async fn went_offline(st: &AppState, user_id: i64, username: &str) {
    if let Err(e) = db::set_last_seen(&st.db, user_id).await {
        tracing::error!("vu pour la dernière fois : {e}");
    }
    match db::contact_ids(&st.db, user_id).await {
        Ok(ids) => {
            for id in ids {
                let seen = db::last_seen_for(&st.db, id, user_id).await.ok().flatten();
                st.hub.send_to(id, &json!({ "type": "presence", "user": username, "status": "offline", "last_seen": seen })).await;
            }
        }
        Err(e) => tracing::error!("liste des contacts : {e}"),
    }
}

fn clean_status(s: Option<&str>) -> String {
    s.filter(|s| STATUSES.contains(s)).unwrap_or("online").to_string()
}

pub async fn ws_handler(ws: WebSocketUpgrade, State(st): State<AppState>) -> Response {
    ws.max_message_size(256 * 1024).on_upgrade(move |socket| handle_socket(socket, st))
}

async fn handle_socket(socket: WebSocket, st: AppState) {
    let (mut sink, mut stream) = socket.split();

    // 1. Authentification
    let first = tokio::time::timeout(Duration::from_secs(10), stream.next()).await;
    let Ok(Some(Ok(Message::Text(text)))) = first else { return };
    let Ok(hello) = serde_json::from_str::<Value>(text.as_str()) else { return };
    let user = match (hello["type"].as_str(), hello["token"].as_str()) {
        (Some("auth"), Some(token)) => auth::session_user(&st.db, token).await.ok().flatten(),
        _ => None,
    };
    let Some((user_id, username)) = user else {
        let _ = sink.send(Message::Text(json!({ "type": "error", "error": "auth" }).to_string().into())).await;
        return;
    };
    let status = clean_status(hello["status"].as_str());

    // 2. Enregistrement : tout ce qui part vers l'appli passe par ce canal
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let conn_id = st.hub.register(user_id, tx, status.clone()).await;
    let writer = tokio::spawn(async move {
        while let Some(m) = rx.recv().await {
            if sink.send(Message::Text(m.into())).await.is_err() {
                break;
            }
        }
        let _ = sink.close().await;
    });

    st.hub.send_to(user_id, &json!({ "type": "ready", "username": username })).await;
    flush_pending(&st, user_id).await;
    notify_contacts(&st, user_id, &json!({ "type": "presence", "user": username, "status": status })).await;

    // 3. Boucle de lecture
    while let Some(Ok(msg)) = stream.next().await {
        match msg {
            Message::Text(t) => handle_message(&st, user_id, &username, t.as_str()).await,
            Message::Close(_) => break,
            _ => {}
        }
    }

    // 4. Déconnexion
    // (en « apparaître hors ligne », les contacts le croient déjà parti : rien à annoncer ni à noter)
    if st.hub.unregister(user_id, conn_id).await.is_some_and(|s| s != "offline") {
        went_offline(&st, user_id, &username).await;
    }
    writer.abort();
}

async fn handle_message(st: &AppState, user_id: i64, username: &str, text: &str) {
    let Ok(v) = serde_json::from_str::<Value>(text) else {
        st.hub.send_to(user_id, &json!({ "type": "error", "error": "json" })).await;
        return;
    };
    match v["type"].as_str().unwrap_or_default() {
        "ping" => {
            st.hub.send_to(user_id, &json!({ "type": "pong" })).await;
        }
        "presence" => {
            let status = clean_status(v["status"].as_str());
            let before = st.hub.set_status(user_id, status.clone()).await;
            if status == "offline" {
                if before.is_some_and(|b| b != "offline") {
                    went_offline(st, user_id, username).await;
                }
            } else {
                notify_contacts(st, user_id, &json!({ "type": "presence", "user": username, "status": status })).await;
            }
        }
        "send" => send_message(st, user_id, username, &v).await,
        _ => {
            st.hub.send_to(user_id, &json!({ "type": "error", "error": "unknown_type" })).await;
        }
    }
}

async fn send_error(st: &AppState, user_id: i64, id: &str, error: &str) {
    st.hub.send_to(user_id, &json!({ "type": "send_error", "id": id, "error": error })).await;
}

async fn send_message(st: &AppState, user_id: i64, username: &str, v: &Value) {
    let id: String = v["id"].as_str().unwrap_or_default().chars().take(MAX_CLIENT_ID).collect();
    let to = v["to"].as_str().unwrap_or_default().trim().to_lowercase();
    let Some(payload) = v["payload"].as_str() else {
        return send_error(st, user_id, &id, "payload").await;
    };
    if payload.len() > MAX_PAYLOAD_BYTES {
        return send_error(st, user_id, &id, "too_large").await;
    }
    let recipient = match db::user_by_name(&st.db, &to).await {
        Ok(Some(r)) => r.0,
        _ => return send_error(st, user_id, &id, "not_contact").await,
    };
    if !db::are_contacts(&st.db, user_id, recipient).await.unwrap_or(false) {
        return send_error(st, user_id, &id, "not_contact").await;
    }
    if db::is_blocked(&st.db, user_id, recipient).await.unwrap_or(false) {
        return send_error(st, user_id, &id, "blocked").await;
    }
    // Le destinataire m'a bloqué : le message est jeté, mais je reçois le même accusé que d'habitude
    // (je ne dois pas pouvoir deviner que je suis bloqué)
    if db::is_blocked(&st.db, recipient, user_id).await.unwrap_or(true) {
        if v["ephemeral"].as_bool() != Some(true) {
            st.hub.send_to(user_id, &json!({ "type": "sent", "id": id, "queued": true })).await;
        }
        return;
    }

    let sent_at = now();
    let event = json!({ "type": "message", "from": username, "id": id, "payload": payload, "sent_at": sent_at });
    let delivered = st.hub.send_to(recipient, &event).await;
    // Éphémère et destinataire absent : inutile de le garder (il serait périmé à la livraison).
    if !delivered && v["ephemeral"].as_bool() == Some(true) {
        return;
    }
    if !delivered {
        let stored = sqlx::query(
            "INSERT INTO pending_messages (recipient_id, sender_id, client_id, payload, sent_at) VALUES (?, ?, ?, ?, ?)",
        )
        .bind(recipient)
        .bind(user_id)
        .bind(&id)
        .bind(payload)
        .bind(sent_at)
        .execute(&st.db)
        .await;
        if let Err(e) = stored {
            tracing::error!("mise en attente d'un message : {e}");
            return send_error(st, user_id, &id, "server").await;
        }
    }
    st.hub.send_to(user_id, &json!({ "type": "sent", "id": id, "queued": !delivered })).await;
}

/// Livre les messages reçus pendant l'absence, puis les efface du serveur.
async fn flush_pending(st: &AppState, user_id: i64) {
    let rows: Vec<(i64, String, String, String, i64)> = match sqlx::query_as(
        "SELECT p.id, u.username, p.client_id, p.payload, p.sent_at
         FROM pending_messages p JOIN users u ON u.id = p.sender_id
         WHERE p.recipient_id = ? ORDER BY p.id",
    )
    .bind(user_id)
    .fetch_all(&st.db)
    .await
    {
        Ok(rows) => rows,
        Err(e) => {
            tracing::error!("lecture des messages en attente : {e}");
            return;
        }
    };

    let mut last_delivered = None;
    for (id, from, client_id, payload, sent_at) in rows {
        let event = json!({
            "type": "message", "from": from, "id": client_id, "payload": payload, "sent_at": sent_at, "queued": true,
        });
        if !st.hub.send_to(user_id, &event).await {
            break;
        }
        last_delivered = Some(id);
    }
    if let Some(last) = last_delivered {
        let deleted = sqlx::query("DELETE FROM pending_messages WHERE recipient_id = ? AND id <= ?")
            .bind(user_id)
            .bind(last)
            .execute(&st.db)
            .await;
        if let Err(e) = deleted {
            tracing::error!("suppression des messages livrés : {e}");
        }
    }
}
