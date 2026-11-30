//! La base de données (SQLite pour l'instant, PostgreSQL plus tard) et les requêtes partagées.
//!
//! Ce que le serveur stocke, et rien d'autre :
//! - les comptes : identifiant, pseudo, message perso, empreintes Argon2 du mot de passe et de la phrase de récupération ;
//! - les sessions : l'empreinte SHA-256 du jeton (jamais le jeton lui-même) ;
//! - les contacts et les invitations ;
//! - les messages en attente de livraison (contenu opaque, chiffré par les clients),
//!   supprimés dès qu'ils sont livrés, ou au bout de 30 jours.

use std::str::FromStr;

use sqlx::{
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
    SqlitePool,
};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS users (
    id               INTEGER PRIMARY KEY,
    username         TEXT NOT NULL UNIQUE,
    display_name     TEXT NOT NULL,
    personal_message TEXT NOT NULL DEFAULT '',
    password_hash    TEXT NOT NULL,
    recovery_hash    TEXT NOT NULL,
    created_at       INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS sessions (
    token_hash TEXT PRIMARY KEY,
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS contacts (
    requester_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    addressee_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    status       TEXT NOT NULL CHECK (status IN ('pending', 'accepted')),
    created_at   INTEGER NOT NULL,
    PRIMARY KEY (requester_id, addressee_id)
);
CREATE TABLE IF NOT EXISTS pending_messages (
    id           INTEGER PRIMARY KEY,
    recipient_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    sender_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    client_id    TEXT NOT NULL,
    payload      TEXT NOT NULL,
    sent_at      INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pending_recipient ON pending_messages (recipient_id);
CREATE INDEX IF NOT EXISTS idx_sessions_user ON sessions (user_id);
CREATE TABLE IF NOT EXISTS key_packages (
    id          INTEGER PRIMARY KEY,
    user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    data        BLOB NOT NULL,
    last_resort INTEGER NOT NULL DEFAULT 0,
    created_at  INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_key_packages_user ON key_packages (user_id, last_resort, id);
CREATE TABLE IF NOT EXISTS blocks (
    blocker_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    blocked_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (blocker_id, blocked_id)
);
CREATE TABLE IF NOT EXISTS retired_usernames (
    username_hash TEXT PRIMARY KEY
);
CREATE TABLE IF NOT EXISTS avatar_images (
    user_id INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    mime    TEXT NOT NULL,
    data    BLOB NOT NULL
)
";

/// Ouvre la base (la crée si besoin) et prépare les tables.
/// `sqlite::memory:` donne une base jetable, utilisée par les tests.
pub async fn connect_db(url: &str) -> sqlx::Result<SqlitePool> {
    let opts = SqliteConnectOptions::from_str(url)?
        .create_if_missing(true)
        .foreign_keys(true)
        // Un message livré (ou une session fermée) est écrasé dans le fichier, pas seulement marqué libre
        .pragma("secure_delete", "ON");
    let memory = url.contains(":memory:");
    let mut pool_opts = SqlitePoolOptions::new().max_connections(if memory { 1 } else { 5 });
    if memory {
        // Une base en mémoire disparaît avec sa connexion : on la garde ouverte.
        pool_opts = pool_opts.min_connections(1).idle_timeout(None).max_lifetime(None);
    }
    let pool = pool_opts.connect_with(opts).await?;
    for stmt in SCHEMA.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        sqlx::query(stmt).execute(&pool).await?;
    }
    migrate(&pool).await?;
    Ok(pool)
}

/// Colonnes ajoutées après la première mise en ligne : ajoutées aux bases existantes.
async fn migrate(pool: &SqlitePool) -> sqlx::Result<()> {
    let cols: Vec<(String,)> = sqlx::query_as("SELECT name FROM pragma_table_info('users')").fetch_all(pool).await?;
    let has = |name: &str| cols.iter().any(|(c,)| c == name);
    // Chaînes fixes uniquement : rien ici ne vient de l'extérieur.
    let added: [(&str, &str); 6] = [
        // « preset:<id> » (image dessinée livrée avec l'appli) ou « img:<empreinte> » (image perso)
        ("avatar", "ALTER TABLE users ADD COLUMN avatar TEXT NOT NULL DEFAULT 'preset:m-orange'"),
        // Double authentification : secret actif, secret en cours d'activation, dernier pas utilisé (anti-rejeu)
        ("totp_secret", "ALTER TABLE users ADD COLUMN totp_secret TEXT"),
        ("totp_pending", "ALTER TABLE users ADD COLUMN totp_pending TEXT"),
        ("totp_last_step", "ALTER TABLE users ADD COLUMN totp_last_step INTEGER NOT NULL DEFAULT 0"),
        // « Vu il y a … » : dernière fois que le compte était visiblement en ligne, et s'il accepte de le montrer
        ("last_seen", "ALTER TABLE users ADD COLUMN last_seen INTEGER NOT NULL DEFAULT 0"),
        ("show_last_seen", "ALTER TABLE users ADD COLUMN show_last_seen INTEGER NOT NULL DEFAULT 1"),
    ];
    for (col, ddl) in added {
        if !has(col) {
            sqlx::query(ddl).execute(pool).await?;
        }
    }
    Ok(())
}

/// Profil public d'un compte, tel que ses contacts le voient.
pub async fn profile(db: &SqlitePool, id: i64) -> sqlx::Result<Option<serde_json::Value>> {
    let row: Option<(String, String, String, String)> =
        sqlx::query_as("SELECT username, display_name, personal_message, avatar FROM users WHERE id = ?")
            .bind(id)
            .fetch_optional(db)
            .await?;
    Ok(row.map(|(username, display_name, personal_message, avatar)| {
        serde_json::json!({
            "username": username,
            "display_name": display_name,
            "personal_message": personal_message,
            "avatar": avatar,
        })
    }))
}

/// (id, identifiant, pseudo, message perso)
pub type UserRow = (i64, String, String, String);

pub async fn user_by_name(db: &SqlitePool, username: &str) -> sqlx::Result<Option<UserRow>> {
    sqlx::query_as("SELECT id, username, display_name, personal_message FROM users WHERE username = ?")
        .bind(username)
        .fetch_optional(db)
        .await
}

pub async fn user_by_id(db: &SqlitePool, id: i64) -> sqlx::Result<Option<UserRow>> {
    sqlx::query_as("SELECT id, username, display_name, personal_message FROM users WHERE id = ?")
        .bind(id)
        .fetch_optional(db)
        .await
}

/// Le lien entre deux comptes, dans un sens ou dans l'autre : (qui a invité, "pending" | "accepted").
pub async fn contact_state(db: &SqlitePool, a: i64, b: i64) -> sqlx::Result<Option<(i64, String)>> {
    sqlx::query_as(
        "SELECT requester_id, status FROM contacts
         WHERE (requester_id = ? AND addressee_id = ?) OR (requester_id = ? AND addressee_id = ?)",
    )
    .bind(a)
    .bind(b)
    .bind(b)
    .bind(a)
    .fetch_optional(db)
    .await
}

/// `blocker` a-t-il bloqué `blocked` ?
/// « Vu il y a … » de `target`, tel que `viewer` a le droit de le voir. Comme WhatsApp : réciproque
/// (qui cache le sien ne voit pas celui des autres), et jamais pour quelqu'un que `target` a bloqué.
pub async fn last_seen_for(db: &SqlitePool, viewer: i64, target: i64) -> sqlx::Result<Option<i64>> {
    let row: Option<(i64, i64, i64)> = sqlx::query_as(
        "SELECT t.last_seen, t.show_last_seen, v.show_last_seen FROM users t, users v WHERE t.id = ? AND v.id = ?",
    )
    .bind(target)
    .bind(viewer)
    .fetch_optional(db)
    .await?;
    let Some((seen, shows, viewer_shows)) = row else { return Ok(None) };
    if seen <= 0 || shows == 0 || viewer_shows == 0 || is_blocked(db, target, viewer).await? {
        return Ok(None);
    }
    Ok(Some(seen))
}

pub async fn set_last_seen(db: &SqlitePool, id: i64) -> sqlx::Result<()> {
    sqlx::query("UPDATE users SET last_seen = ? WHERE id = ?").bind(crate::now()).bind(id).execute(db).await?;
    Ok(())
}

pub async fn is_blocked(db: &SqlitePool, blocker: i64, blocked: i64) -> sqlx::Result<bool> {
    let r: Option<(i64,)> = sqlx::query_as("SELECT 1 FROM blocks WHERE blocker_id = ? AND blocked_id = ?")
        .bind(blocker)
        .bind(blocked)
        .fetch_optional(db)
        .await?;
    Ok(r.is_some())
}

pub async fn are_contacts(db: &SqlitePool, a: i64, b: i64) -> sqlx::Result<bool> {
    Ok(matches!(contact_state(db, a, b).await?, Some((_, s)) if s == "accepted"))
}

/// Les contacts acceptés d'un compte qui ont le droit de suivre son activité (présence, profil,
/// image) : tous, sauf ceux qu'il a bloqués. Tout ce qui part vers « les contacts » passe par ici.
pub async fn contact_ids(db: &SqlitePool, me: i64) -> sqlx::Result<Vec<i64>> {
    let rows: Vec<(i64,)> = sqlx::query_as(
        "SELECT CASE WHEN requester_id = ? THEN addressee_id ELSE requester_id END AS other
         FROM contacts WHERE status = 'accepted' AND (requester_id = ? OR addressee_id = ?)
           AND other NOT IN (SELECT blocked_id FROM blocks WHERE blocker_id = ?)",
    )
    .bind(me)
    .bind(me)
    .bind(me)
    .bind(me)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().map(|r| r.0).collect())
}
