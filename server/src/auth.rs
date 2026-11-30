//! Comptes : inscription, connexion, déconnexion, récupération par phrase, profil.
//!
//! Version 0 : le mot de passe arrive au serveur (dans une connexion chiffrée TLS en production) et
//! n'est stocké que sous forme d'empreinte Argon2id. Étape suivante prévue : le protocole OPAQUE,
//! pour que le mot de passe ne quitte plus jamais l'appareil. Les routes `/api/login` et
//! `/api/register` seront remplacées, le reste du serveur ne bougera pas.

use std::sync::OnceLock;

use argon2::{
    password_hash::{
        rand_core::{OsRng, RngCore},
        SaltString,
    },
    Argon2, PasswordHash, PasswordHasher, PasswordVerifier,
};
use axum::{
    extract::{FromRequestParts, State},
    http::{header, request::Parts, StatusCode},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;

use crate::{
    db,
    error::{AppError, AppResult},
    now, ws, AppState,
};

/// Identifiants qu'on ne peut pas prendre (pour éviter les faux comptes « officiels »).
pub const RESERVED: &[&str] = &["admin", "papote", "ploc", "support", "moderateur", "moderation", "root", "system", "equipe"];
const SESSION_DAYS: i64 = 30;
const MAX_DISPLAY_NAME: usize = 130;
const MAX_PERSONAL_MESSAGE: usize = 130;

// ---------- règles ----------

/// 3 à 20 caractères : lettres minuscules, chiffres, `_` ou `.`. Les majuscules sont converties.
pub fn normalize_username(raw: &str) -> AppResult<String> {
    let u = raw.trim().to_lowercase();
    let ok = (3..=20).contains(&u.chars().count())
        && u.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '.');
    if ok {
        Ok(u)
    } else {
        Err(AppError::bad("Identifiant invalide : 3 à 20 caractères, lettres minuscules, chiffres, _ ou ."))
    }
}

fn normalize_phrase(p: &str) -> String {
    p.split_whitespace().map(str::to_lowercase).collect::<Vec<_>>().join(" ")
}

fn check_password(p: &str) -> AppResult<()> {
    match p.chars().count() {
        n if n < 10 => Err(AppError::bad("Mot de passe trop court : 10 caractères minimum.")),
        n if n > 256 => Err(AppError::bad("Mot de passe trop long : 256 caractères maximum.")),
        _ => Ok(()),
    }
}

fn check_len(value: &str, max: usize, what: &str) -> AppResult<()> {
    if value.chars().count() > max {
        Err(AppError::bad(format!("{what} trop long : {max} caractères maximum.")))
    } else {
        Ok(())
    }
}

// ---------- empreintes ----------

/// Empreinte Argon2id (calcul volontairement coûteux, fait hors du fil principal).
/// Au plus 4 calculs Argon2 en même temps (≈ 20 Mo et un cœur chacun) : une rafale de requêtes fait
/// la queue au lieu de saturer le CPU et la mémoire du conteneur.
static HASH_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

pub async fn hash_secret(secret: String) -> AppResult<String> {
    let _slot = HASH_SLOTS.acquire().await.map_err(|e| AppError::Internal(e.to_string()))?;
    tokio::task::spawn_blocking(move || {
        let salt = SaltString::generate(&mut OsRng);
        Argon2::default().hash_password(secret.as_bytes(), &salt).map(|h| h.to_string())
    })
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?
    .map_err(|e| AppError::Internal(e.to_string()))
}

