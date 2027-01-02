//! Tests de bout en bout : chaque test lance un vrai serveur (base en mémoire) sur un port libre,
//! puis le pilote comme le ferait l'appli : HTTP pour les comptes, WebSocket pour le temps réel.

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use papote_server::{connect_db, router, AppState};
use reqwest::Client;
use serde_json::{json, Value};
use tokio_tungstenite::{connect_async, tungstenite::Message, MaybeTlsStream, WebSocketStream};

type Ws = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

const PHRASE: &str = "abeille abricot acier aigle album ancre ange arbre argent avion bagage balcon";
const PASSWORD: &str = "motdepasse-solide";

/// Lance un serveur neuf et renvoie son adresse (« 127.0.0.1:port »).
async fn spawn_server() -> String {
    spawn_server_with(papote_server::ws::PING_EVERY).await
}

/// Idem, avec un rythme de pings choisi.
async fn spawn_server_with(ping_every: Duration) -> String {
    let db = connect_db("sqlite::memory:").await.unwrap();
    let mut state = AppState::new(db);
    state.ping_every = ping_every;
    let app = router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(listener, app.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap()
    });
    format!("127.0.0.1:{port}")
}

async fn register(c: &Client, host: &str, username: &str) -> reqwest::Response {
    c.post(format!("http://{host}/api/register"))
        .json(&json!({ "username": username, "password": PASSWORD, "recovery_phrase": PHRASE }))
        .send()
        .await
        .unwrap()
}

async fn login(c: &Client, host: &str, username: &str, password: &str) -> reqwest::Response {
    c.post(format!("http://{host}/api/login"))
        .json(&json!({ "username": username, "password": password }))
        .send()
        .await
        .unwrap()
}

async fn token_for(c: &Client, host: &str, username: &str) -> String {
    assert_eq!(register(c, host, username).await.status(), 201);
    let r = login(c, host, username, PASSWORD).await;
    assert_eq!(r.status(), 200);
    r.json::<Value>().await.unwrap()["token"].as_str().unwrap().to_string()
}

async fn ws_connect(host: &str, token: &str) -> Ws {
    let (mut ws, _) = connect_async(format!("ws://{host}/ws")).await.unwrap();
    ws.send(Message::Text(json!({ "type": "auth", "token": token }).to_string().into())).await.unwrap();
    recv_type(&mut ws, "ready").await;
    ws
}

async fn ws_send(ws: &mut Ws, v: Value) {
    ws.send(Message::Text(v.to_string().into())).await.unwrap();
}

/// Attend le prochain événement d'un type donné (en ignorant les autres), 5 secondes maximum.
async fn recv_type(ws: &mut Ws, ty: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let msg = ws.next().await.expect("connexion fermée").expect("erreur WebSocket");
            if let Message::Text(t) = msg {
                let v: Value = serde_json::from_str(t.as_str()).unwrap();
                if v["type"] == ty {
                    return v;
                }
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("délai dépassé en attendant « {ty} »"))
}

