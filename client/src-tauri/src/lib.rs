//! Le cœur de l'appli Papote côté Rust.
//! Pour l'instant il ouvre la fenêtre qui affiche l'interface (dossier `src/`).
//! C'est ici qu'on ajoutera plus tard : le chiffrement, les vraies fenêtres de conversation
//! détachables, les notifications Windows…
//!
//! Mode portable : si le nom de l'exécutable contient « portable » (ex. `Ploc-portable.exe`),
//! ou si un dossier `PlocData` (ou l'ancien `PapoteData`) existe à côté de lui, toutes les données de l'interface
//! (réglages, session, cache WebView2) vont dans ce dossier `PlocData` au lieu du profil Windows.
//! Rien n'est écrit ailleurs (hormis ce que WebView2 lui-même pourrait garder).

//! Android : même interface et même chiffrement ; tout ce qui touche aux fenêtres Windows (conversations
//! détachées, clignotement, mode portable, mises à jour par installeur) n'existe que sur PC (`cfg(desktop)`).

use std::sync::{Arc, Mutex};

use tauri::{Manager, WebviewWindowBuilder};
#[cfg(desktop)]
use std::path::PathBuf;
#[cfg(desktop)]
use std::sync::atomic::{AtomicU32, Ordering};
#[cfg(desktop)]
use tauri::{webview::NewWindowResponse, LogicalSize, UserAttentionType, WebviewUrl, WindowEvent};

#[cfg(desktop)]
const PORTABLE_DIR: &str = "PlocData";
/// Ancien nom (Papote ≤ 0.3) : renommé en `PlocData` au premier lancement.
#[cfg(desktop)]
const OLD_PORTABLE_DIR: &str = "PapoteData";

/// Dossier de données portable, ou `None` pour le mode installé (profil Windows).
#[cfg(desktop)]
fn portable_data_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let parent = exe.parent()?;
    let mut dir = parent.join(PORTABLE_DIR);
    let old = parent.join(OLD_PORTABLE_DIR);
    if !dir.exists() && old.is_dir() && std::fs::rename(&old, &dir).is_err() {
        dir = old; // renommage impossible (dossier verrouillé…) : on garde l'ancien
    }
    let named_portable = exe
        .file_stem()
        .map(|s| s.to_string_lossy().to_lowercase().contains("portable"))
        .unwrap_or(false);
    if !(named_portable || dir.is_dir()) {
        return None;
    }
    // Dossier non inscriptible (ex. Program Files) : on retombe sur le mode installé plutôt que planter.
    match std::fs::create_dir_all(&dir) {
        Ok(()) => Some(dir),
        Err(e) => {
            eprintln!("Mode portable impossible ({}) : {e}", dir.display());
            None
        }
    }
}

/// Taille de la fenêtre principale : étroite quand les conversations sont détachées, large sinon.
#[cfg(desktop)]
#[tauri::command]
fn main_size(app: tauri::AppHandle, width: f64, height: f64) {
    if let Some(w) = app.get_webview_window("main") {
        if !w.is_maximized().unwrap_or(false) {
            let _ = w.set_size(LogicalSize::new(width.clamp(300.0, 4000.0), height.clamp(300.0, 4000.0)));
        }
    }
}

/// Fait clignoter dans la barre des tâches la fenêtre de conversation (chat = true) ou la principale.
#[cfg(desktop)]
#[tauri::command]
fn flash(app: tauri::AppHandle, chat: bool) {
    for (label, w) in app.webview_windows() {
        if label.starts_with("chat-") == chat && !w.is_focused().unwrap_or(true) {
            let _ = w.request_user_attention(Some(UserAttentionType::Informational));
        }
    }
}

/// Ferme pour de bon les fenêtres de conversation, une fois que l'interface a récupéré leur contenu.
#[cfg(desktop)]
#[tauri::command]
fn close_chat_windows(app: tauri::AppHandle) {
    for (label, w) in app.webview_windows() {
        if label.starts_with("chat-") {
            let _ = w.destroy();
        }
    }
}

