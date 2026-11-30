//! Deux (ou trois) appareils qui se parlent sans serveur : on fait circuler les octets à la main.

use super::*;

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("papote-e2e-{tag}-{}-{}", std::process::id(), now_nanos()));
        std::fs::create_dir_all(&p).unwrap();
        Tmp(p)
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn kp(d: &Device) -> Vec<u8> {
    d.key_packages(1, false).unwrap().0.remove(0)
}

#[test]
fn conversation_complete_et_persistance() {
    let t = Tmp::new("conv");
    let mut alice = Device::open(&t.0.join("a"), "alice").unwrap();
    let mut bob = Device::open(&t.0.join("b"), "bob").unwrap();
    assert!(alice.fresh && bob.fresh);

    // Alice ouvre la session avec un KeyPackage de Bob, Bob rejoint avec le Welcome
    let (welcome, changed) = alice.start_session("bob", &kp(&bob)).unwrap();
    assert!(!changed);
    assert_eq!(bob.receive("alice", "w", &welcome).unwrap(), Received::Joined { key_changed: false });

    // Dans les deux sens, plusieurs messages, dont un dans le désordre
    let m1 = alice.encrypt("bob", b"salut").unwrap();
    let m2 = alice.encrypt("bob", b"ca va ?").unwrap();
    assert!(!m1.windows(5).any(|w| w == b"salut"), "le texte ne doit pas apparaître en clair");
    assert_eq!(bob.receive("alice", "m", &m2).unwrap(), Received::Message(b"ca va ?".to_vec()));
    assert_eq!(bob.receive("alice", "m", &m1).unwrap(), Received::Message(b"salut".to_vec()));
    let r = bob.encrypt("alice", b"tranquille").unwrap();
    assert_eq!(alice.receive("bob", "m", &r).unwrap(), Received::Message(b"tranquille".to_vec()));

    // Rejouer un message : refusé
    assert_eq!(bob.receive("alice", "m", &m1).unwrap(), Received::Unreadable);

    // Fermeture et réouverture des deux appareils : tout est resté sur le disque
    let (fa, fb) = (alice.fingerprint(), bob.fingerprint());
    drop(alice);
    drop(bob);
    let mut alice = Device::open(&t.0.join("a"), "alice").unwrap();
    let mut bob = Device::open(&t.0.join("b"), "bob").unwrap();
    assert!(!alice.fresh && !bob.fresh);
    assert_eq!((alice.fingerprint(), bob.fingerprint()), (fa, fb));
    let m3 = alice.encrypt("bob", b"apres redemarrage").unwrap();
    assert_eq!(bob.receive("alice", "m", &m3).unwrap(), Received::Message(b"apres redemarrage".to_vec()));

    // Empreintes épinglées des deux côtés, identiques à celles de l'autre
    assert_eq!(bob.peer_fingerprint("alice").unwrap(), Some(alice.fingerprint()));
    assert_eq!(alice.peer_fingerprint("bob").unwrap(), Some(bob.fingerprint()));
}

#[test]
fn creation_simultanee_aucun_message_perdu() {
    let t = Tmp::new("simul");
    let mut alice = Device::open(&t.0.join("a"), "alice").unwrap();
    let mut bob = Device::open(&t.0.join("b"), "bob").unwrap();
    // Les deux ouvrent une session en même temps, chacun avec le KeyPackage de l'autre
    let (wa, _) = alice.start_session("bob", &kp(&bob)).unwrap();
    let (wb, _) = bob.start_session("alice", &kp(&alice)).unwrap();
    let ma = alice.encrypt("bob", b"de alice").unwrap();
    let mb = bob.encrypt("alice", b"de bob").unwrap();
    assert!(matches!(bob.receive("alice", "w", &wa).unwrap(), Received::Joined { .. }));
    assert!(matches!(alice.receive("bob", "w", &wb).unwrap(), Received::Joined { .. }));
    assert_eq!(bob.receive("alice", "m", &ma).unwrap(), Received::Message(b"de alice".to_vec()));
    assert_eq!(alice.receive("bob", "m", &mb).unwrap(), Received::Message(b"de bob".to_vec()));
    // Ensuite les deux envoient dans le même groupe (celui créé par « alice », le plus petit)
    assert_eq!(alice.send_group("bob").unwrap(), bob.send_group("alice").unwrap());
    let x = bob.encrypt("alice", b"suite").unwrap();
    assert_eq!(alice.receive("bob", "m", &x).unwrap(), Received::Message(b"suite".to_vec()));
}

