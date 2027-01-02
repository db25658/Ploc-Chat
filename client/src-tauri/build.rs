/// Commandes de l'appli. Déclarées ici, elles sont refusées à toute fenêtre qui n'y a pas droit
/// (voir capabilities/default.json : seule la fenêtre principale). Sans cette liste, Tauri les
/// ouvre à toutes les fenêtres, tuto compris.
const COMMANDS: &[&str] = &[
    "main_size",
    "flash",
    "close_chat_windows",
    "e2e",
    "update_check",
    "update_install",
    "watch_set",
    "watch_clear",
];

fn main() {
    let manifest = tauri_build::AppManifest::new().commands(COMMANDS);
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(manifest)).expect("préparation de Ploc");
}