/// Le chiffrement de bout en bout : une seule instance, protégée par un verrou (les opérations MLS
/// d'un même compte doivent se suivre, jamais se croiser).
struct E2eState(Arc<Mutex<papote_e2e::E2e>>);

#[tauri::command]
async fn e2e(state: tauri::State<'_, E2eState>, cmd: String, args: serde_json::Value) -> Result<serde_json::Value, String> {
    let inner = state.0.clone();
    // calcul cryptographique hors du fil de l'interface
    tauri::async_runtime::spawn_blocking(move || {
        let mut e = inner.lock().map_err(|_| "chiffrement indisponible".to_string())?;
        e.call(&cmd, &args)
    })
    .await
    .map_err(|e| e.to_string())?
}

// ---------- mises à jour automatiques ----------
// Le module n'existe que dans les versions compilées par GitHub (la clé publique de signature y est
// injectée dans tauri.conf.json). Chaque mise à jour est vérifiée avec cette clé AVANT d'être
// installée, version comprise (requireSignedVersion) : un serveur piraté ne peut ni pousser un faux
// Papote, ni faire revenir à une vieille version.

#[cfg(desktop)]
struct PendingUpdate(Mutex<Option<tauri_plugin_updater::Update>>);

#[cfg(desktop)]
#[tauri::command]
async fn update_check(app: tauri::AppHandle) -> Result<Option<serde_json::Value>, String> {
    use tauri_plugin_updater::UpdaterExt;
    let Some(state) = app.try_state::<PendingUpdate>() else { return Ok(None) }; // version sans mises à jour
    let mut builder = app.updater_builder();
    if portable_data_dir().is_some() {
        // la version portable a sa propre entrée dans latest.json (un .exe à remplacer, pas un installeur)
        builder = builder.target("windows-x86_64-portable");
    }
    let update = builder.build().map_err(|e| e.to_string())?.check().await.map_err(|e| e.to_string())?;
    let info = update.as_ref().map(|u| serde_json::json!({ "version": u.version, "notes": u.body }));
    *state.0.lock().map_err(|_| "verrou")? = update;
    Ok(info)
}

#[cfg(desktop)]
#[tauri::command]
async fn update_install(app: tauri::AppHandle) -> Result<(), String> {
    let state = app.try_state::<PendingUpdate>().ok_or("mises à jour indisponibles")?;
    let update = state.0.lock().map_err(|_| "verrou")?.take().ok_or("aucune mise à jour en attente")?;
    if portable_data_dir().is_some() {
        // download() vérifie la signature avant de rendre les octets
        let bytes = update.download(|_, _| {}, || {}).await.map_err(|e| e.to_string())?;
        replace_portable(&bytes).map_err(|e| format!("remplacement de l'exe : {e}"))?;
        app.exit(0);
    } else {
        update.download_and_install(|_, _| {}, || {}).await.map_err(|e| e.to_string())?;
        app.restart();
    }
    Ok(())
}

/// Version portable : l'exe en cours ne peut pas être écrasé, mais il peut être renommé. On le met de
/// côté, on écrit le nouveau à sa place, on le lance, et l'ancien est supprimé au démarrage suivant.
#[cfg(desktop)]
fn replace_portable(bytes: &[u8]) -> std::io::Result<()> {
    let exe = std::env::current_exe()?;
    let old = exe.with_extension("old");
    let tmp = exe.with_extension("new");
    std::fs::write(&tmp, bytes)?;
    let _ = std::fs::remove_file(&old);
    std::fs::rename(&exe, &old)?;
    if let Err(e) = std::fs::rename(&tmp, &exe) {
        let _ = std::fs::rename(&old, &exe); // on remet l'ancien
        return Err(e);
    }
    std::process::Command::new(&exe).spawn()?;
    Ok(())
}

#[cfg(desktop)]
fn cleanup_old_portable() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::fs::remove_file(exe.with_extension("old"));
        let _ = std::fs::remove_file(exe.with_extension("new"));
    }
}

#[cfg(desktop)]
static CHAT_WINDOWS: AtomicU32 = AtomicU32::new(0);

