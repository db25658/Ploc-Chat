//! Lance le serveur Papote.
//!
//! Réglages (variables d'environnement, toutes facultatives) :
//! - `PAPOTE_ADDR` : adresse d'écoute, par défaut `127.0.0.1:8787` (uniquement ce PC) ;
//! - `PAPOTE_DB`   : base de données, par défaut `sqlite://papote.db` (un fichier à côté du serveur) ;
//! - `PAPOTE_SITE` : dossier du site public (page de présentation + `telecharger/`).
//!   Par défaut `../site` s'il existe (lancement par `cargo run` depuis `server/`), sinon pas de site.

use std::path::PathBuf;

use papote_server::{connect_db, router, spawn_cleanup, with_site, AppState};

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt::init();

    let addr = std::env::var("PAPOTE_ADDR").unwrap_or_else(|_| "127.0.0.1:8787".into());
    let db_url = std::env::var("PAPOTE_DB").unwrap_or_else(|_| "sqlite://papote.db".into());
    let site = match std::env::var_os("PAPOTE_SITE") {
        Some(dir) => Some(PathBuf::from(dir)),
        None => Some(PathBuf::from("../site")).filter(|d| d.join("index.html").is_file()),
    };

    let db = connect_db(&db_url).await.expect("impossible d'ouvrir la base de données");
    let state = AppState::new(db);
    spawn_cleanup(state.clone());

    let mut app = router(state);
    match &site {
        Some(dir) => {
            if !dir.join("index.html").is_file() {
                eprintln!("Attention : {} ne contient pas d'index.html", dir.display());
            }
            app = with_site(app, dir);
        }
        None => println!("Pas de site public (PAPOTE_SITE non défini)"),
    }

    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .unwrap_or_else(|e| panic!("impossible d'écouter sur {addr} : {e}"));
    let site_desc = site.as_deref().map(|d| d.display().to_string()).unwrap_or_else(|| "aucun".into());
    println!("Serveur Papote prêt sur http://{addr}  (base : {db_url}, site : {site_desc})");
    axum::serve(listener, app.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.expect("le serveur s'est arrêté");
}
