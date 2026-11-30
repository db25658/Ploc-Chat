//! Banc de test uniquement (jamais livré) : expose la vraie bibliothèque de chiffrement en HTTP local,
//! pour piloter l'interface dans un navigateur de test exactement comme dans l'appli.
//!   POST http://127.0.0.1:9797/<instance>/<commande>  (corps : arguments JSON)
//! Chaque <instance> est un « appareil » indépendant, avec son propre dossier de clés.

use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
};

fn main() {
    let dir = std::env::args().nth(1).expect("usage : bridge <dossier>");
    let listener = TcpListener::bind("127.0.0.1:9797").expect("port 9797");
    let mut devices: HashMap<String, papote_e2e::E2e> = HashMap::new();
    println!("pont prêt");
    for stream in listener.incoming() {
        let Ok(mut s) = stream else { continue };
        let mut r = BufReader::new(s.try_clone().unwrap());
        let mut line = String::new();
        if r.read_line(&mut line).is_err() { continue }
        let mut parts = line.split_whitespace();
        let (method, path) = (parts.next().unwrap_or(""), parts.next().unwrap_or("").to_string());
        let mut len = 0usize;
        loop {
            let mut h = String::new();
            if r.read_line(&mut h).is_err() || h == "\r\n" || h.is_empty() { break }
            if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") { len = v.trim().parse().unwrap_or(0) }
        }
        let mut body = vec![0u8; len];
        let _ = r.read_exact(&mut body);
        let (code, out) = if method == "OPTIONS" {
            ("204 No Content", String::new())
        } else {
            let seg: Vec<&str> = path.trim_matches('/').split('/').collect();
            let (inst, cmd) = (seg.first().copied().unwrap_or(""), seg.get(1).copied().unwrap_or(""));
            let args: serde_json::Value = serde_json::from_slice(&body).unwrap_or(serde_json::json!({}));
            let e = devices.entry(inst.to_string()).or_insert_with(|| papote_e2e::E2e::new(format!("{dir}/{inst}")));
            match e.call(cmd, &args) {
                Ok(v) => ("200 OK", serde_json::json!({ "ok": v }).to_string()),
                Err(m) => ("200 OK", serde_json::json!({ "err": m }).to_string()),
            }
        };
        let _ = write!(s, "HTTP/1.1 {code}\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Headers: content-type\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}", out.len());
    }
}