#[tokio::test]
async fn inscription_connexion_deconnexion() {
    let host = spawn_server().await;
    let c = Client::new();

    // Inscription, avec pseudo
    let r = c
        .post(format!("http://{host}/api/register"))
        .json(&json!({ "username": "Bob_93", "password": PASSWORD, "display_name": "BoB (H)", "recovery_phrase": PHRASE }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201);

    // Identifiant déjà pris (les majuscules ne comptent pas), réservé, ou invalide
    assert_eq!(register(&c, &host, "bob_93").await.status(), 409);
    assert_eq!(register(&c, &host, "admin").await.status(), 409);
    assert_eq!(register(&c, &host, "a!").await.status(), 400);

    // Mot de passe trop court, phrase de récupération incomplète
    let r = c
        .post(format!("http://{host}/api/register"))
        .json(&json!({ "username": "alice", "password": "court", "recovery_phrase": PHRASE }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);
    let r = c
        .post(format!("http://{host}/api/register"))
        .json(&json!({ "username": "alice", "password": PASSWORD, "recovery_phrase": "trois petits mots" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);

    // Mauvais mot de passe, compte inconnu : même réponse
    assert_eq!(login(&c, &host, "bob_93", "pas-le-bon-mdp").await.status(), 401);
    assert_eq!(login(&c, &host, "personne", PASSWORD).await.status(), 401);

    // Bonne connexion
    let r = login(&c, &host, "BOB_93", PASSWORD).await;
    assert_eq!(r.status(), 200);
    let body: Value = r.json().await.unwrap();
    let token = body["token"].as_str().unwrap().to_string();
    assert_eq!(body["display_name"], "BoB (H)");

    // Profil
    let me: Value = c.get(format!("http://{host}/api/me")).bearer_auth(&token).send().await.unwrap().json().await.unwrap();
    assert_eq!(me["username"], "bob_93");
    assert_eq!(c.get(format!("http://{host}/api/me")).send().await.unwrap().status(), 401);

    // Changer son message perso
    let r = c
        .put(format!("http://{host}/api/me"))
        .bearer_auth(&token)
        .json(&json!({ "personal_message": "Papote is back :D" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.json::<Value>().await.unwrap()["personal_message"], "Papote is back :D");

    // Déconnexion : le jeton ne marche plus
    let r = c.post(format!("http://{host}/api/logout")).bearer_auth(&token).send().await.unwrap();
    assert_eq!(r.status(), 204);
    assert_eq!(c.get(format!("http://{host}/api/me")).bearer_auth(&token).send().await.unwrap().status(), 401);
}

#[tokio::test]
async fn anti_force_brute() {
    let host = spawn_server().await;
    let c = Client::new();
    assert_eq!(register(&c, &host, "cible").await.status(), 201);
    for _ in 0..10 {
        assert_eq!(login(&c, &host, "cible", "mauvais-mot-de-passe").await.status(), 401);
    }
    // 11e essai bloqué, même avec le bon mot de passe
    assert_eq!(login(&c, &host, "cible", PASSWORD).await.status(), 429);
}

#[tokio::test]
async fn recuperation_par_phrase() {
    let host = spawn_server().await;
    let c = Client::new();
    let old_token = token_for(&c, &host, "oublieux").await;
    let recover = |phrase: &'static str| {
        let c = c.clone();
        let host = host.clone();
        async move {
            c.post(format!("http://{host}/api/recover"))
                .json(&json!({ "username": "oublieux", "recovery_phrase": phrase, "new_password": "nouveau-mdp-2006" }))
                .send()
                .await
                .unwrap()
        }
    };

    assert_eq!(recover("abeille abricot acier aigle album ancre ange arbre argent avion bagage FAUX").await.status(), 401);
    // Espaces et majuscules en trop : acceptés
    let r = recover("  Abeille abricot acier aigle album ancre ange arbre argent avion bagage   balcon ").await;
    assert_eq!(r.status(), 200);

    assert_eq!(login(&c, &host, "oublieux", PASSWORD).await.status(), 401);
    assert_eq!(login(&c, &host, "oublieux", "nouveau-mdp-2006").await.status(), 200);
    // Les anciennes sessions ont été fermées
    assert_eq!(c.get(format!("http://{host}/api/me")).bearer_auth(&old_token).send().await.unwrap().status(), 401);
}

#[tokio::test]
async fn contacts_presence_et_messages() {
    let host = spawn_server().await;
    let c = Client::new();
    let alice = token_for(&c, &host, "alice").await;
    let bob = token_for(&c, &host, "bob").await;
    let _intrus = token_for(&c, &host, "intrus").await;

    // Avant d'être contacts, impossible d'écrire
    let mut ws_alice = ws_connect(&host, &alice).await;
    ws_send(&mut ws_alice, json!({ "type": "send", "to": "bob", "id": "m0", "payload": "salut ?" })).await;
    let e = recv_type(&mut ws_alice, "send_error").await;
    assert_eq!(e["error"], "not_contact");

    // Bob est connecté ; Alice l'invite : il reçoit l'invitation en direct
    let mut ws_bob = ws_connect(&host, &bob).await;
    let r = c.post(format!("http://{host}/api/contacts")).bearer_auth(&alice).json(&json!({ "username": "bob" })).send().await.unwrap();
    assert_eq!(r.json::<Value>().await.unwrap()["state"], "pending");
    let inv = recv_type(&mut ws_bob, "contact_request").await;
    assert_eq!(inv["from"], "alice");

    let list: Value = c.get(format!("http://{host}/api/contacts")).bearer_auth(&bob).send().await.unwrap().json().await.unwrap();
    assert_eq!(list["incoming"][0]["username"], "alice");

    // Bob accepte : Alice est prévenue
    let r = c.post(format!("http://{host}/api/contacts/alice/accept")).bearer_auth(&bob).send().await.unwrap();
    assert_eq!(r.status(), 200);
    let acc = recv_type(&mut ws_alice, "contact_accepted").await;
    assert_eq!(acc["user"], "bob");
    assert_eq!(acc["status"], "online");

    // Bob passe « Occupé » : Alice le voit
    ws_send(&mut ws_bob, json!({ "type": "presence", "status": "busy" })).await;
    let p = recv_type(&mut ws_alice, "presence").await;
    assert_eq!((p["user"].as_str(), p["status"].as_str()), (Some("bob"), Some("busy")));
    let list: Value = c.get(format!("http://{host}/api/contacts")).bearer_auth(&alice).send().await.unwrap().json().await.unwrap();
    assert_eq!(list["contacts"][0]["status"], "busy");

    // Message en direct (le contenu est opaque pour le serveur)
    ws_send(&mut ws_alice, json!({ "type": "send", "to": "bob", "id": "m1", "payload": "contenu-chiffré-1" })).await;
    let sent = recv_type(&mut ws_alice, "sent").await;
    assert_eq!((sent["id"].as_str(), sent["queued"].as_bool()), (Some("m1"), Some(false)));
    let m = recv_type(&mut ws_bob, "message").await;
    assert_eq!((m["from"].as_str(), m["payload"].as_str()), (Some("alice"), Some("contenu-chiffré-1")));

    // Bob se déconnecte : Alice le voit hors ligne, et son message attend sur le serveur
    ws_bob.close(None).await.unwrap();
    drop(ws_bob);
    let p = recv_type(&mut ws_alice, "presence").await;
    assert_eq!(p["status"], "offline");
    ws_send(&mut ws_alice, json!({ "type": "send", "to": "bob", "id": "m2", "payload": "contenu-chiffré-2" })).await;
    let sent = recv_type(&mut ws_alice, "sent").await;
    assert_eq!(sent["queued"], true);

    // Bob revient : il reçoit le message en attente…
    let mut ws_bob = ws_connect(&host, &bob).await;
    let m = recv_type(&mut ws_bob, "message").await;
    assert_eq!((m["id"].as_str(), m["queued"].as_bool()), (Some("m2"), Some(true)));
    drop(ws_bob);
    // …une seule fois : il a été effacé du serveur après livraison
    let mut ws_bob = ws_connect(&host, &bob).await;
    ws_send(&mut ws_bob, json!({ "type": "ping" })).await;
    let next = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(Ok(Message::Text(t))) = ws_bob.next().await {
                let v: Value = serde_json::from_str(t.as_str()).unwrap();
                if v["type"] == "message" || v["type"] == "pong" {
                    return v;
                }
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(next["type"], "pong", "le message avait déjà été livré, il ne doit pas revenir");

    // Un inconnu ne peut toujours pas écrire à Bob
    let intrus = login(&c, &host, "intrus", PASSWORD).await.json::<Value>().await.unwrap()["token"].as_str().unwrap().to_string();
    let mut ws_intrus = ws_connect(&host, &intrus).await;
    ws_send(&mut ws_intrus, json!({ "type": "send", "to": "bob", "id": "x", "payload": "spam" })).await;
    assert_eq!(recv_type(&mut ws_intrus, "send_error").await["error"], "not_contact");

    // Retirer un contact
    let r = c.delete(format!("http://{host}/api/contacts/alice")).bearer_auth(&bob).send().await.unwrap();
    assert_eq!(r.status(), 204);
    assert_eq!(recv_type(&mut ws_alice, "contact_removed").await["user"], "bob");
}

#[tokio::test]
async fn websocket_refuse_un_mauvais_jeton() {
    let host = spawn_server().await;
    let (mut ws, _) = connect_async(format!("ws://{host}/ws")).await.unwrap();
    ws_send(&mut ws, json!({ "type": "auth", "token": "faux-jeton" })).await;
    assert_eq!(recv_type(&mut ws, "error").await["error"], "auth");
}

#[tokio::test]
async fn site_public_sans_masquer_l_api() {
    let dir = std::env::temp_dir().join(format!("papote-site-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("telecharger")).unwrap();
    std::fs::write(dir.join("index.html"), "<h1>Papote</h1>").unwrap();
    std::fs::write(dir.join("telecharger/Papote-portable.exe"), b"MZ").unwrap();

    let db = connect_db("sqlite::memory:").await.unwrap();
    let app = papote_server::with_site(router(AppState::new(db)), &dir);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = format!("127.0.0.1:{}", listener.local_addr().unwrap().port());
    tokio::spawn(async move {
        axum::serve(listener, app.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap()
    });
    let c = Client::new();

    let r = c.get(format!("http://{host}/")).send().await.unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["x-content-type-options"], "nosniff");
    assert_eq!(r.headers()["cache-control"], "no-cache");
    assert!(r.headers()["content-security-policy"].to_str().unwrap().contains("frame-ancestors 'none'"));
    assert_eq!(r.text().await.unwrap(), "<h1>Papote</h1>");

    let r = c.get(format!("http://{host}/telecharger/Papote-portable.exe")).send().await.unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.bytes().await.unwrap().as_ref(), b"MZ");

    // Route d'API inconnue : 404 JSON lisible par l'appli (en-têtes CORS compris), pas la page du site
    let r = c.get(format!("http://{host}/api/nexiste-pas")).header("Origin", "http://tauri.localhost").send().await.unwrap();
    assert_eq!(r.status(), 404);
    assert_eq!(r.headers()["access-control-allow-origin"], "http://tauri.localhost");
    assert!(r.json::<Value>().await.unwrap()["error"].is_string());
    // L'API passe toujours avant le site.
    assert_eq!(c.get(format!("http://{host}/api/health")).send().await.unwrap().text().await.unwrap(), "ok");
    // Pas de listing de dossier, pas de sortie du dossier.
    assert_eq!(c.get(format!("http://{host}/telecharger/")).send().await.unwrap().status(), 404);
    assert_eq!(c.get(format!("http://{host}/../Cargo.toml")).send().await.unwrap().status(), 404);
    assert_eq!(c.get(format!("http://{host}/%2e%2e/Cargo.toml")).send().await.unwrap().status(), 404);

    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn image_perso_reservee_aux_contacts() {
    let host = spawn_server().await;
    let c = Client::new();
    let alice = token_for(&c, &host, "alice").await;
    let bob = token_for(&c, &host, "bob").await;
    let intrus = token_for(&c, &host, "intrus").await;
    c.post(format!("http://{host}/api/contacts")).bearer_auth(&alice).json(&json!({ "username": "bob" })).send().await.unwrap();
    c.post(format!("http://{host}/api/contacts/alice/accept")).bearer_auth(&bob).send().await.unwrap();

    // Par défaut : image dessinée
    let me: Value = c.get(format!("http://{host}/api/me")).bearer_auth(&alice).send().await.unwrap().json().await.unwrap();
    assert_eq!(me["avatar"], "preset:m-orange");

    // Bob, connecté, reçoit le changement en direct
    let mut ws_bob = ws_connect(&host, &bob).await;
    let gif = b"GIF89a\x01\x00\x01\x00\x00\x00\x00;".to_vec();
    let r = c.put(format!("http://{host}/api/me/avatar")).bearer_auth(&alice).body(gif.clone()).send().await.unwrap();
    assert_eq!(r.status(), 200);
    let av = r.json::<Value>().await.unwrap()["avatar"].as_str().unwrap().to_string();
    assert!(av.starts_with("img:"));
    let p = recv_type(&mut ws_bob, "profile").await;
    assert_eq!(p["user"]["avatar"], av.as_str());
    let list: Value = c.get(format!("http://{host}/api/contacts")).bearer_auth(&bob).send().await.unwrap().json().await.unwrap();
    assert_eq!(list["contacts"][0]["avatar"], av.as_str());

    // Contact accepté : OK, avec le bon type et les en-têtes de protection
    let r = c.get(format!("http://{host}/api/avatar/alice")).bearer_auth(&bob).send().await.unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["content-type"], "image/gif");
    assert_eq!(r.headers()["x-content-type-options"], "nosniff");
    assert_eq!(r.bytes().await.unwrap().to_vec(), gif);
    // Inconnu, ou sans session : rien
    assert_eq!(c.get(format!("http://{host}/api/avatar/alice")).bearer_auth(&intrus).send().await.unwrap().status(), 404);
    assert_eq!(c.get(format!("http://{host}/api/avatar/alice")).send().await.unwrap().status(), 401);

    // Formats refusés : SVG (script possible), n'importe quoi, trop lourd
    let svg = b"<svg xmlns='http://www.w3.org/2000/svg'><script>alert(1)</script></svg>".to_vec();
    assert_eq!(c.put(format!("http://{host}/api/me/avatar")).bearer_auth(&alice).body(svg).send().await.unwrap().status(), 400);
    let mut big = b"GIF89a".to_vec();
    big.resize(600 * 1024, 0);
    assert!(c.put(format!("http://{host}/api/me/avatar")).bearer_auth(&alice).body(big).send().await.unwrap().status().is_client_error());

    // Retour à une image dessinée : l'image perso est effacée
    let r = c.put(format!("http://{host}/api/me")).bearer_auth(&alice).json(&json!({ "avatar_preset": "chat" })).send().await.unwrap();
    assert_eq!(r.json::<Value>().await.unwrap()["avatar"], "preset:chat");
    assert_eq!(c.get(format!("http://{host}/api/avatar/alice")).bearer_auth(&bob).send().await.unwrap().status(), 404);
    let r = c.put(format!("http://{host}/api/me")).bearer_auth(&alice).json(&json!({ "avatar_preset": "../x" })).send().await.unwrap();
    assert_eq!(r.status(), 400);
}

#[tokio::test]
async fn migration_ajoute_la_colonne_avatar() {
    // Base créée par l'ancienne version (sans colonne avatar), puis rouverte par la nouvelle
    let path = std::env::temp_dir().join(format!("papote-migr-{}.db", std::process::id()));
    let url = format!("sqlite://{}", path.display());
    {
        use sqlx::Connection;
        let mut old = sqlx::SqliteConnection::connect(&format!("{url}?mode=rwc")).await.unwrap();
        sqlx::query(
            "CREATE TABLE users (id INTEGER PRIMARY KEY, username TEXT NOT NULL UNIQUE, display_name TEXT NOT NULL,
             personal_message TEXT NOT NULL DEFAULT '', password_hash TEXT NOT NULL, recovery_hash TEXT NOT NULL,
             created_at INTEGER NOT NULL)",
        )
        .execute(&mut old).await.unwrap();
        sqlx::query("INSERT INTO users (username, display_name, password_hash, recovery_hash, created_at) VALUES ('ancien', 'Ancien', 'x', 'x', 0)")
            .execute(&mut old).await.unwrap();
        old.close().await.unwrap();
    }
    let db = connect_db(&url).await.unwrap();
    let (av,): (String,) = sqlx::query_as("SELECT avatar FROM users WHERE username = 'ancien'").fetch_one(&db).await.unwrap();
    assert_eq!(av, "preset:m-orange");
    db.close().await;
    std::fs::remove_file(&path).ok();
}

#[tokio::test]
async fn ephemere_jamais_mis_en_attente() {
    let host = spawn_server().await;
    let c = Client::new();
    let alice = token_for(&c, &host, "alice").await;
    let bob = token_for(&c, &host, "bob").await;
    c.post(format!("http://{host}/api/contacts")).bearer_auth(&alice).json(&json!({ "username": "bob" })).send().await.unwrap();
    c.post(format!("http://{host}/api/contacts/alice/accept")).bearer_auth(&bob).send().await.unwrap();

    // Bob est déconnecté : l'éphémère est oublié, le message normal est mis en attente
    let mut ws_alice = ws_connect(&host, &alice).await;
    ws_send(&mut ws_alice, json!({ "type": "send", "to": "bob", "id": "t1", "payload": "typing", "ephemeral": true })).await;
    ws_send(&mut ws_alice, json!({ "type": "send", "to": "bob", "id": "m1", "payload": "vrai message" })).await;
    let sent = recv_type(&mut ws_alice, "sent").await;
    assert_eq!(sent["id"], "m1"); // aucun accusé pour l'éphémère

    // À sa connexion, Bob ne reçoit que le vrai message
    let mut ws_bob = ws_connect(&host, &bob).await;
    let m = recv_type(&mut ws_bob, "message").await;
    assert_eq!(m["payload"], "vrai message");
    assert!(tokio::time::timeout(Duration::from_millis(300), recv_type(&mut ws_bob, "message")).await.is_err());

    // Bob connecté : l'éphémère passe en direct
    ws_send(&mut ws_alice, json!({ "type": "send", "to": "bob", "id": "t2", "payload": "typing", "ephemeral": true })).await;
    assert_eq!(recv_type(&mut ws_bob, "message").await["payload"], "typing");
}

/// Code TOTP courant (même calcul qu'une appli d'authentification), décalé de `offset` pas de 30 s.
fn totp_now(secret_b32: &str, offset: i64) -> String {
    use hmac::{Hmac, Mac};
    let key = data_encoding::BASE32_NOPAD.decode(secret_b32.as_bytes()).unwrap();
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let mut mac = Hmac::<sha1::Sha1>::new_from_slice(&key).unwrap();
    mac.update(&((t / 30 + offset) as u64).to_be_bytes());
    let h = mac.finalize().into_bytes();
    let o = (h[19] & 15) as usize;
    let bin = u32::from_be_bytes([h[o] & 0x7f, h[o + 1], h[o + 2], h[o + 3]]);
    format!("{:06}", bin % 1_000_000)
}

#[tokio::test]
async fn double_authentification() {
    let host = spawn_server().await;
    let c = Client::new();
    let tok = token_for(&c, &host, "alice").await;
    let api = |p: &str| format!("http://{host}{p}");

    // Activation : mot de passe exigé, puis confirmation par un premier code
    assert_eq!(c.post(api("/api/2fa/setup")).bearer_auth(&tok).json(&json!({ "password": "faux-mot-de-passe" })).send().await.unwrap().status(), 400);
    let s: Value = c.post(api("/api/2fa/setup")).bearer_auth(&tok).json(&json!({ "password": PASSWORD })).send().await.unwrap().json().await.unwrap();
    let secret = s["secret"].as_str().unwrap().to_string();
    assert!(s["qr_svg"].as_str().unwrap().starts_with("<?xml"));
    assert!(s["uri"].as_str().unwrap().starts_with("otpauth://totp/Ploc:alice?secret="));
    // tant que ce n'est pas confirmé, la connexion ne demande rien
    assert_eq!(login(&c, &host, "alice", PASSWORD).await.status(), 200);
    assert_eq!(c.post(api("/api/2fa/confirm")).bearer_auth(&tok).json(&json!({ "code": "000000" })).send().await.unwrap().status(), 400);
    let code1 = totp_now(&secret, -1);
    assert_eq!(c.post(api("/api/2fa/confirm")).bearer_auth(&tok).json(&json!({ "code": code1 })).send().await.unwrap().status(), 204);
    let st: Value = c.get(api("/api/2fa")).bearer_auth(&tok).send().await.unwrap().json().await.unwrap();
    assert_eq!(st["enabled"], true);

    // Connexion : sans code -> demandé ; mauvais code -> refusé ; bon code -> OK ; même code -> rejeu refusé
    let r = login(&c, &host, "alice", PASSWORD).await;
    assert_eq!(r.status(), 401);
    assert_eq!(r.json::<Value>().await.unwrap()["two_factor"], true);
    // mauvais mot de passe : on ne révèle pas que la 2FA est active
    let r = login(&c, &host, "alice", "faux-mot-de-passe").await;
    assert!(r.json::<Value>().await.unwrap().get("two_factor").is_none());
    let lg = |code: String| c.post(api("/api/login")).json(&json!({ "username": "alice", "password": PASSWORD, "code": code })).send();
    assert_eq!(lg("123456".into()).await.unwrap().status(), 401);
    let code2 = totp_now(&secret, 0);
    assert_eq!(lg(code2.clone()).await.unwrap().status(), 200);
    assert_eq!(lg(code2).await.unwrap().status(), 401, "un code ne sert qu'une fois");

    // La phrase de récupération désactive la 2FA (téléphone perdu)
    let r = c.post(api("/api/recover")).json(&json!({ "username": "alice", "recovery_phrase": PHRASE, "new_password": "nouveau-mot-de-passe" })).send().await.unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(login(&c, &host, "alice", "nouveau-mot-de-passe").await.status(), 200);
}

#[tokio::test]
async fn deconnexion_partout_et_suppression_du_compte() {
    let host = spawn_server().await;
    let c = Client::new();
    let api = |p: &str| format!("http://{host}{p}");
    let t1 = token_for(&c, &host, "alice").await;
    let t2 = login(&c, &host, "alice", PASSWORD).await.json::<Value>().await.unwrap()["token"].as_str().unwrap().to_string();
    let bob = token_for(&c, &host, "bob").await;
    c.post(api("/api/contacts")).bearer_auth(&t1).json(&json!({ "username": "bob" })).send().await.unwrap();
    c.post(api("/api/contacts/alice/accept")).bearer_auth(&bob).send().await.unwrap();

    // Déconnexion de tous les appareils : les deux jetons meurent, la connexion en direct est coupée
    let mut ws = ws_connect(&host, &t2).await;
    assert_eq!(c.post(api("/api/logout_all")).bearer_auth(&t1).send().await.unwrap().status(), 204);
    assert_eq!(recv_type(&mut ws, "error").await["error"], "auth");
    for t in [&t1, &t2] {
        assert_eq!(c.get(api("/api/me")).bearer_auth(t).send().await.unwrap().status(), 401);
    }

    // Suppression : mot de passe exigé ; Bob est prévenu ; tout disparaît ; l'identifiant n'est plus libre
    let t3 = login(&c, &host, "alice", PASSWORD).await.json::<Value>().await.unwrap()["token"].as_str().unwrap().to_string();
    let mut ws_bob = ws_connect(&host, &bob).await;
    assert_eq!(c.delete(api("/api/me")).bearer_auth(&t3).json(&json!({ "password": "faux-mot-de-passe" })).send().await.unwrap().status(), 400);
    assert_eq!(c.delete(api("/api/me")).bearer_auth(&t3).json(&json!({ "password": PASSWORD })).send().await.unwrap().status(), 204);
    assert_eq!(recv_type(&mut ws_bob, "contact_removed").await["user"], "alice");
    assert_eq!(c.get(api("/api/me")).bearer_auth(&t3).send().await.unwrap().status(), 401);
    assert_eq!(login(&c, &host, "alice", PASSWORD).await.status(), 401);
    let list: Value = c.get(api("/api/contacts")).bearer_auth(&bob).send().await.unwrap().json().await.unwrap();
    assert_eq!(list["contacts"].as_array().unwrap().len(), 0);
    assert_eq!(register(&c, &host, "alice").await.status(), 409, "un identifiant supprimé ne se réutilise pas");
}

#[tokio::test]
async fn annuaire_de_cles_de_chiffrement() {
    use base64::{engine::general_purpose::STANDARD as B64, Engine};
    let host = spawn_server().await;
    let c = Client::new();
    let api = |p: &str| format!("http://{host}{p}");
    let alice = token_for(&c, &host, "alice").await;
    let bob = token_for(&c, &host, "bob").await;
    let intrus = token_for(&c, &host, "intrus").await;
    c.post(api("/api/contacts")).bearer_auth(&alice).json(&json!({ "username": "bob" })).send().await.unwrap();
    c.post(api("/api/contacts/alice/accept")).bearer_auth(&bob).send().await.unwrap();

    // Bob dépose 2 KeyPackages + 1 de dernier recours
    let kps: Vec<String> = ["kp1", "kp2"].iter().map(|k| B64.encode(k)).collect();
    let r: Value = c.post(api("/api/keypackages")).bearer_auth(&bob)
        .json(&json!({ "key_packages": kps, "last_resort": B64.encode("lr"), "replace": true }))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!((r["count"].as_i64(), r["last_resort"].as_bool()), (Some(2), Some(true)));

    // Un inconnu ne peut rien récupérer ; soi-même non plus
    assert_eq!(c.post(api("/api/keypackages/bob/claim")).bearer_auth(&intrus).send().await.unwrap().status(), 404);
    assert_eq!(c.post(api("/api/keypackages/bob/claim")).bearer_auth(&bob).send().await.unwrap().status(), 404);

    // Alice (contact) : chaque KeyPackage une seule fois, puis le dernier recours, resservi ; Bob prévenu
    let mut ws_bob = ws_connect(&host, &bob).await;
    let claim = || async { c.post(api("/api/keypackages/bob/claim")).bearer_auth(&alice).send().await.unwrap().json::<Value>().await.unwrap()["key_package"].as_str().map(|s| B64.decode(s).unwrap()) };
    assert_eq!(claim().await.unwrap(), b"kp1");
    assert_eq!(recv_type(&mut ws_bob, "keypackages_low").await["count"], 1);
    assert_eq!(claim().await.unwrap(), b"kp2");
    assert_eq!(claim().await.unwrap(), b"lr");
    assert_eq!(claim().await.unwrap(), b"lr");
    let st: Value = c.get(api("/api/keypackages")).bearer_auth(&bob).send().await.unwrap().json().await.unwrap();
    assert_eq!((st["count"].as_i64(), st["last_resort"].as_bool()), (Some(0), Some(true)));

    // Nouvel appareil (replace) : tout l'ancien disparaît
    c.post(api("/api/keypackages")).bearer_auth(&bob).json(&json!({ "key_packages": [B64.encode("neuf")], "replace": true })).send().await.unwrap();
    assert_eq!(claim().await.unwrap(), b"neuf");
    assert_eq!(c.post(api("/api/keypackages/bob/claim")).bearer_auth(&alice).send().await.unwrap().status(), 404);

    // Données invalides refusées
    let r = c.post(api("/api/keypackages")).bearer_auth(&bob).json(&json!({ "key_packages": ["%%%"] })).send().await.unwrap();
    assert_eq!(r.status(), 400);
    let big = B64.encode(vec![0u8; 9000]);
    let r = c.post(api("/api/keypackages")).bearer_auth(&bob).json(&json!({ "key_packages": [big] })).send().await.unwrap();
    assert_eq!(r.status(), 400);
}

#[tokio::test]
async fn bloquer_et_debloquer() {
    let host = spawn_server().await;
    let c = Client::new();
    let api = |p: &str| format!("http://{host}{p}");
    let alice = token_for(&c, &host, "alice").await;
    let bob = token_for(&c, &host, "bob").await;
    let eve = token_for(&c, &host, "eve").await;
    c.post(api("/api/contacts")).bearer_auth(&alice).json(&json!({ "username": "bob" })).send().await.unwrap();
    c.post(api("/api/contacts/alice/accept")).bearer_auth(&bob).send().await.unwrap();
    let mut ws_a = ws_connect(&host, &alice).await;
    let mut ws_b = ws_connect(&host, &bob).await;

    // Alice bloque Bob : il la voit passer hors ligne
    assert_eq!(c.post(api("/api/blocks/bob")).bearer_auth(&alice).send().await.unwrap().status(), 204);
    // (une présence « online » d'Alice peut arriver avant : on attend le « offline »)
    loop {
        let p = recv_type(&mut ws_b, "presence").await;
        if p["user"] == "alice" && p["status"] == "offline" { break; }
    }
    let lb: Value = c.get(api("/api/contacts")).bearer_auth(&bob).send().await.unwrap().json().await.unwrap();
    assert_eq!(lb["contacts"][0]["status"], "offline", "Bob voit Alice hors ligne");
    let la: Value = c.get(api("/api/contacts")).bearer_auth(&alice).send().await.unwrap().json().await.unwrap();
    assert_eq!((la["contacts"][0]["blocked"].as_bool(), la["blocked"][0].as_str()), (Some(true), Some("bob")));

    // Bob écrit : accusé normal (il ne sait pas), mais Alice ne reçoit rien
    ws_send(&mut ws_b, json!({ "type": "send", "to": "alice", "id": "m1", "payload": "coucou ?" })).await;
    assert_eq!(recv_type(&mut ws_b, "sent").await["id"], "m1");
    assert!(tokio::time::timeout(Duration::from_millis(400), recv_type(&mut ws_a, "message")).await.is_err());
    // … ni ses changements de profil, ni ses clés, ni son image
    c.put(api("/api/me")).bearer_auth(&alice).json(&json!({ "personal_message": "secret" })).send().await.unwrap();
    assert!(tokio::time::timeout(Duration::from_millis(400), recv_type(&mut ws_b, "profile")).await.is_err());
    c.post(api("/api/keypackages")).bearer_auth(&alice).json(&json!({ "key_packages": ["a3A="] })).send().await.unwrap();
    assert_eq!(c.post(api("/api/keypackages/alice/claim")).bearer_auth(&bob).send().await.unwrap().status(), 404);
    // Alice, elle, ne peut plus écrire à Bob tant qu'elle le bloque
    ws_send(&mut ws_a, json!({ "type": "send", "to": "bob", "id": "x", "payload": "p" })).await;
    assert_eq!(recv_type(&mut ws_a, "send_error").await["error"], "blocked");

    // Une invitation d'un compte qui m'a bloqué : « envoyée » pour lui, invisible pour moi
    c.post(api("/api/blocks/eve")).bearer_auth(&alice).send().await.unwrap();
    let r: Value = c.post(api("/api/contacts")).bearer_auth(&eve).json(&json!({ "username": "alice" })).send().await.unwrap().json().await.unwrap();
    assert_eq!(r["state"], "pending");
    let la: Value = c.get(api("/api/contacts")).bearer_auth(&alice).send().await.unwrap().json().await.unwrap();
    assert_eq!(la["incoming"].as_array().unwrap().len(), 0);

    // Débloquer : tout revient
    assert_eq!(c.delete(api("/api/blocks/bob")).bearer_auth(&alice).send().await.unwrap().status(), 204);
    let p = recv_type(&mut ws_b, "presence").await;
    assert_eq!((p["user"].as_str(), p["status"].as_str()), (Some("alice"), Some("online")));
    ws_send(&mut ws_b, json!({ "type": "send", "to": "alice", "id": "m2", "payload": "re" })).await;
    assert_eq!(recv_type(&mut ws_a, "message").await["payload"], "re");
}

#[tokio::test]
async fn inscriptions_limitees_par_ip() {
    let host = spawn_server().await;
    let c = Client::new();
    let reg = |name: String, ip: &'static str| {
        c.post(format!("http://{host}/api/register"))
            .header("x-forwarded-for", ip)
            .json(&json!({ "username": name, "password": PASSWORD, "recovery_phrase": PHRASE }))
            .send()
    };
    // 5 comptes par heure depuis une même IP (vue par le reverse-proxy), puis refus
    for i in 0..5 {
        assert_eq!(reg(format!("spam{i}"), "203.0.113.7").await.unwrap().status(), 201);
    }
    assert_eq!(reg("spam5".into(), "203.0.113.7").await.unwrap().status(), 429);
    // Une autre IP n'est pas concernée ; seule la dernière adresse de l'en-tête compte
    assert_eq!(reg("ailleurs".into(), "203.0.113.7, 198.51.100.2").await.unwrap().status(), 201);
}

#[tokio::test]
async fn vu_pour_la_derniere_fois() {
    let host = spawn_server().await;
    let c = Client::new();
    let api = |p: &str| format!("http://{host}{p}");
    let alice = token_for(&c, &host, "alice").await;
    let bob = token_for(&c, &host, "bob").await;
    c.post(api("/api/contacts")).bearer_auth(&alice).json(&json!({ "username": "bob" })).send().await.unwrap();
    c.post(api("/api/contacts/alice/accept")).bearer_auth(&bob).send().await.unwrap();
    let mut ws_a = ws_connect(&host, &alice).await;

    // Bob se connecte puis part : Alice reçoit « hors ligne » avec l'heure
    let ws_b = ws_connect(&host, &bob).await;
    loop {
        let p = recv_type(&mut ws_a, "presence").await;
        if p["user"] == "bob" && p["status"] != "offline" { break; }
    }
    drop(ws_b);
    let p = loop {
        let p = recv_type(&mut ws_a, "presence").await;
        if p["user"] == "bob" && p["status"] == "offline" { break p; }
    };
    let seen = p["last_seen"].as_i64().expect("heure de départ");
    assert!(seen > 1_700_000_000);
    let list: Value = c.get(api("/api/contacts")).bearer_auth(&alice).send().await.unwrap().json().await.unwrap();
    assert_eq!(list["contacts"][0]["last_seen"].as_i64(), Some(seen));

    // Bob le cache : Alice ne le voit plus
    c.put(api("/api/me")).bearer_auth(&bob).json(&json!({ "show_last_seen": false })).send().await.unwrap();
    let me: Value = c.get(api("/api/me")).bearer_auth(&bob).send().await.unwrap().json().await.unwrap();
    assert_eq!(me["show_last_seen"], false);
    let list: Value = c.get(api("/api/contacts")).bearer_auth(&alice).send().await.unwrap().json().await.unwrap();
    assert!(list["contacts"][0]["last_seen"].is_null());

    // Réciproque : Bob le remontre, Alice cache le sien -> elle ne voit plus celui de Bob
    c.put(api("/api/me")).bearer_auth(&bob).json(&json!({ "show_last_seen": true })).send().await.unwrap();
    c.put(api("/api/me")).bearer_auth(&alice).json(&json!({ "show_last_seen": false })).send().await.unwrap();
    let list: Value = c.get(api("/api/contacts")).bearer_auth(&alice).send().await.unwrap().json().await.unwrap();
    assert!(list["contacts"][0]["last_seen"].is_null());
    c.put(api("/api/me")).bearer_auth(&alice).json(&json!({ "show_last_seen": true })).send().await.unwrap();

    // Bob bloque Alice : plus rien
    c.post(api("/api/blocks/alice")).bearer_auth(&bob).send().await.unwrap();
    let list: Value = c.get(api("/api/contacts")).bearer_auth(&alice).send().await.unwrap().json().await.unwrap();
    assert!(list["contacts"][0]["last_seen"].is_null());
}

/// Audit F03 : une session révoquée ne peut plus rien faire sur sa connexion temps réel déjà ouverte.
#[tokio::test]
async fn revocation_coupe_le_websocket() {
    let host = spawn_server().await;
    let c = Client::new();
    let api = |p: &str| format!("http://{host}{p}");
    let alice = token_for(&c, &host, "alice").await;
    let bob = token_for(&c, &host, "bob").await;
    c.post(api("/api/contacts")).bearer_auth(&alice).json(&json!({ "username": "bob" })).send().await.unwrap();
    c.post(api("/api/contacts/alice/accept")).bearer_auth(&bob).send().await.unwrap();
    let mut ws_b = ws_connect(&host, &bob).await;

    for (cas, revoke) in [("logout", "/api/logout"), ("logout_all", "/api/logout_all")] {
        // nouvelle session d'Alice à chaque cas
        let r: Value = c.post(api("/api/login")).json(&json!({ "username": "alice", "password": PASSWORD })).send().await.unwrap().json().await.unwrap();
        let tok = r["token"].as_str().unwrap().to_string();
        let mut ws_a = ws_connect(&host, &tok).await;
        assert_eq!(c.post(api(revoke)).bearer_auth(&tok).send().await.unwrap().status(), 204, "{cas}");
        // la connexion est prévenue et fermée…
        let e = recv_type(&mut ws_a, "error").await;
        assert_eq!(e["error"], "auth", "{cas}");
        // …et ce qu'elle envoie encore n'est plus relayé
        let _ = ws_a.send(Message::Text(json!({ "type": "send", "to": "bob", "id": "x", "payload": "après révocation" }).to_string().into())).await;
        let got = tokio::time::timeout(Duration::from_millis(800), async {
            loop {
                if recv_type(&mut ws_b, "message").await["payload"] == "après révocation" { return true; }
            }
        }).await;
        assert!(got.is_err(), "{cas} : message relayé après révocation");
    }

    // Récupération par phrase (mot de passe oublié… ou volé) : la connexion ouverte est coupée
    let _ = alice; // (sa première session a été révoquée par logout_all ci-dessus)
    let r: Value = c.post(api("/api/login")).json(&json!({ "username": "alice", "password": PASSWORD })).send().await.unwrap().json().await.unwrap();
    let mut ws_a = ws_connect(&host, r["token"].as_str().unwrap()).await;
    let r = c.post(api("/api/recover")).json(&json!({ "username": "alice", "recovery_phrase": PHRASE, "new_password": "nouveau-mot-de-passe" })).send().await.unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(recv_type(&mut ws_a, "error").await["error"], "auth");

    // Remplacée par une connexion plus récente : l'ancienne ne peut plus rien envoyer
    let r: Value = c.post(api("/api/login")).json(&json!({ "username": "alice", "password": "nouveau-mot-de-passe" })).send().await.unwrap().json().await.unwrap();
    let tok = r["token"].as_str().unwrap().to_string();
    let mut old = ws_connect(&host, &tok).await;
    let _new = ws_connect(&host, &tok).await;
    recv_type(&mut old, "replaced").await;
    let _ = old.send(Message::Text(json!({ "type": "send", "to": "bob", "id": "y", "payload": "fantôme" }).to_string().into())).await;
    let got = tokio::time::timeout(Duration::from_millis(800), async {
        loop {
            if recv_type(&mut ws_b, "message").await["payload"] == "fantôme" { return true; }
        }
    }).await;
    assert!(got.is_err(), "message relayé par une connexion remplacée");
}

/// Audit F04 : messages en attente bornés par expéditeur, et débit des trames limité.
#[tokio::test]
async fn quotas_et_debit() {
    let host = spawn_server().await;
    let c = Client::new();
    let api = |p: &str| format!("http://{host}{p}");
    let alice = token_for(&c, &host, "alice").await;
    let bob = token_for(&c, &host, "bob").await;
    c.post(api("/api/contacts")).bearer_auth(&alice).json(&json!({ "username": "bob" })).send().await.unwrap();
    c.post(api("/api/contacts/alice/accept")).bearer_auth(&bob).send().await.unwrap();

    // Bob est absent : Alice remplit sa file. Au-delà du quota, refus explicite.
    let mut ws_a = ws_connect(&host, &alice).await;
    let (mut ok, mut refused) = (0, 0);
    for i in 0..320 {
        ws_send(&mut ws_a, json!({ "type": "send", "to": "bob", "id": format!("m{i}"), "payload": "x" })).await;
        // au rythme permis (pas de rafale)
        let r = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let m = ws_a.next().await.unwrap().unwrap();
                if let Message::Text(t) = m {
                    let v: Value = serde_json::from_str(t.as_str()).unwrap();
                    if v["type"] == "sent" || v["type"] == "send_error" { return v; }
                }
            }
        }).await.unwrap();
        if r["type"] == "sent" { ok += 1 } else { assert_eq!(r["error"], "quota"); refused += 1 }
        if i % 30 == 29 { tokio::time::sleep(Duration::from_millis(1000)).await; }
    }
    assert_eq!((ok, refused), (300, 20), "quota par expéditeur");

    // Bob revient : il reçoit bien les 300, par pages
    let mut ws_b = ws_connect(&host, &bob).await;
    let mut n = 0;
    while n < 300 { recv_type(&mut ws_b, "message").await; n += 1; }

    // Rafale de trames : la connexion est coupée
    for i in 0..200 {
        if ws_a.send(Message::Text(json!({ "type": "ping", "n": i }).to_string().into())).await.is_err() { break; }
    }
    let closed = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match ws_a.next().await {
                None | Some(Err(_)) | Some(Ok(Message::Close(_))) => return true,
                _ => {}
            }
        }
    }).await;
    assert_eq!(closed, Ok(true), "rafale tolérée");
}