/// Vérifie un secret. Sans compte (`None`), on fait quand même le calcul sur une fausse empreinte :
/// la réponse prend le même temps, et on ne peut pas deviner quels identifiants existent.
pub async fn verify_secret(secret: String, hash: Option<String>) -> bool {
    static DUMMY: OnceLock<String> = OnceLock::new();
    let Ok(_slot) = HASH_SLOTS.acquire().await else { return false };
    tokio::task::spawn_blocking(move || {
        let exists = hash.is_some();
        let hash = hash.unwrap_or_else(|| {
            DUMMY
                .get_or_init(|| {
                    let salt = SaltString::generate(&mut OsRng);
                    Argon2::default().hash_password(b"papote-faux-compte", &salt).expect("argon2").to_string()
                })
                .clone()
        });
        let ok = PasswordHash::new(&hash)
            .map(|h| Argon2::default().verify_password(secret.as_bytes(), &h).is_ok())
            .unwrap_or(false);
        ok && exists
    })
    .await
    .unwrap_or(false)
}

pub fn hash_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

/// Octets aléatoires fournis par le système (jetons, secrets 2FA).
pub fn rand_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    OsRng.fill_bytes(&mut bytes);
    bytes
}

fn new_token() -> String {
    hex::encode(rand_bytes::<32>())
}

/// Redemande le mot de passe avant une action sensible (2FA). Même limite anti-force brute que la connexion.
pub async fn verify_password_of(st: &AppState, user_id: i64, username: &str, password: String) -> AppResult<()> {
    let key = format!("login:{username}");
    if !st.limiter.allowed(&key) {
        return Err(AppError::TooManyRequests("Trop de tentatives. Réessaie dans 15 minutes.".into()));
    }
    let (hash,): (String,) =
        sqlx::query_as("SELECT password_hash FROM users WHERE id = ?").bind(user_id).fetch_one(&st.db).await?;
    if verify_secret(password, Some(hash)).await {
        Ok(())
    } else {
        st.limiter.fail(&key);
        Err(AppError::bad("Mot de passe incorrect."))
    }
}

// ---------- session ----------

/// (id, identifiant) du compte lié à un jeton encore valide.
pub async fn session_user(db: &SqlitePool, token: &str) -> sqlx::Result<Option<(i64, String)>> {
    sqlx::query_as(
        "SELECT u.id, u.username FROM sessions s JOIN users u ON u.id = s.user_id
         WHERE s.token_hash = ? AND s.expires_at > ?",
    )
    .bind(hash_token(token))
    .bind(now())
    .fetch_optional(db)
    .await
}

/// Compte d'une session encore valable, par empreinte du jeton (revérification des connexions ouvertes).
pub async fn session_by_hash(db: &SqlitePool, token_hash: &str) -> sqlx::Result<Option<i64>> {
    let r: Option<(i64,)> = sqlx::query_as("SELECT user_id FROM sessions WHERE token_hash = ? AND expires_at > ?")
        .bind(token_hash)
        .bind(now())
        .fetch_optional(db)
        .await?;
    Ok(r.map(|(id,)| id))
}

/// Le compte connecté, lu depuis l'en-tête `Authorization: Bearer <jeton>`.
pub struct AuthUser {
    pub id: i64,
    pub username: String,
    pub token_hash: String,
}

impl FromRequestParts<AppState> for AuthUser {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Self::Rejection> {
        let token = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .ok_or_else(|| AppError::unauthorized("Connexion requise."))?;
        let (id, username) = session_user(&state.db, token)
            .await?
            .ok_or_else(|| AppError::unauthorized("Session expirée, reconnecte-toi."))?;
        Ok(AuthUser { id, username, token_hash: hash_token(token) })
    }
}

// ---------- routes ----------

#[derive(Deserialize)]
pub struct RegisterReq {
    username: String,
    password: String,
    #[serde(default)]
    display_name: Option<String>,
    /// Générée par l'appli et montrée une seule fois à l'utilisateur. Le serveur n'en garde que l'empreinte.
    recovery_phrase: String,
}

