// En version finale (release), pas de fenêtre de console noire à côté de l'appli
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    papote_lib::run()
}