/// Veilleur Android : réveillé quand un message attend (sans le contenu), invisible, muet, révocable.
#[tokio::test]
async fn veilleur_android() {
    let host = spawn_server().await;
    let c = Client::new();
    let api = |p: &str| format!("http://{host}{p}");
    let alice = token_for(&c, &host, "alice").await;
    let bob = token_for(&c, &host, "bob").await;
    c.put(api("/api/me")).bearer_auth(&alice).json(&json!({ "display_name": "Alice ✿" })).send().await.unwrap();
    c.post(api("/api/contacts")).bearer_auth(&alice).json(&json!({ "username": "bob" })).send().await.unwrap();
    c.post(api("/api/contacts/alice/accept")).bearer_auth(&bob).send().await.unwrap();
    let mut ws_a = ws_connect(&host, &alice).await;

    // Le téléphone de Bob (appli fermée) ouvre un veilleur : Bob reste hors ligne pour Alice
    let (mut w, _) = connect_async(format!("ws://{host}/ws")).await.unwrap();
    ws_send(&mut w, json!({ "type": "auth", "token": bob, "watch": true })).await;
    assert_eq!(recv_type(&mut w, "ready").await["watch"], true);
    let list: Value = c.get(api("/api/contacts")).bearer_auth(&alice).send().await.unwrap().json().await.unwrap();
    assert_eq!(list["contacts"][0]["status"], "offline");

    // Alice écrit : le message attend, le veilleur est réveillé avec le nom, sans le contenu
    ws_send(&mut ws_a, json!({ "type": "send", "to": "bob", "id": "m1", "payload": "secret" })).await;
    let wk = recv_type(&mut w, "wake").await;
    assert_eq!((wk["from"].as_str(), wk["name"].as_str(), wk["count"].as_i64()), (Some("alice"), Some("Alice ✿"), Some(1)));
    assert!(wk.get("payload").is_none(), "jamais le contenu");
    ws_send(&mut ws_a, json!({ "type": "send", "to": "bob", "id": "m2", "payload": "secret 2" })).await;
    assert_eq!(recv_type(&mut w, "wake").await["count"], 2);

    // Rattrapage : un veilleur qui se reconnecte apprend tout de suite ce qui attend
    let (mut w2, _) = connect_async(format!("ws://{host}/ws")).await.unwrap();
    ws_send(&mut w2, json!({ "type": "auth", "token": bob, "watch": true })).await;
    let r = recv_type(&mut w2, "wake").await;
    assert_eq!((r["from"].as_str(), r["count"].as_i64()), (Some("alice"), Some(2)));
    ws_send(&mut w2, json!({ "type": "ping" })).await;
    recv_type(&mut w2, "pong").await;

    // Le veilleur ne peut rien envoyer
    ws_send(&mut w, json!({ "type": "send", "to": "alice", "id": "x", "payload": "depuis le veilleur" })).await;
    let got = tokio::time::timeout(Duration::from_millis(600), async {
        loop { if recv_type(&mut ws_a, "message").await["payload"] == "depuis le veilleur" { return true; } }
    }).await;
    assert!(got.is_err(), "un veilleur ne doit rien relayer");

    // Bob ouvre l'appli : il reçoit le message en attente normalement
    let mut ws_b = ws_connect(&host, &bob).await;
    assert_eq!(recv_type(&mut ws_b, "message").await["payload"], "secret");
    assert_eq!(recv_type(&mut ws_b, "message").await["payload"], "secret 2");

    // Déconnexion de tous les appareils : le veilleur est coupé aussi
    c.post(api("/api/logout_all")).bearer_auth(&bob).send().await.unwrap();
    assert_eq!(recv_type(&mut w, "error").await["error"], "auth");
}