pub async fn register(
    State(st): State<AppState>,
    crate::ClientIp(ip): crate::ClientIp,
    Json(req): Json<RegisterReq>,
) -> AppResult<(StatusCode, Json<Value>)> {
    // Au plus 5 comptes par heure depuis une même adresse IP
    let ip_key = format!("ip-signup:{ip}");
    if !st.ip_limiter.allowed(&ip_key) {
        return Err(AppError::TooManyRequests("Trop de comptes créés depuis ta connexion. Réessaie dans une heure.".into()));
    }
    let username = normalize_username(&req.username)?;
    if RESERVED.contains(&username.as_str()) {
        return Err(AppError::conflict("Cet identifiant est réservé."));
    }
    check_password(&req.password)?;
    let phrase = normalize_phrase(&req.recovery_phrase);
    if phrase.split(' ').count() != 12 {
        return Err(AppError::bad("La phrase de récupération doit contenir 12 mots."));
    }
    let display = req
        .display_name
        .map(|d| d.trim().to_string())
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| username.clone());
    check_len(&display, MAX_DISPLAY_NAME, "Pseudo")?;
    if db::user_by_name(&st.db, &username).await?.is_some() || is_retired(&st.db, &username).await? {
        return Err(AppError::conflict("Cet identifiant est déjà pris."));
    }

    st.ip_limiter.fail(&ip_key);
    let password_hash = hash_secret(req.password).await?;
    let recovery_hash = hash_secret(phrase).await?;
    let inserted = sqlx::query(
        "INSERT INTO users (username, display_name, personal_message, password_hash, recovery_hash, created_at)
         VALUES (?, ?, '', ?, ?, ?)",
    )
    .bind(&username)
    .bind(&display)
    .bind(password_hash)
    .bind(recovery_hash)
    .bind(now())
    .execute(&st.db)
    .await;
    match inserted {
        Ok(_) => Ok((StatusCode::CREATED, Json(json!({ "username": username, "display_name": display })))),
        // Deux inscriptions simultanées avec le même identifiant
        Err(e) if e.as_database_error().is_some_and(|d| d.is_unique_violation()) => {
            Err(AppError::conflict("Cet identifiant est déjà pris."))
        }
        Err(e) => Err(e.into()),
    }
}

#[derive(Deserialize)]
pub struct LoginReq {
    username: String,
    password: String,
    /// Code à 6 chiffres, seulement si la double authentification est activée
    #[serde(default)]
    code: Option<String>,
}

pub async fn login(
    State(st): State<AppState>,
    crate::ClientIp(ip): crate::ClientIp,
    Json(req): Json<LoginReq>,
) -> AppResult<Json<Value>> {
    let username = req.username.trim().to_lowercase();
    let key = format!("login:{username}");
    // Par compte (10 échecs / 15 min) et par IP, tous comptes confondus (50 / 15 min)
    let ip_key = format!("ip-login:{ip}");
    if !st.limiter.allowed(&key) || !st.ip_limiter.allowed(&ip_key) {
        return Err(AppError::TooManyRequests("Trop de tentatives. Réessaie dans 15 minutes.".into()));
    }
    let row: Option<(i64, String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT id, password_hash, display_name, personal_message, totp_secret FROM users WHERE username = ?",
    )
    .bind(&username)
    .fetch_optional(&st.db)
    .await?;
    let ok = verify_secret(req.password, row.as_ref().map(|r| r.1.clone())).await;
    let Some((id, _, display_name, personal_message, totp)) = row.filter(|_| ok) else {
        st.limiter.fail(&key);
        st.ip_limiter.fail(&ip_key);
        return Err(AppError::unauthorized("Identifiant ou mot de passe incorrect."));
    };
    // Double authentification : demandée seulement une fois le mot de passe vérifié.
    // Un mauvais code compte comme un échec (même limite : 10 essais / 15 min).
    if let Some(secret) = totp {
        let Some(code) = req.code.as_deref().filter(|c| !c.trim().is_empty()) else {
            return Err(AppError::TwoFactorRequired);
        };
        if !crate::totp::check_and_consume(&st.db, id, &secret, code).await? {
            st.limiter.fail(&key);
            return Err(AppError::unauthorized("Code de double authentification incorrect."));
        }
    }
    st.limiter.reset(&key);

    let token = new_token();
    let t = now();
    sqlx::query("INSERT INTO sessions (token_hash, user_id, created_at, expires_at) VALUES (?, ?, ?, ?)")
        .bind(hash_token(&token))
        .bind(id)
        .bind(t)
        .bind(t + SESSION_DAYS * 24 * 3600)
        .execute(&st.db)
        .await?;
    let avatar = db::profile(&st.db, id).await?.map(|p| p["avatar"].clone()).unwrap_or_default();
    Ok(Json(json!({
        "token": token,
        "username": username,
        "display_name": display_name,
        "personal_message": personal_message,
        "avatar": avatar,
    })))
}