#[test]
fn usurpation_et_mauvais_destinataire_refuses() {
    let t = Tmp::new("spoof");
    let mut alice = Device::open(&t.0.join("a"), "alice").unwrap();
    let bob = Device::open(&t.0.join("b"), "bob").unwrap();
    let mut eve = Device::open(&t.0.join("e"), "eve").unwrap();
    // Le serveur (malveillant) donne à Alice le KeyPackage d'Eve en prétendant que c'est Bob
    assert!(alice.start_session("bob", &kp(&eve)).is_err());
    // Eve crée un groupe avec Alice et le fait passer pour un message de Bob
    let (w, _) = eve.start_session("alice", &kp(&alice)).unwrap();
    assert!(alice.receive("bob", "w", &w).is_err());
    // Le KeyPackage d'Alice utilisé par ce faux Welcome est consommé : il ne resservira pas
    assert_eq!(alice.receive("eve", "w", &w).unwrap(), Received::UnknownSession { group: None });
    // Un vrai groupe Alice–Eve ; puis un message d'Eve présenté comme venant de Bob : refusé
    let (w, _) = eve.start_session("alice", &kp(&alice)).unwrap();
    assert!(matches!(alice.receive("eve", "w", &w).unwrap(), Received::Joined { .. }));
    let m = eve.encrypt("alice", b"je suis bob").unwrap();
    assert!(alice.receive("bob", "m", &m).is_err());
    let _ = bob;
}

#[test]
fn nouvel_appareil_cle_changee_et_resync() {
    let t = Tmp::new("resync");
    let mut alice = Device::open(&t.0.join("a"), "alice").unwrap();
    let mut bob = Device::open(&t.0.join("b1"), "bob").unwrap();
    let (w, _) = alice.start_session("bob", &kp(&bob)).unwrap();
    bob.receive("alice", "w", &w).unwrap();

    // Bob passe sur un nouvel appareil : l'ancien groupe lui est inconnu
    let mut bob2 = Device::open(&t.0.join("b2"), "bob").unwrap();
    let old = alice.encrypt("bob", b"perdu").unwrap();
    let Received::UnknownSession { group: Some(_g) } = bob2.receive("alice", "m", &old).unwrap() else { panic!("groupe attendu") };
    // Resync : Alice oublie la session et veut en recréer une. La clé de Bob a changé : tout est
    // bloqué (rien n'est chiffré pour la nouvelle clé) tant qu'Alice ne l'a pas approuvée.
    alice.reset("bob").unwrap();
    assert!(!alice.has_session("bob").unwrap());
    let ancienne = alice.peer_fingerprint("bob").unwrap();
    let r = alice.start_session("bob", &kp(&bob2));
    assert!(matches!(r, Err(Error::Msg(ref m)) if m == KEY_CHANGED), "clé changée : session refusée");
    assert!(alice.encrypt("bob", b"x").is_err());
    assert_eq!(alice.peer_fingerprint("bob").unwrap(), ancienne, "l'ancienne empreinte est conservée");
    assert_eq!(alice.peer_status("bob").unwrap()["pending"], json!(bob2.fingerprint()));
    // Alice vérifie et approuve : la conversation repart avec la nouvelle clé
    assert_eq!(alice.approve_key("bob").unwrap(), Some(bob2.fingerprint()));
    let (w2, _) = alice.start_session("bob", &kp(&bob2)).unwrap();
    bob2.receive("alice", "w", &w2).unwrap();
    let m = alice.encrypt("bob", b"de nouveau").unwrap();
    assert_eq!(bob2.receive("alice", "m", &m).unwrap(), Received::Message(b"de nouveau".to_vec()));
}