// ---------- accusés de réception et connexions mortes ----------

/// Connexion d'une appli qui confirme ce qu'elle reçoit.
async fn ws_connect_ack(host: &str, token: &str) -> Ws {
    let (mut ws, _) = connect_async(format!("ws://{host}/ws")).await.unwrap();
    ws_send(&mut ws, json!({ "type": "auth", "token": token, "ack": true })).await;
    recv_type(&mut ws, "ready").await;
    ws
}

/// Tous les messages reçus jusqu'au prochain « pong » : prouve aussi qu'il n'y en a pas d'autre.
async fn messages_until_pong(ws: &mut Ws) -> Vec<Value> {
    ws_send(ws, json!({ "type": "ping" })).await;
    let mut out = Vec::new();
    loop {
        let m = tokio::time::timeout(Duration::from_secs(5), ws.next()).await.unwrap().unwrap().unwrap();
        if let Message::Text(t) = m {
            let v: Value = serde_json::from_str(t.as_str()).unwrap();
            match v["type"].as_str().unwrap() {
                "message" => out.push(v),
                "pong" => return out,
                _ => {}
            }
        }
    }
}

fn ids(list: &[Value]) -> Vec<&str> {
    list.iter().map(|m| m["id"].as_str().unwrap()).collect()
}

async fn friends(c: &Client, host: &str) -> (String, String) {
    let (a, b) = (token_for(c, host, "alice").await, token_for(c, host, "bob").await);
    c.post(format!("http://{host}/api/contacts")).bearer_auth(&a).json(&json!({ "username": "bob" })).send().await.unwrap();
    let r = c.post(format!("http://{host}/api/contacts/alice/accept")).bearer_auth(&b).send().await.unwrap();
    assert_eq!(r.status(), 200);
    (a, b)
}