pub async fn logout(State(st): State<AppState>, user: AuthUser) -> AppResult<StatusCode> {
    sqlx::query("DELETE FROM sessions WHERE token_hash = ?").bind(&user.token_hash).execute(&st.db).await?;
    // la connexion temps réel ouverte avec cette session est coupée tout de suite
    st.hub.kick_token(user.id, &user.token_hash).await;
    Ok(StatusCode::NO_CONTENT)
}

/// Un identifiant supprimé ne redevient jamais libre : personne ne peut se faire passer pour l'ancien
/// titulaire auprès de ses amis. On n'en garde que l'empreinte.
async fn is_retired(db: &SqlitePool, username: &str) -> sqlx::Result<bool> {
    let row: Option<(String,)> = sqlx::query_as("SELECT username_hash FROM retired_usernames WHERE username_hash = ?")
        .bind(hash_token(username))
        .fetch_optional(db)
        .await?;
    Ok(row.is_some())
}

#[derive(Deserialize)]
pub struct DeleteReq {
    password: String,
    #[serde(default)]
    code: Option<String>,
}

/// Supprimer son compte : profil, image, sessions, contacts et messages en attente disparaissent
/// (cascade). Mot de passe obligatoire, et code 2FA si elle est activée.
pub async fn delete_account(State(st): State<AppState>, user: AuthUser, Json(req): Json<DeleteReq>) -> AppResult<StatusCode> {
    verify_password_of(&st, user.id, &user.username, req.password).await?;
    if let Some(secret) = crate::totp::secret_of(&st.db, user.id).await? {
        let code = req.code.unwrap_or_default();
        if !crate::totp::check_and_consume(&st.db, user.id, &secret, &code).await? {
            st.limiter.fail(&format!("login:{}", user.username));
            return Err(AppError::bad("Code de double authentification incorrect."));
        }
    }
    // Les contacts sont prévenus avant que le lien disparaisse
    ws::notify_contacts(&st, user.id, &json!({ "type": "contact_removed", "user": user.username })).await;
    st.hub.kick(user.id).await;
    let mut tx = st.db.begin().await?;
    sqlx::query("INSERT OR IGNORE INTO retired_usernames (username_hash) VALUES (?)")
        .bind(hash_token(&user.username))
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM users WHERE id = ?").bind(user.id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// « Se déconnecter de tous les appareils » : toutes les sessions du compte sont fermées, celle-ci comprise.
pub async fn logout_all(State(st): State<AppState>, user: AuthUser) -> AppResult<StatusCode> {
    sqlx::query("DELETE FROM sessions WHERE user_id = ?").bind(user.id).execute(&st.db).await?;
    if st.hub.kick(user.id).await {
        ws::notify_contacts(&st, user.id, &json!({ "type": "presence", "user": user.username, "status": "offline" })).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct RecoverReq {
    username: String,
    recovery_phrase: String,
    new_password: String,
}

/// « Mot de passe oublié » : la phrase de 12 mots permet d'en choisir un nouveau.
/// Toutes les sessions ouvertes sont fermées.
pub async fn recover(State(st): State<AppState>, Json(req): Json<RecoverReq>) -> AppResult<Json<Value>> {
    let username = req.username.trim().to_lowercase();
    let key = format!("recover:{username}");
    if !st.limiter.allowed(&key) {
        return Err(AppError::TooManyRequests("Trop de tentatives. Réessaie dans 15 minutes.".into()));
    }
    check_password(&req.new_password)?;
    let row: Option<(i64, String)> = sqlx::query_as("SELECT id, recovery_hash FROM users WHERE username = ?")
        .bind(&username)
        .fetch_optional(&st.db)
        .await?;
    let ok = verify_secret(normalize_phrase(&req.recovery_phrase), row.as_ref().map(|r| r.1.clone())).await;
    let Some((id, _)) = row.filter(|_| ok) else {
        st.limiter.fail(&key);
        return Err(AppError::unauthorized("Identifiant ou phrase de récupération incorrects."));
    };
    st.limiter.reset(&key);

    let password_hash = hash_secret(req.new_password).await?;
    // La phrase est la clé maîtresse du compte : elle désactive aussi la double authentification
    // (sinon, un téléphone perdu = un compte perdu).
    sqlx::query("UPDATE users SET password_hash = ?, totp_secret = NULL, totp_pending = NULL WHERE id = ?")
        .bind(password_hash)
        .bind(id)
        .execute(&st.db)
        .await?;
    sqlx::query("DELETE FROM sessions WHERE user_id = ?").bind(id).execute(&st.db).await?;
    // mot de passe réinitialisé : toute connexion ouverte (peut-être celle d'un voleur) est coupée
    st.hub.kick(id).await;
    Ok(Json(json!({ "ok": true })))
}

pub async fn me(State(st): State<AppState>, user: AuthUser) -> AppResult<Json<Value>> {
    let mut profile = db::profile(&st.db, user.id).await?.ok_or_else(|| AppError::unauthorized("Compte introuvable."))?;
    let (shows,): (i64,) = sqlx::query_as("SELECT show_last_seen FROM users WHERE id = ?").bind(user.id).fetch_one(&st.db).await?;
    profile["show_last_seen"] = json!(shows != 0);
    Ok(Json(profile))
}

#[derive(Deserialize)]
pub struct UpdateMeReq {
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    personal_message: Option<String>,
    /// Image dessinée livrée avec l'appli (ex. « m-orange »). Remplace une éventuelle image perso.
    #[serde(default)]
    avatar_preset: Option<String>,
    /// Montrer « vu il y a … » à ses contacts (et voir le leur : c'est réciproque)
    #[serde(default)]
    show_last_seen: Option<bool>,
}

/// Changer son pseudo et/ou son message perso. Les contacts connectés sont prévenus en direct.
pub async fn update_me(State(st): State<AppState>, user: AuthUser, Json(req): Json<UpdateMeReq>) -> AppResult<Json<Value>> {
    let display = req.display_name.map(|d| d.trim().to_string());
    if let Some(d) = &display {
        if d.is_empty() {
            return Err(AppError::bad("Le pseudo ne peut pas être vide."));
        }
        check_len(d, MAX_DISPLAY_NAME, "Pseudo")?;
    }
    if let Some(m) = &req.personal_message {
        check_len(m, MAX_PERSONAL_MESSAGE, "Message perso")?;
    }
    if let Some(p) = &req.avatar_preset {
        crate::avatar::set_preset(&st.db, user.id, p).await?;
    }
    sqlx::query(
        "UPDATE users SET display_name = COALESCE(?, display_name), personal_message = COALESCE(?, personal_message),
         show_last_seen = COALESCE(?, show_last_seen) WHERE id = ?",
    )
    .bind(display)
    .bind(req.personal_message)
    .bind(req.show_last_seen.map(i64::from))
    .bind(user.id)
    .execute(&st.db)
    .await?;

    Ok(Json(publish_profile(&st, user.id).await?))
}

/// Relit le profil et le pousse en direct aux contacts connectés.
pub async fn publish_profile(st: &AppState, id: i64) -> AppResult<Value> {
    let profile = db::profile(&st.db, id).await?.ok_or_else(|| AppError::unauthorized("Compte introuvable."))?;
    ws::notify_contacts(st, id, &json!({ "type": "profile", "user": profile })).await;
    Ok(profile)
}