#[test]
fn api_json_et_chemins() {
    let t = Tmp::new("api");
    let mut a = E2e::new(t.0.join("a"));
    let mut b = E2e::new(t.0.join("b"));
    a.call("open", &json!({"username": "alice"})).unwrap();
    b.call("open", &json!({"username": "bob"})).unwrap();
    let kps = b.call("key_packages", &json!({"count": 3, "last_resort": true})).unwrap();
    assert_eq!(kps["key_packages"].as_array().unwrap().len(), 3);
    assert!(kps["last_resort"].is_string());
    let s = a.call("start", &json!({"peer": "bob", "key_package": kps["last_resort"]})).unwrap();
    assert_eq!(b.call("receive", &json!({"peer": "alice", "t": "w", "data": s["welcome"]})).unwrap()["kind"], "joined");
    let m = a.call("encrypt", &json!({"peer": "bob", "plaintext": "{\"kind\":\"text\",\"text\":\"é ✓\"}"})).unwrap();
    let r = b.call("receive", &json!({"peer": "alice", "t": "m", "data": m["data"]})).unwrap();
    assert_eq!(r["plaintext"], "{\"kind\":\"text\",\"text\":\"é ✓\"}");
    // Pas de chemin dans un identifiant
    for bad in ["../x", "a/b", "..", "AB", "a\\b"] {
        assert!(a.call("open", &json!({"username": bad})).is_err(), "{bad}");
        assert!(a.call("wipe", &json!({"username": bad})).is_err(), "{bad}");
    }
    // Suppression du compte : le fichier de clés disparaît
    a.call("wipe", &json!({"username": "alice"})).unwrap();
    assert!(!t.0.join("a").join("alice.e2e.sqlite").exists());
    assert!(a.call("encrypt", &json!({"peer": "bob", "plaintext": "x"})).is_err());
}

#[test]
fn resync_cible_le_seul_groupe_illisible() {
    // Alice et Bob ont chacun créé une session (création simultanée) : deux groupes. Bob a perdu sa copie
    // du groupe d'Alice (le prioritaire).
    let t = Tmp::new("cible");
    let mut alice = Device::open(&t.0.join("a"), "alice").unwrap();
    let mut bob = Device::open(&t.0.join("b"), "bob").unwrap();
    let (wa, _) = alice.start_session("bob", &kp(&bob)).unwrap();
    let (wb, _) = bob.start_session("alice", &kp(&alice)).unwrap();
    bob.receive("alice", "w", &wa).unwrap();
    alice.receive("bob", "w", &wb).unwrap();
    let ga = alice.send_group("bob").unwrap().unwrap();
    bob.reset_group("alice", ga.as_slice()).unwrap();
    // Alice envoie dans ce groupe : illisible pour Bob, qui le lui désigne
    let m = alice.encrypt("bob", b"perdu").unwrap();
    let Received::UnknownSession { group: Some(g) } = bob.receive("alice", "m", &m).unwrap() else { panic!() };
    // Alice oublie CE groupe seulement : elle bascule aussitôt sur celui de Bob, sans nouveau KeyPackage
    alice.reset_group("bob", &g).unwrap();
    assert!(alice.has_session("bob").unwrap());
    let m = alice.encrypt("bob", b"ok").unwrap();
    assert_eq!(bob.receive("alice", "m", &m).unwrap(), Received::Message(b"ok".to_vec()));
    // Un groupe d'une autre conversation n'est jamais effacé par ce biais
    let mut carol = Device::open(&t.0.join("c"), "carol").unwrap();
    let (wc, _) = alice.start_session("carol", &kp(&carol)).unwrap();
    carol.receive("alice", "w", &wc).unwrap();
    let gc = alice.send_group("carol").unwrap().unwrap();
    alice.reset_group("bob", gc.as_slice()).unwrap();
    assert!(alice.has_session("carol").unwrap());
}

