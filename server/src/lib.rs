//! Serveur Papote.
//!
//! API HTTP (JSON) pour les comptes et les contacts, et un WebSocket (`/ws`) pour le temps réel :
//! présence (en ligne, occupé…) et relais des messages. Le serveur ne lit jamais le contenu des
//! messages : il transporte un `payload` opaque, qui sera chiffré de bout en bout (MLS) par les clients.
//! Wizz, clins d'œil, « est en train d'écrire »… sont tous dans ce payload : le serveur ne sait même pas
//! de quel type de message il s'agit.

pub mod auth;
pub mod avatar;
pub mod contacts;
mod db;
pub mod error;
pub mod keys;
pub mod totp;
pub mod ws;

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    http::{header, HeaderValue, Method},
    routing::{delete, get, post, put},
    Router,
};
use sqlx::SqlitePool;
use tower_http::{
    cors::{AllowOrigin, CorsLayer},
    services::ServeDir,
    set_header::SetResponseHeaderLayer,
};

pub use db::connect_db;

/// Ce que partagent toutes les requêtes.
#[derive(Clone)]
pub struct AppState {
    pub db: SqlitePool,
    pub hub: Arc<ws::Hub>,
    pub limiter: Arc<Limiter>,
    /// Par adresse IP : inscriptions, et échecs de connexion tous comptes confondus
    pub ip_limiter: Arc<Limiter>,
    /// Rythme des pings vers les applis connectées (raccourci dans les tests)
    pub ping_every: Duration,
}

impl AppState {
    pub fn new(db: SqlitePool) -> Self {
        Self {
            db,
            hub: Arc::new(ws::Hub::default()),
            limiter: Arc::new(Limiter::default()),
            ip_limiter: Arc::new(Limiter::default()),
            ping_every: ws::PING_EVERY,
        }
    }
}

/// L'heure actuelle en secondes (horodatage Unix).
pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Compteur d'événements par clé sur une fenêtre de temps (anti-force brute, anti-inscriptions en masse).
/// Clés : `login:<compte>` (10 échecs / 15 min), `ip-login:<ip>` (50 échecs / 15 min),
/// `ip-signup:<ip>` (5 inscriptions / heure).
#[derive(Default)]
pub struct Limiter {
    attempts: Mutex<HashMap<String, (u32, i64)>>,
}

impl Limiter {
    const WINDOW_SECS: i64 = 15 * 60;

    /// Limite et durée de la fenêtre selon le type de clé
    fn rule(key: &str) -> (u32, i64) {
        if key.starts_with("ip-signup:") {
            (5, 3600)
        } else if key.starts_with("ip-login:") {
            (50, Self::WINDOW_SECS)
        } else {
            (10, Self::WINDOW_SECS)
        }
    }

    pub fn allowed(&self, key: &str) -> bool {
        let (max, window) = Self::rule(key);
        let mut map = self.attempts.lock().unwrap();
        // Ménage : la table ne grossit pas indéfiniment (une entrée par IP vue)
        if map.len() > 50_000 {
            let t = now();
            map.retain(|k, &mut (_, start)| t - start < Self::rule(k).1);
        }
        match map.get(key) {
            Some(&(fails, start)) if now() - start < window => fails < max,
            Some(_) => {
                map.remove(key);
                true
            }
            None => true,
        }
    }

    pub fn fail(&self, key: &str) {
        let mut map = self.attempts.lock().unwrap();
        let t = now();
        let entry = map.entry(key.to_string()).or_insert((0, t));
        if t - entry.1 >= Self::rule(key).1 {
            *entry = (0, t);
        }
        entry.0 += 1;
    }

    pub fn reset(&self, key: &str) {
        self.attempts.lock().unwrap().remove(key);
    }
}

/// Adresse IP du client. Derrière un reverse-proxy du réseau privé (Traefik), c'est la dernière
/// adresse de `X-Forwarded-For` (celle que le proxy a vue) ; sinon l'adresse de la connexion.
/// Un client exposé directement ne peut donc pas choisir son IP en envoyant l'en-tête.
pub struct ClientIp(pub std::net::IpAddr);

impl<S: Send + Sync> axum::extract::FromRequestParts<S> for ClientIp {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut axum::http::request::Parts, _: &S) -> Result<Self, Self::Rejection> {
        use std::net::{IpAddr, Ipv4Addr, SocketAddr};
        let peer = parts
            .extensions
            .get::<axum::extract::ConnectInfo<SocketAddr>>()
            .map(|c| c.0.ip())
            .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
        let trusted = match peer {
            IpAddr::V4(v) => v.is_loopback() || v.is_private(),
            IpAddr::V6(v) => v.is_loopback() || (v.segments()[0] & 0xfe00) == 0xfc00,
        };
        if trusted {
            let forwarded = parts
                .headers
                .get_all("x-forwarded-for")
                .iter()
                .filter_map(|h| h.to_str().ok())
                .flat_map(|h| h.split(','))
                .filter_map(|a| a.trim().parse::<IpAddr>().ok())
                .next_back();
            if let Some(ip) = forwarded {
                return Ok(ClientIp(ip));
            }
        }
        Ok(ClientIp(peer))
    }
}