#[tokio::test]
async fn message_garde_jusqu_a_l_accuse() {
    let host = spawn_server().await;
    let c = Client::new();
    let (a, b) = friends(&c, &host).await;
    let mut alice = ws_connect_ack(&host, &a).await;
    let mut bob = ws_connect_ack(&host, &b).await;
    messages_until_pong(&mut bob).await;
    for id in ["m1", "m2"] {
        ws_send(&mut alice, json!({ "type": "send", "to": "bob", "id": id, "payload": "x" })).await;
        assert_eq!(recv_type(&mut alice, "sent").await["queued"], false);
    }
    let got = messages_until_pong(&mut bob).await;
    assert_eq!(ids(&got), ["m1", "m2"]);
    // Bob ne confirme que le premier ; Alice ne peut pas confirmer à sa place
    ws_send(&mut bob, json!({ "type": "ack", "mids": [got[0]["mid"]] })).await;
    messages_until_pong(&mut bob).await;
    ws_send(&mut alice, json!({ "type": "ack", "mids": [got[1]["mid"]] })).await;
    messages_until_pong(&mut alice).await;
    // Reconnexion : seul le second revient, avec le même numéro
    let mut bob = ws_connect_ack(&host, &b).await;
    let again = messages_until_pong(&mut bob).await;
    assert_eq!(ids(&again), ["m2"]);
    assert_eq!(again[0]["mid"], got[1]["mid"]);
    ws_send(&mut bob, json!({ "type": "ack", "mids": [again[0]["mid"]] })).await;
    messages_until_pong(&mut bob).await;
    let mut bob = ws_connect_ack(&host, &b).await;
    assert!(messages_until_pong(&mut bob).await.is_empty());
}