#[test]
fn nouvelle_empreinte_force_de_nouvelles_sessions() {
    let t = Tmp::new("rotate");
    let mut alice = Device::open(&t.0.join("a"), "alice").unwrap();
    let mut bob = Device::open(&t.0.join("b"), "bob").unwrap();
    let (w, _) = alice.start_session("bob", &kp(&bob)).unwrap();
    bob.receive("alice", "w", &w).unwrap();
    let avant = alice.fingerprint();
    assert_eq!(alice.rotate_identity().unwrap(), vec!["bob".to_string()]);
    assert_ne!(alice.fingerprint(), avant);
    assert!(!alice.has_session("bob").unwrap());
    // Persistant après redémarrage
    let fp = alice.fingerprint();
    drop(alice);
    let mut alice = Device::open(&t.0.join("a"), "alice").unwrap();
    assert_eq!(alice.fingerprint(), fp);
    // Nouvelle session : Bob voit le changement de clé et refuse le groupe tant qu'il n'a pas approuvé
    bob.reset("alice").unwrap();
    let (w, _) = alice.start_session("bob", &kp(&bob)).unwrap();
    assert_eq!(bob.receive("alice", "w", &w).unwrap(), Received::KeyChanged);
    assert_eq!(bob.peer_fingerprint("alice").unwrap(), Some(avant), "ancienne clé conservée");
    assert!(bob.encrypt("alice", b"x").is_err(), "envoi bloqué");
    // Bob approuve ; Alice relance une session (son Welcome précédent a été refusé)
    assert_eq!(bob.approve_key("alice").unwrap(), Some(alice.fingerprint()));
    alice.reset("bob").unwrap();
    let (w, _) = alice.start_session("bob", &kp(&bob)).unwrap();
    assert_eq!(bob.receive("alice", "w", &w).unwrap(), Received::Joined { key_changed: false });
    let m = alice.encrypt("bob", b"nouvelle cle").unwrap();
    assert_eq!(bob.receive("alice", "m", &m).unwrap(), Received::Message(b"nouvelle cle".to_vec()));
    assert_eq!(bob.peer_fingerprint("alice").unwrap(), Some(alice.fingerprint()));
}

#[test]
fn notes_a_soi_meme_persistantes() {
    let t = Tmp::new("notes");
    let mut e = E2e::new(t.0.join("a"));
    e.call("open", &json!({"username": "alice"})).unwrap();
    e.call("notes_add", &json!({"text": "acheter du pain", "font": {"color": "#000080"}})).unwrap();
    e.call("notes_add", &json!({"text": "rappeler mamie ✓"})).unwrap();
    assert!(e.call("notes_add", &json!({"text": "   "})).is_err());
    drop(e);
    let mut e = E2e::new(t.0.join("a"));
    e.call("open", &json!({"username": "alice"})).unwrap();
    let l = e.call("notes_list", &json!({})).unwrap();
    assert_eq!(l.as_array().unwrap().len(), 2);
    assert_eq!((l[0]["text"].as_str(), l[0]["font"]["color"].as_str()), (Some("acheter du pain"), Some("#000080")));
    assert_eq!(l[1]["text"], "rappeler mamie ✓");
    e.call("notes_clear", &json!({})).unwrap();
    assert_eq!(e.call("notes_list", &json!({})).unwrap().as_array().unwrap().len(), 0);
}

