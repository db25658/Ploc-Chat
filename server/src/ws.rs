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
//!    - `{"type":"ack","mids":[…]}` : ces messages sont bien arrivés, le serveur peut les effacer ;
//!    - `{"type":"ping"}`.
//!
//! Accusés de réception : une appli qui s'annonce avec `"ack":true` reçoit chaque message avec un numéro
//! (`mid`). Il est écrit dans la base AVANT d'être envoyé, et n'est effacé qu'à réception de son accusé :
//! une connexion morte sans prévenir (téléphone qui perd le réseau) ne fait donc rien perdre. Sans accusé,
//! il est renvoyé à la reconnexion ; l'appli ignore les doublons. Les anciennes applis, sans `ack`, gardent
//! l'ancien fonctionnement (effacé dès l'envoi).
//!
//! Le `payload` est opaque pour le serveur (il sera chiffré de bout en bout par MLS). S'il ne peut pas
//! être livré tout de suite, il attend dans la base, puis est supprimé une fois livré.

use std::{
    collections::{HashMap, VecDeque},
    sync::atomic::{AtomicU64, Ordering},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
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
use tokio::sync::{mpsc, Mutex, Notify, RwLock};

use crate::{auth, db, now, AppState};

pub const STATUSES: &[&str] = &["online", "busy", "away", "offline"];
const MAX_PAYLOAD_BYTES: usize = 64 * 1024;
/// Événements en attente d'envoi vers une appli : au-delà, elle ne suit pas, on la déconnecte
/// (ses messages restent en attente sur disque et lui seront remis à la reconnexion).
const CHANNEL_CAP: usize = 512;
/// Trames reçues d'une appli : au-delà de ce nombre en une seconde, la connexion est coupée.
const MAX_FRAMES_PER_SEC: u32 = 40;
/// Messages en attente (destinataire absent) : par expéditeur vers un destinataire, et au total.
const MAX_PENDING_PER_SENDER: i64 = 300;
const MAX_PENDING_PER_RECIPIENT: i64 = 1000;
const MAX_PENDING_BYTES_PER_RECIPIENT: i64 = 20 * 1024 * 1024;
/// Reprise des messages en attente : par pages (jamais toute la file en mémoire).
const FLUSH_PAGE: i64 = 200;
const MAX_CLIENT_ID: usize = 64;
/// Derniers messages acceptés, par expéditeur : un envoi répété (l'appli n'avait pas reçu notre « sent »
/// avant une coupure) est reconnu et n'est pas transmis deux fois.
const MAX_RECENT_IDS: usize = 200;
/// Accusés de réception acceptés dans une seule trame.
const MAX_ACKS: usize = 1000;
/// Rythme des pings envoyés à chaque appli. Sans aucun signe de vie pendant 2,5 fois ce délai, la
/// connexion est considérée comme morte et coupée.
pub const PING_EVERY: Duration = Duration::from_secs(30);

struct Conn {
    conn_id: u64,
    tx: mpsc::Sender<String>,
    status: String,
    /// Empreinte du jeton de session qui a ouvert la connexion (pour la couper à la révocation)
    token_hash: String,
    /// Arrête la lecture : plus aucune trame n'est traitée après une révocation ou un remplacement
    stop: Arc<Notify>,
    /// L'appli confirme la réception des messages
    acks: bool,
    /// Messages en attente déjà remis : les nouveaux peuvent partir en direct (dans l'ordre)
    live: bool,
}

/// Ce qu'est devenu un message enregistré qu'on a tenté de transmettre en direct
enum Live {
    Sent,
    /// Connecté, mais encore en train de recevoir les messages en attente : il suivra avec eux
    Held,
    Absent,
}

/// Fréquence à laquelle une connexion ouverte revérifie que sa session existe toujours (expiration…)
const REVALIDATE_EVERY: Duration = Duration::from_secs(60);

/// Les applis connectées en ce moment (une par compte en V1 ; le multi-appareil viendra en V2).
#[derive(Default)]
pub struct Hub {
    conns: RwLock<HashMap<i64, Conn>>,
    /// Veilleurs : connexions « réveil » d'un téléphone dont l'appli est fermée ou en arrière-plan.
    /// Ils ne comptent pas pour la présence, ne peuvent rien envoyer, et ne reçoivent que « wake »
    /// (qui a écrit), jamais le contenu : les messages restent en attente jusqu'à l'ouverture de l'appli.
    watchers: RwLock<HashMap<i64, Vec<Watcher>>>,
    next_id: AtomicU64,
    /// Dernier numéro de message attribué. Le verrou est gardé pendant l'écriture : les numéros arrivent
    /// dans la base dans l'ordre, et la reprise des messages en attente ne peut pas en sauter un.
    last_mid: Mutex<i64>,
    recent: Mutex<HashMap<i64, VecDeque<(i64, String)>>>,
}

struct Watcher {
    id: u64,
    tx: mpsc::Sender<String>,
    token_hash: String,
    stop: Arc<Notify>,
}

/// Veilleurs par compte au plus (un par téléphone) : au-delà, le plus ancien est coupé.
const MAX_WATCHERS: usize = 3;

impl Hub {
    fn new_conn_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed) + 1
    }

    async fn register(&self, user_id: i64, conn: Conn) -> u64 {
        let conn_id = conn.conn_id;
        let old = self.conns.write().await.insert(user_id, conn);
        if let Some(old) = old {
            // Connexion depuis un autre endroit : l'ancienne est prévenue puis fermée.
            let _ = old.tx.try_send(json!({ "type": "replaced" }).to_string());
            old.stop.notify_one();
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

    /// Coupe la connexion d'un compte (toutes ses sessions révoquées). Renvoie `true` s'il était connecté.
    pub async fn kick(&self, user_id: i64) -> bool {
        self.kick_watchers(user_id, None).await;
        self.kick_where(user_id, |_| true).await
    }

    /// Coupe la connexion d'un compte si elle a été ouverte avec cette session précise.
    pub async fn kick_token(&self, user_id: i64, token_hash: &str) -> bool {
        self.kick_watchers(user_id, Some(token_hash)).await;
        self.kick_where(user_id, |c| c.token_hash == token_hash).await
    }

    async fn kick_where(&self, user_id: i64, matches: impl Fn(&Conn) -> bool) -> bool {
        let mut conns = self.conns.write().await;
        if !conns.get(&user_id).is_some_and(&matches) {
            return false;
        }
        let c = conns.remove(&user_id).expect("présent");
        // L'appli revient à l'écran de connexion ; la lecture s'arrête tout de suite, et le canal
        // (désormais sans émetteur) se vide puis ferme la connexion.
        let _ = c.tx.try_send(json!({ "type": "error", "error": "auth" }).to_string());
        c.stop.notify_one();
        true
    }

    /// Coupe les veilleurs d'un compte (tous, ou ceux d'une session précise).
    async fn kick_watchers(&self, user_id: i64, token_hash: Option<&str>) {
        let mut w = self.watchers.write().await;
        if let Some(list) = w.get_mut(&user_id) {
            list.retain(|x| {
                let hit = token_hash.is_none_or(|t| x.token_hash == t);
                if hit {
                    let _ = x.tx.try_send(json!({ "type": "error", "error": "auth" }).to_string());
                    x.stop.notify_one();
                }
                !hit
            });
        }
    }

    async fn add_watcher(&self, user_id: i64, w: Watcher) {
        let mut all = self.watchers.write().await;
        let list = all.entry(user_id).or_default();
        if list.len() >= MAX_WATCHERS {
            let old = list.remove(0);
            old.stop.notify_one();
        }
        list.push(w);
    }

    async fn remove_watcher(&self, user_id: i64, id: u64) {
        let mut all = self.watchers.write().await;
        if let Some(list) = all.get_mut(&user_id) {
            list.retain(|x| x.id != id);
            if list.is_empty() {
                all.remove(&user_id);
            }
        }
    }

    /// Réveille les téléphones d'un compte : « untel t'a écrit » (sans le contenu).
    pub async fn wake(&self, user_id: i64, msg: &Value) {
        if let Some(list) = self.watchers.read().await.get(&user_id) {
            for w in list {
                let _ = w.tx.try_send(msg.to_string());
            }
        }
    }

    /// Envoie un événement à un compte s'il est connecté. Renvoie `false` sinon.
    pub async fn send_to(&self, user_id: i64, msg: &Value) -> bool {
        let full = {
            let conns = self.conns.read().await;
            let Some(c) = conns.get(&user_id) else { return false };
            match c.tx.try_send(msg.to_string()) {
                Ok(()) => return true,
                Err(mpsc::error::TrySendError::Full(_)) => c.conn_id,
                Err(mpsc::error::TrySendError::Closed(_)) => return false,
            }
        };
        // L'appli ne lit plus assez vite : on la coupe plutôt que d'accumuler en mémoire
        let mut conns = self.conns.write().await;
        if conns.get(&user_id).is_some_and(|c| c.conn_id == full) {
            if let Some(c) = conns.remove(&user_id) {
                c.stop.notify_one();
            }
        }
        false
    }

    /// Connecté avec une ancienne appli, qui ne confirme pas ce qu'elle reçoit ?
    async fn is_legacy(&self, user_id: i64) -> bool {
        self.conns.read().await.get(&user_id).is_some_and(|c| !c.acks)
    }

    /// Transmet en direct un message déjà enregistré.
    async fn send_stored(&self, user_id: i64, msg: &Value) -> Live {
        match self.conns.read().await.get(&user_id).map(|c| c.acks && c.live) {
            None => return Live::Absent,
            Some(false) => return Live::Held,
            Some(true) => {}
        }
        if self.send_to(user_id, msg).await { Live::Sent } else { Live::Absent }
    }

    async fn set_live(&self, user_id: i64, conn_id: u64) {
        if let Some(c) = self.conns.write().await.get_mut(&user_id).filter(|c| c.conn_id == conn_id) {
            c.live = true;
        }
    }

    /// Ce message de cet expéditeur a-t-il déjà été accepté ?
    async fn already_accepted(&self, sender: i64, recipient: i64, id: &str) -> bool {
        !id.is_empty()
            && self.recent.lock().await.get(&sender).is_some_and(|l| l.iter().any(|(r, i)| *r == recipient && i == id))
    }

    async fn accepted(&self, sender: i64, recipient: i64, id: &str) {
        if id.is_empty() {
            return;
        }
        let mut all = self.recent.lock().await;
        let list = all.entry(sender).or_default();
        if list.len() >= MAX_RECENT_IDS {
            list.pop_front();
        }
        list.push_back((recipient, id.to_string()));
    }

    /// Oublie les derniers envois des comptes déconnectés (appelé par le ménage horaire).
    pub async fn forget_recent(&self) {
        let conns = self.conns.read().await;
        self.recent.lock().await.retain(|id, _| conns.contains_key(id));
    }

    /// Comme `send_to`, mais attend qu'il y ait de la place (reprise des messages en attente).
    async fn send_to_wait(&self, user_id: i64, msg: &Value) -> bool {
        let Some(tx) = self.conns.read().await.get(&user_id).map(|c| c.tx.clone()) else { return false };
        matches!(tokio::time::timeout(Duration::from_secs(10), tx.send(msg.to_string())).await, Ok(Ok(())))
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
    let token_hash = hello["token"].as_str().map(auth::hash_token).unwrap_or_default();
    if hello["watch"].as_bool() == Some(true) {
        return handle_watch(st, sink, stream, user_id, token_hash).await;
    }

    // 2. Enregistrement : tout ce qui part vers l'appli passe par ce canal
    let (tx, mut rx) = mpsc::channel::<String>(CHANNEL_CAP);
    let stop = Arc::new(Notify::new());
    let acks = hello["ack"].as_bool() == Some(true);
    let conn = Conn {
        conn_id: st.hub.new_conn_id(),
        tx,
        status: status.clone(),
        token_hash: token_hash.clone(),
        stop: stop.clone(),
        acks,
        live: false,
    };
    let conn_id = st.hub.register(user_id, conn).await;
    let ping_every = st.ping_every;
    let writer = tokio::spawn(async move {
        // Pings du protocole WebSocket : le moteur web y répond tout seul, même dans les anciennes applis
        let mut ping = tokio::time::interval(ping_every);
        ping.tick().await;
        loop {
            let m = tokio::select! {
                m = rx.recv() => match m {
                    Some(m) => Message::Text(m.into()),
                    None => break,
                },
                _ = ping.tick() => Message::Ping(Default::default()),
            };
            if sink.send(m).await.is_err() {
                break;
            }
        }
        let _ = sink.close().await;
    });

    st.hub.send_to(user_id, &json!({ "type": "ready", "username": username })).await;
    flush_pending(&st, user_id, conn_id, acks).await;
    notify_contacts(&st, user_id, &json!({ "type": "presence", "user": username, "status": status })).await;

    // 3. Boucle de lecture : s'arrête à la fermeture, à la révocation de la session (stop), ou si la
    //    session a disparu ou expiré (revérifiée régulièrement)
    let mut revalidate = tokio::time::interval(REVALIDATE_EVERY);
    revalidate.tick().await;
    let (mut frames, mut window) = (0u32, tokio::time::Instant::now());
    let silence = ping_every * 5 / 2;
    let mut alive = tokio::time::Instant::now();
    loop {
        tokio::select! {
            // Dans l'ordre, jamais au hasard : une session révoquée ne fait plus passer aucun message,
            // même arrivé au même instant que l'ordre d'arrêt.
            biased;
            _ = stop.notified() => break,
            _ = revalidate.tick() => {
                if !matches!(auth::session_by_hash(&st.db, &token_hash).await, Ok(Some(id)) if id == user_id) {
                    st.hub.kick_token(user_id, &token_hash).await;
                    break;
                }
            }
            msg = stream.next() => { alive = tokio::time::Instant::now(); match msg {
                Some(Ok(Message::Text(t))) => {
                    // débit : au-delà de MAX_FRAMES_PER_SEC trames en une seconde, on coupe
                    if window.elapsed() >= Duration::from_secs(1) {
                        (frames, window) = (0, tokio::time::Instant::now());
                    }
                    frames += 1;
                    if frames > MAX_FRAMES_PER_SEC {
                        tracing::warn!("connexion coupée : trop de trames ({username})");
                        break;
                    }
                    handle_message(&st, user_id, &username, t.as_str()).await
                }
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                Some(Ok(_)) => {}
            } },
            // plus aucun signe de vie (ni message, ni réponse aux pings) : connexion morte
            _ = tokio::time::sleep_until(alive + silence) => break,
        }
    }

    // 4. Déconnexion
    // (en « apparaître hors ligne », les contacts le croient déjà parti : rien à annoncer ni à noter)
    if let Some(last) = st.hub.unregister(user_id, conn_id).await {
        if last != "offline" {
            went_offline(&st, user_id, &username).await;
        }
        // Messages envoyés mais jamais confirmés : le téléphone, lui, est peut-être joignable par son veilleur
        for w in waiting(&st, user_id).await {
            st.hub.wake(user_id, &w).await;
        }
    }
    // Le canal n'a plus d'émetteur : on laisse partir les derniers événements (ex. « error auth »), puis on coupe.
    let abort = writer.abort_handle();
    if tokio::time::timeout(Duration::from_secs(2), writer).await.is_err() {
        abort.abort();
    }
}

/// Ce qui attend un compte, par expéditeur : « untel t'a écrit » (sans le contenu).
async fn waiting(st: &AppState, user_id: i64) -> Vec<Value> {
    let rows: Vec<(String, String, i64)> = sqlx::query_as(
        "SELECT u.username, u.display_name, COUNT(*) FROM pending_messages p JOIN users u ON u.id = p.sender_id
         WHERE p.recipient_id = ? GROUP BY u.id ORDER BY MAX(p.id) LIMIT 20",
    )
    .bind(user_id)
    .fetch_all(&st.db)
    .await
    .unwrap_or_default();
    rows.into_iter().map(|(from, name, count)| json!({ "type": "wake", "from": from, "name": name, "count": count })).collect()
}

/// Connexion « veilleur » (téléphone, appli fermée) : ne reçoit que des réveils, n'envoie que des pings.
async fn handle_watch(
    st: AppState,
    mut sink: futures_util::stream::SplitSink<WebSocket, Message>,
    mut stream: futures_util::stream::SplitStream<WebSocket>,
    user_id: i64,
    token_hash: String,
) {
    let (tx, mut rx) = mpsc::channel::<String>(64);
    let stop = Arc::new(Notify::new());
    let id = st.hub.next_id.fetch_add(1, Ordering::Relaxed) + 1;
    st.hub.add_watcher(user_id, Watcher { id, tx: tx.clone(), token_hash: token_hash.clone(), stop: stop.clone() }).await;
    let _ = tx.try_send(json!({ "type": "ready", "watch": true }).to_string());
    // Rattrapage : ce qui attend déjà (arrivé pendant une coupure) est signalé tout de suite
    for w in waiting(&st, user_id).await {
        let _ = tx.try_send(w.to_string());
    }
    drop(tx);
    let writer = tokio::spawn(async move {
        while let Some(m) = rx.recv().await {
            if sink.send(Message::Text(m.into())).await.is_err() {
                break;
            }
        }
        let _ = sink.close().await;
    });
    let mut revalidate = tokio::time::interval(REVALIDATE_EVERY);
    revalidate.tick().await;
    let (mut frames, mut window) = (0u32, tokio::time::Instant::now());
    loop {
        tokio::select! {
            biased; // l'arrêt d'abord, comme pour une connexion normale
            _ = stop.notified() => break,
            _ = revalidate.tick() => {
                if !matches!(auth::session_by_hash(&st.db, &token_hash).await, Ok(Some(i)) if i == user_id) {
                    st.hub.kick_watchers(user_id, Some(&token_hash)).await;
                    break;
                }
            }
            msg = stream.next() => match msg {
                Some(Ok(Message::Text(t))) => {
                    if window.elapsed() >= Duration::from_secs(1) {
                        (frames, window) = (0, tokio::time::Instant::now());
                    }
                    frames += 1;
                    if frames > MAX_FRAMES_PER_SEC {
                        break;
                    }
                    if serde_json::from_str::<Value>(t.as_str()).is_ok_and(|v| v["type"] == "ping") {
                        st.hub.wake(user_id, &json!({ "type": "pong" })).await;
                    }
                }
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                Some(Ok(_)) => {}
            },
        }
    }
    st.hub.remove_watcher(user_id, id).await;
    let abort = writer.abort_handle();
    if tokio::time::timeout(Duration::from_secs(2), writer).await.is_err() {
        abort.abort();
    }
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
        "ack" => {
            let mids: Vec<i64> = v["mids"].as_array().into_iter().flatten().filter_map(Value::as_i64).take(MAX_ACKS).collect();
            // `recipient_id` : on ne peut confirmer que ses propres messages
            let done = sqlx::query("DELETE FROM pending_messages WHERE recipient_id = ? AND id IN (SELECT value FROM json_each(?))")
                .bind(user_id)
                .bind(json!(mids).to_string())
                .execute(&st.db)
                .await;
            if let Err(e) = done {
                tracing::error!("accusés de réception : {e}");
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
    let mut event = json!({ "type": "message", "from": username, "id": id, "payload": payload, "sent_at": sent_at });
    // Éphémère : livré tout de suite, ou oublié (il serait périmé plus tard). Jamais enregistré.
    if v["ephemeral"].as_bool() == Some(true) {
        if st.hub.send_to(recipient, &event).await {
            st.hub.send_to(user_id, &json!({ "type": "sent", "id": id, "queued": false })).await;
        }
        return;
    }
    if st.hub.already_accepted(user_id, recipient, &id).await {
        st.hub.send_to(user_id, &json!({ "type": "sent", "id": id, "queued": false })).await;
        return;
    }
    // Ancienne appli connectée : elle ne confirmera rien, on lui envoie sans enregistrer
    let mut queued = false;
    if !(st.hub.is_legacy(recipient).await && st.hub.send_to(recipient, &event).await) {
        let mid = match store(st, user_id, recipient, &id, payload, sent_at).await {
            Ok(mid) => mid,
            Err(error) => return send_error(st, user_id, &id, error).await,
        };
        event["mid"] = json!(mid);
        let outcome = st.hub.send_stored(recipient, &event).await;
        queued = !matches!(outcome, Live::Sent);
        if matches!(outcome, Live::Absent) {
            wake_for(st, user_id, username, recipient).await;
        }
    }
    st.hub.accepted(user_id, recipient, &id).await;
    st.hub.send_to(user_id, &json!({ "type": "sent", "id": id, "queued": queued })).await;
}

/// Enregistre un message en attente (dans la limite des quotas) et rend son numéro. Ce numéro ne resservira
/// jamais, même après effacement : un accusé en retard ne peut pas effacer un autre message. Il reste
/// sous 2^53 (microsecondes), donc exact en JavaScript.
async fn store(st: &AppState, sender: i64, recipient: i64, id: &str, payload: &str, sent_at: i64) -> Result<i64, &'static str> {
    let fail = |e: sqlx::Error| {
        tracing::error!("mise en attente d'un message : {e}");
        "server"
    };
    let mut last = st.hub.last_mid.lock().await;
    let (mine, all, bytes): (i64, i64, i64) = sqlx::query_as(
        "SELECT COALESCE(SUM(sender_id = ?), 0), COUNT(*), COALESCE(SUM(LENGTH(payload)), 0) FROM pending_messages WHERE recipient_id = ?",
    )
    .bind(sender)
    .bind(recipient)
    .fetch_one(&st.db)
    .await
    .map_err(fail)?;
    if mine >= MAX_PENDING_PER_SENDER
        || all >= MAX_PENDING_PER_RECIPIENT
        || bytes + payload.len() as i64 > MAX_PENDING_BYTES_PER_RECIPIENT
    {
        return Err("quota");
    }
    let (max,): (i64,) =
        sqlx::query_as("SELECT COALESCE(MAX(id), 0) FROM pending_messages").fetch_one(&st.db).await.map_err(fail)?;
    let micros = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_micros() as i64).unwrap_or(0);
    let mid = micros.max(max + 1).max(*last + 1);
    sqlx::query("INSERT INTO pending_messages (id, recipient_id, sender_id, client_id, payload, sent_at) VALUES (?, ?, ?, ?, ?, ?)")
        .bind(mid)
        .bind(recipient)
        .bind(sender)
        .bind(id)
        .bind(payload)
        .bind(sent_at)
        .execute(&st.db)
        .await
        .map_err(fail)?;
    *last = mid;
    Ok(mid)
}

/// Le destinataire n'a pas l'appli ouverte : on réveille son téléphone (qui, et combien ; pas quoi).
async fn wake_for(st: &AppState, sender: i64, username: &str, recipient: i64) {
    let w: Option<(String, i64)> = sqlx::query_as(
        "SELECT u.display_name, (SELECT COUNT(*) FROM pending_messages WHERE recipient_id = ? AND sender_id = u.id)
         FROM users u WHERE u.id = ?",
    )
    .bind(recipient)
    .bind(sender)
    .fetch_optional(&st.db)
    .await
    .unwrap_or(None);
    let (name, count) = w.unwrap_or_else(|| (username.to_string(), 1));
    st.hub.wake(recipient, &json!({ "type": "wake", "from": username, "name": name, "count": count })).await;
}

/// Livre les messages reçus pendant l'absence. Une appli qui confirme (`acks`) les fera effacer par ses
/// accusés ; pour une ancienne, chaque page est effacée une fois entièrement passée à la connexion.
async fn flush_pending(st: &AppState, user_id: i64, conn_id: u64, acks: bool) {
    // Par pages : la file n'est jamais chargée en entier.
    let mut after = 0i64;
    loop {
        // Pendant la lecture, aucun message ne peut s'enregistrer : quand la file est vide, on passe en
        // direct sans qu'un nouveau message puisse doubler un plus ancien.
        let writing = if acks { Some(st.hub.last_mid.lock().await) } else { None };
        let rows: Vec<(i64, String, String, String, i64)> = match sqlx::query_as(
            "SELECT p.id, u.username, p.client_id, p.payload, p.sent_at
             FROM pending_messages p JOIN users u ON u.id = p.sender_id
             WHERE p.recipient_id = ? AND p.id > ? ORDER BY p.id LIMIT ?",
        )
        .bind(user_id)
        .bind(after)
        .bind(FLUSH_PAGE)
        .fetch_all(&st.db)
        .await
        {
            Ok(rows) => rows,
            Err(e) => {
                tracing::error!("lecture des messages en attente : {e}");
                return;
            }
        };
        if acks && rows.is_empty() {
            st.hub.set_live(user_id, conn_id).await;
            return;
        }
        drop(writing);
        let full_page = rows.len() as i64 == FLUSH_PAGE;
        let count = rows.len();
        let (mut last_delivered, mut delivered) = (None, 0);
        for (id, from, client_id, payload, sent_at) in rows {
            let event = json!({
                "type": "message", "from": from, "id": client_id, "payload": payload, "sent_at": sent_at, "queued": true, "mid": id,
            });
            if !st.hub.send_to_wait(user_id, &event).await {
                break;
            }
            last_delivered = Some(id);
            delivered += 1;
        }
        if acks {
            if delivered < count {
                return; // connexion perdue : le reste attend toujours dans la base
            }
            after = last_delivered.unwrap_or(after);
            continue;
        }
        let Some(last) = last_delivered else { return };
        let deleted = sqlx::query("DELETE FROM pending_messages WHERE recipient_id = ? AND id <= ?")
            .bind(user_id)
            .bind(last)
            .execute(&st.db)
            .await;
        if let Err(e) = deleted {
            tracing::error!("suppression des messages livrés : {e}");
            return;
        }
        if !full_page {
            return;
        }
        after = last;
    }
}