// Sur Android : mêmes commandes, sans effet (pas de fenêtres à redimensionner ni d'installeur).
#[cfg(mobile)]
#[tauri::command]
fn main_size(width: f64, height: f64) {
    let _ = (width, height);
}
#[cfg(mobile)]
#[tauri::command]
fn flash(chat: bool) {
    let _ = chat;
}
#[cfg(mobile)]
#[tauri::command]
fn close_chat_windows() {}
#[cfg(mobile)]
#[tauri::command]
async fn update_check() -> Result<Option<serde_json::Value>, String> {
    Ok(None)
}
/// Adresse fixe de la dernière APK (Release GitHub du projet, signée et listée dans SHA256SUMS)
#[cfg(mobile)]
const APK_URL: &str = "https://github.com/db25658/Ploc-Chat/releases/latest/download/Ploc-android.apk";

/// Android : ouvre le téléchargement de la nouvelle APK dans le navigateur ; Android l'installe
/// par-dessus (même signature : données gardées). Aucune autre adresse ne peut être ouverte.
#[cfg(mobile)]
#[tauri::command]
async fn update_install(app: tauri::AppHandle) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    app.opener().open_url(APK_URL, None::<&str>).map_err(|e| e.to_string())
}

/// Android : le service « Ploc reste connecté » (code Kotlin, client/android/) lit ici l'adresse du serveur
/// et la session, pour ouvrir un veilleur quand l'appli est fermée. Fichier privé de l'appli.
fn watch_file(app: &tauri::AppHandle) -> Result<std::path::PathBuf, String> {
    Ok(app.path().app_data_dir().map_err(|e| e.to_string())?.join("watch.json"))
}

#[tauri::command]
fn watch_set(app: tauri::AppHandle, server: String, token: String) -> Result<(), String> {
    if !cfg!(mobile) {
        return Ok(()); // sur PC, rien à faire
    }
    // seulement le serveur en HTTPS (ou local) et un jeton de forme attendue
    let ok_server = server.starts_with("https://") || server.starts_with("http://127.0.0.1") || server.starts_with("http://localhost");
    if !ok_server || token.len() > 200 || !token.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c)) {
        return Err("paramètres invalides".into());
    }
    let path = watch_file(&app)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, serde_json::json!({ "server": server, "token": token }).to_string()).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())
}

#[tauri::command]
fn watch_clear(app: tauri::AppHandle) -> Result<(), String> {
    if !cfg!(mobile) {
        return Ok(());
    }
    match std::fs::remove_file(watch_file(&app)?) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    #[cfg(desktop)]
    desktop_run();
    #[cfg(mobile)]
    mobile_run();
}

#[cfg(mobile)]
fn mobile_run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            // Clés de chiffrement : dans le dossier privé de l'appli (inaccessible aux autres applis)
            let e2e_dir = app.path().app_data_dir()?.join("e2e");
            app.manage(E2eState(Arc::new(Mutex::new(papote_e2e::E2e::new(e2e_dir)))));
            let conf = app
                .config()
                .app
                .windows
                .iter()
                .find(|w| w.label == "main")
                .cloned()
                .expect("fenêtre « main » absente de tauri.conf.json");
            WebviewWindowBuilder::from_config(app.handle(), &conf)?.build()?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![main_size, flash, close_chat_windows, e2e, update_check, update_install, watch_set, watch_clear])
        .run(tauri::generate_context!())
        .expect("erreur au lancement de Ploc");
}