/// Audit F02 : une nouvelle clé ne passe jamais sans approbation explicite ; refus possible.
#[test]
fn cle_changee_bloquee_jusqu_a_approbation() {
    let t = Tmp::new("f02");
    let mut alice = Device::open(&t.0.join("a"), "alice").unwrap();
    let bob = Device::open(&t.0.join("b"), "bob").unwrap();
    let (w, _) = alice.start_session("bob", &kp(&bob)).unwrap();
    let _ = w;
    let fp = bob.fingerprint();
    // Un « Bob » présentant une autre clé (serveur menteur, ou réinstallation)
    let faux = Device::open(&t.0.join("x"), "bob").unwrap();
    assert!(alice.check_key_package("bob", &kp(&faux)).unwrap(), "changement détecté");
    assert!(alice.encrypt("bob", b"secret").is_err(), "aucun message chiffré pendant l'attente");
    let st = alice.peer_status("bob").unwrap();
    assert_eq!((st["peer"].clone(), st["pending"].clone(), st["verified"].clone()), (json!(fp), json!(faux.fingerprint()), json!(false)));
    // Refus : on garde l'ancienne clé, et l'envoi reprend sur la session existante
    alice.reject_key("bob").unwrap();
    assert!(alice.encrypt("bob", b"ok").is_ok());
    assert_eq!(alice.peer_fingerprint("bob").unwrap(), Some(fp.clone()));
    // Vérifié de vive voix
    alice.set_verified("bob", true).unwrap();
    assert_eq!(alice.peer_status("bob").unwrap()["verified"], json!(true));
    // Nouveau changement puis approbation : la vérification tombe (nouvelle clé jamais comparée)
    assert!(alice.check_key_package("bob", &kp(&faux)).unwrap());
    alice.approve_key("bob").unwrap();
    let st = alice.peer_status("bob").unwrap();
    assert_eq!((st["peer"].clone(), st["verified"].clone()), (json!(faux.fingerprint()), json!(false)));
    assert!(!alice.has_session("bob").unwrap(), "anciennes sessions oubliées");
}

/// Audit F05 : demandes de réinitialisation signées, pour ce destinataire, récentes, jamais rejouées.
#[test]
fn controles_signes_et_anti_rejeu() {
    let t = Tmp::new("f05");
    let mut alice = Device::open(&t.0.join("a"), "alice").unwrap();
    let mut bob = Device::open(&t.0.join("b"), "bob").unwrap();
    let carol = Device::open(&t.0.join("c"), "carol").unwrap();
    let (w, _) = alice.start_session("bob", &kp(&bob)).unwrap();
    bob.receive("alice", "w", &w).unwrap();
    let c = alice.sign_control("bob", "abcd", "renew").unwrap();
    let (ts, n, s) = (c["ts"].as_i64().unwrap(), B64.decode(c["n"].as_str().unwrap()).unwrap(), B64.decode(c["s"].as_str().unwrap()).unwrap());
    // Modifié (groupe, motif, horodatage) : refusé
    assert!(!bob.verify_control("alice", "ffff", "renew", ts, &n, &s).unwrap());
    assert!(!bob.verify_control("alice", "abcd", "", ts, &n, &s).unwrap());
    assert!(!bob.verify_control("alice", "abcd", "renew", ts + 1, &n, &s).unwrap());
    // Valide une fois, puis rejeu refusé
    assert!(bob.verify_control("alice", "abcd", "renew", ts, &n, &s).unwrap());
    assert!(!bob.verify_control("alice", "abcd", "renew", ts, &n, &s).unwrap(), "rejeu");
    // Signé par quelqu'un d'autre que la clé approuvée d'Alice (ou pas pour moi) : refusé
    let faux = Device::open(&t.0.join("x"), "alice").unwrap();
    let f = faux.sign_control("bob", "abcd", "renew").unwrap();
    assert!(!bob.verify_control("alice", "abcd", "renew", f["ts"].as_i64().unwrap(), &B64.decode(f["n"].as_str().unwrap()).unwrap(), &B64.decode(f["s"].as_str().unwrap()).unwrap()).unwrap());
    let pour_carol = alice.sign_control("carol", "abcd", "renew").unwrap();
    assert!(!bob.verify_control("alice", "abcd", "renew", pour_carol["ts"].as_i64().unwrap(), &B64.decode(pour_carol["n"].as_str().unwrap()).unwrap(), &B64.decode(pour_carol["s"].as_str().unwrap()).unwrap()).unwrap());
    // Trop ancien : refusé
    let vieux = now() - 3600;
    let sig = alice.signer.sign(&Device::control_bytes("alice", "bob", "abcd", "renew", vieux, &[7u8; 16])).unwrap();
    assert!(!bob.verify_control("alice", "abcd", "renew", vieux, &[7u8; 16], &sig).unwrap());
    let _ = carol;
}