#[tokio::test]
async fn envoi_repete_transmis_une_seule_fois() {
    let host = spawn_server().await;
    let c = Client::new();
    let (a, b) = friends(&c, &host).await;
    let msg = json!({ "type": "send", "to": "bob", "id": "m1", "payload": "x" });
    let mut alice = ws_connect_ack(&host, &a).await;
    ws_send(&mut alice, msg.clone()).await;
    recv_type(&mut alice, "sent").await;
    // Alice n'a pas vu le « sent » (coupure) : elle renvoie le même après reconnexion
    let mut alice = ws_connect_ack(&host, &a).await;
    ws_send(&mut alice, msg).await;
    assert_eq!(recv_type(&mut alice, "sent").await["id"], "m1");
    let mut bob = ws_connect_ack(&host, &b).await;
    assert_eq!(ids(&messages_until_pong(&mut bob).await), ["m1"]);
}

/// Un afflux pendant que Bob récupère une longue file : rien ne manque, rien ne change d'ordre.
#[tokio::test]
async fn reprise_pendant_un_afflux() {
    let host = spawn_server().await;
    let c = Client::new();
    let (a, b) = friends(&c, &host).await;
    let mut alice = ws_connect_ack(&host, &a).await;
    let send = |n: usize| json!({ "type": "send", "to": "bob", "id": format!("m{n:03}"), "payload": "x" });
    for n in 0..60 {
        ws_send(&mut alice, send(n)).await;
        tokio::time::sleep(Duration::from_millis(26)).await; // sous la limite de débit
    }
    let sender = tokio::spawn(async move {
        for n in 60..120 {
            ws_send(&mut alice, send(n)).await;
            tokio::time::sleep(Duration::from_millis(26)).await;
        }
        alice
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut bob = ws_connect_ack(&host, &b).await;
    let mut got: Vec<String> = Vec::new();
    while got.last().map(String::as_str) != Some("m119") {
        let id = recv_type(&mut bob, "message").await["id"].as_str().unwrap().to_string();
        if !got.contains(&id) {
            got.push(id);
        }
    }
    sender.await.unwrap();
    assert_eq!(got, (0..120).map(|n| format!("m{n:03}")).collect::<Vec<_>>());
}

/// Le téléphone de Bob perd le réseau sans prévenir : la connexion reste ouverte mais muette.
#[tokio::test]
async fn connexion_morte_rien_de_perdu() {
    let host = spawn_server_with(Duration::from_millis(400)).await;
    let c = Client::new();
    let (a, b) = friends(&c, &host).await;
    let mut alice = ws_connect_ack(&host, &a).await;
    // jamais relue ensuite : elle ne répond donc pas aux pings
    let _morte = ws_connect_ack(&host, &b).await;
    let (mut veilleur, _) = connect_async(format!("ws://{host}/ws")).await.unwrap();
    ws_send(&mut veilleur, json!({ "type": "auth", "token": b, "watch": true })).await;
    recv_type(&mut veilleur, "ready").await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    ws_send(&mut alice, json!({ "type": "send", "to": "bob", "id": "m1", "payload": "x" })).await;
    recv_type(&mut alice, "sent").await;
    // le serveur s'en aperçoit : Bob passe hors ligne, et son téléphone est réveillé
    loop {
        if recv_type(&mut alice, "presence").await["status"] == "offline" {
            break;
        }
    }
    assert_eq!(recv_type(&mut veilleur, "wake").await["from"], "alice");
    let mut bob = ws_connect_ack(&host, &b).await;
    assert_eq!(ids(&messages_until_pong(&mut bob).await), ["m1"]);
}