#[cfg(desktop)]
fn desktop_run() {
    cleanup_old_portable();
    let context = tauri::generate_context!();
    let with_updates = context.config().plugins.0.contains_key("updater");
    let mut builder = tauri::Builder::default();
    if with_updates {
        builder = builder.plugin(tauri_plugin_updater::Builder::new().build()).manage(PendingUpdate(Mutex::new(None)));
    }
    builder
        .setup(|app| {
            // La fenêtre est décrite dans tauri.conf.json (create: false) et créée ici,
            // pour pouvoir choisir où WebView2 range ses données.
            let conf = app
                .config()
                .app
                .windows
                .iter()
                .find(|w| w.label == "main")
                .cloned()
                .expect("fenêtre « main » absente de tauri.conf.json");
            let handle = app.handle().clone();
            let portable = portable_data_dir();
            // Clés de chiffrement : à côté de l'exe en mode portable, sinon dans le profil Windows
            let e2e_dir = match &portable {
                Some(d) => d.join("e2e"),
                None => app.path().app_local_data_dir()?.join("e2e"),
            };
            app.manage(E2eState(Arc::new(Mutex::new(papote_e2e::E2e::new(e2e_dir)))));
            let mut win = WebviewWindowBuilder::from_config(app.handle(), &conf)?
                // window.open('') de l'interface : vraie fenêtre Windows pour une conversation détachée.
                // Elle partage l'environnement WebView2 (et donc le dossier de données) de la principale.
                // Toute autre adresse est refusée : l'appli n'ouvre jamais de page web.
                .on_new_window(move |url, features| {
                    // Le tuto : une page de l'appli elle-même, ouverte sans aucun droit (aucune capacité
                    // Tauri ne lui est donnée : ni chiffrement, ni compte). Une seule fenêtre à la fois.
                    let app_page = matches!(
                        (url.scheme(), url.host_str()),
                        ("http" | "https", Some("tauri.localhost")) | ("tauri", Some("localhost"))
                    );
                    if app_page && url.path() == "/tuto.html" {
                        if let Some(w) = handle.get_webview_window("tuto") {
                            let _ = w.set_focus();
                            return NewWindowResponse::Deny;
                        }
                        let built = WebviewWindowBuilder::new(&handle, "tuto", WebviewUrl::App("tuto.html".into()))
                            .window_features(features)
                            .title("Tuto Ploc")
                            .min_inner_size(420.0, 360.0)
                            .build();
                        return match built {
                            Ok(window) => NewWindowResponse::Create { window },
                            Err(_) => NewWindowResponse::Deny,
                        };
                    }
                    if url.as_str() != "about:blank" {
                        return NewWindowResponse::Deny;
                    }
                    // Une seule fenêtre de conversation à la fois : l'interface a déjà repris le contenu d'une
                    // éventuelle ancienne, il n'en reste que le cadre. (Hors de ce rappel : il bloque WebView2.)
                    let old: Vec<_> = handle.webview_windows().into_iter().filter(|(l, _)| l.starts_with("chat-")).map(|(_, w)| w).collect();
                    tauri::async_runtime::spawn(async move {
                        for w in old {
                            let _ = w.destroy();
                        }
                    });
                    let n = CHAT_WINDOWS.fetch_add(1, Ordering::Relaxed);
                    let built = WebviewWindowBuilder::new(
                        &handle,
                        format!("chat-{n}"),
                        WebviewUrl::External("about:blank".parse().expect("adresse valide")),
                    )
                    .window_features(features)
                    .title("Conversation")
                    .min_inner_size(360.0, 320.0)
                    .on_document_title_changed(|w, title| {
                        let _ = w.set_title(&title);
                    })
                    .build();
                    match built {
                        Ok(window) => NewWindowResponse::Create { window },
                        Err(e) => {
                            eprintln!("fenêtre de conversation impossible : {e}");
                            NewWindowResponse::Deny
                        }
                    }
                });
            if let Some(dir) = portable {
                win = win.data_directory(dir);
            }
            win.build()?;
            Ok(())
        })
        // Fermer la fenêtre principale quitte Papote (et ferme les conversations détachées).
        .on_window_event(|w, e| {
            let WindowEvent::CloseRequested { api, .. } = e else { return };
            if w.label() == "main" {
                w.app_handle().exit(0);
            } else if w.label().starts_with("chat-") {
                // Croix d'une conversation détachée : l'interface récupère d'abord son contenu
                // (sinon il disparaîtrait avec la fenêtre), puis demande sa fermeture.
                if let Some(main) = w.app_handle().get_webview_window("main") {
                    api.prevent_close();
                    if main.eval("window.__papoteCloseChat && window.__papoteCloseChat()").is_err() {
                        let _ = w.destroy();
                    }
                }
            }
        })
        .invoke_handler(tauri::generate_handler![main_size, flash, close_chat_windows, e2e, update_check, update_install, watch_set, watch_clear])
        .run(context)
        .expect("erreur au lancement de Ploc");
}