/// Seule l'appli Ploc (fenêtre Tauri) a le droit d'appeler le serveur depuis une page web.
fn cors() -> CorsLayer {
    CorsLayer::new()
        .allow_origin(AllowOrigin::list(
            ["http://tauri.localhost", "https://tauri.localhost", "tauri://localhost", "http://localhost:1420"].map(HeaderValue::from_static),
        ))
        .allow_methods([Method::GET, Method::POST, Method::PUT, Method::DELETE])
        .allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE])
}

/// Toutes les routes du serveur.
pub fn router(state: AppState) -> Router {
    // Seule l'appli Papote (fenêtre Tauri) a le droit d'appeler l'API depuis une page web.
    let cors = cors();

    Router::new()
        .route("/api/health", get(|| async { "ok" }))
        .route("/api/register", post(auth::register))
        .route("/api/login", post(auth::login))
        .route("/api/logout", post(auth::logout))
        .route("/api/logout_all", post(auth::logout_all))
        .route("/api/2fa", get(totp::status))
        .route("/api/2fa/setup", post(totp::setup))
        .route("/api/2fa/confirm", post(totp::confirm))
        .route("/api/2fa/disable", post(totp::disable))
        .route("/api/recover", post(auth::recover))
        .route("/api/me", get(auth::me).put(auth::update_me).delete(auth::delete_account))
        .route(
            "/api/me/avatar",
            put(avatar::upload).layer(axum::extract::DefaultBodyLimit::max(avatar::MAX_BYTES + 1024)),
        )
        .route("/api/avatar/{username}", get(avatar::get))
        .route("/api/keypackages", get(keys::status).post(keys::upload))
        .route("/api/keypackages/{username}/claim", post(keys::claim))
        .route("/api/contacts", get(contacts::list).post(contacts::request))
        .route("/api/contacts/{username}/accept", post(contacts::accept))
        .route("/api/contacts/{username}", delete(contacts::remove))
        .route("/api/blocks/{username}", post(contacts::block).delete(contacts::unblock))
        .route("/ws", get(ws::ws_handler))
        // Route d'API inconnue : vraie erreur JSON, avec les en-têtes CORS (sinon elle tomberait dans le
        // site public et l'appli croirait le serveur injoignable)
        .route("/api/{*rest}", axum::routing::any(|| async { error::AppError::not_found("Fonction inconnue de ce serveur.") }))
        .layer(cors)
        .with_state(state)
}

/// Ajoute le site web public (page de présentation + fichiers à télécharger) : toute adresse qui
/// n'est pas une route de l'API est cherchée dans le dossier `dir` (`/` donne `index.html`).
/// Pas de listing de dossier ; chemins en `..` refusés par `ServeDir`.
/// Le site est statique : CSP stricte (aucun script externe, aucune requête sortante).
pub fn with_site(app: Router, dir: impl AsRef<std::path::Path>) -> Router {
    let site = tower::ServiceBuilder::new()
        .layer(SetResponseHeaderLayer::overriding(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(
                "default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; \
                 script-src 'self' 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'; \
                 base-uri 'none'; form-action 'none'",
            ),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ))
        // Toujours revérifier auprès du serveur : un .exe mis à jour n'est jamais resservi depuis un vieux cache
        .layer(SetResponseHeaderLayer::overriding(header::CACHE_CONTROL, HeaderValue::from_static("no-cache")))
        .layer(SetResponseHeaderLayer::overriding(
            header::REFERRER_POLICY,
            HeaderValue::from_static("no-referrer"),
        ))
        // l'appli lit telecharger/version.json (nouvelle version disponible ?) : mêmes origines que l'API
        .layer(cors())
        .service(ServeDir::new(dir).append_index_html_on_directories(true));
    app.fallback_service(site)
}

/// Ménage toutes les heures : messages non livrés depuis 30 jours, sessions expirées.
pub fn spawn_cleanup(state: AppState) {
    tokio::spawn(async move {
        let mut every_hour = tokio::time::interval(Duration::from_secs(3600));
        loop {
            every_hour.tick().await;
            state.hub.forget_recent().await;
            let cutoff = now() - 30 * 24 * 3600;
            if let Err(e) = sqlx::query("DELETE FROM pending_messages WHERE sent_at < ?").bind(cutoff).execute(&state.db).await {
                tracing::error!("ménage des messages : {e}");
            }
            if let Err(e) = sqlx::query("DELETE FROM sessions WHERE expires_at < ?").bind(now()).execute(&state.db).await {
                tracing::error!("ménage des sessions : {e}");
            }
        }
    });
}
