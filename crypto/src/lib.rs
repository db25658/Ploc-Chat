//! Chiffrement de bout en bout des conversations Papote, avec MLS (RFC 9420, implémentation OpenMLS).
//!
//! Modèle :
//! - chaque appareil a une identité : une paire de clés de signature Ed25519, liée à l'identifiant du
//!   compte (« BasicCredential ») ; elle ne quitte jamais l'appareil ;
//! - une conversation 1:1 = un groupe MLS à deux membres ; chaque message a sa propre clé ;
//! - pour écrire à quelqu'un la première fois, on récupère sur le serveur un de ses « KeyPackages »
//!   (clés publiques à usage unique), on crée le groupe et on lui envoie le message « Welcome » ;
//! - la clé d'identité de chaque contact est épinglée au premier contact : si elle change, l'appli le
//!   signale (nouvel appareil… ou quelqu'un qui tente de s'intercaler) ;
//! - si les deux côtés créent un groupe en même temps, on garde les deux pour la réception, et une
//!   règle déterministe choisit le même pour l'envoi des deux côtés.
//!
//! Tout l'état (clés, groupes) est dans une base SQLite par compte, sur l'appareil.
//! L'API publique est [`E2e::call`] : des commandes JSON, utilisées telles quelles par l'appli Tauri
//! et par le banc de test.

use std::path::{Path, PathBuf};

use base64::{engine::general_purpose::STANDARD as B64, Engine};
use openmls::prelude::{tls_codec::*, *};
use openmls_basic_credential::SignatureKeyPair;
use openmls_rust_crypto::RustCrypto;
use openmls_sqlite_storage::{Codec, Connection, SqliteStorageProvider};
use openmls_traits::{crypto::OpenMlsCrypto, random::OpenMlsRand, signatures::Signer, OpenMlsProvider};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const CIPHERSUITE: Ciphersuite = Ciphersuite::MLS_128_DHKEMX25519_AES128GCM_SHA256_Ed25519;
const MAX_PLAINTEXT: usize = 48 * 1024;
/// Message de contrôle (réinitialisation de session) : validité, et préfixe de ce qui est signé
const CONTROL_MAX_AGE_SECS: i64 = 10 * 60;
const CONTROL_DOMAIN: &[u8] = b"ploc-control-v1";
/// Erreur renvoyée à l'interface quand la clé d'un contact a changé et n'est pas encore approuvée
pub const KEY_CHANGED: &str = "key_changed";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Msg(String),
    #[error("base de données locale : {0}")]
    Db(#[from] rusqlite::Error),
}
type Result<T> = std::result::Result<T, Error>;
fn err(m: impl Into<String>) -> Error {
    Error::Msg(m.into())
}
fn e<D: std::fmt::Debug>(what: &'static str) -> impl FnOnce(D) -> Error {
    move |d| Error::Msg(format!("{what} : {d:?}"))
}

// ---------- fournisseur OpenMLS : crypto RustCrypto + stockage SQLite sur disque ----------

#[derive(Default)]
pub struct JsonCodec;
impl Codec for JsonCodec {
    type Error = serde_json::Error;
    fn to_vec<T: serde::Serialize>(value: &T) -> std::result::Result<Vec<u8>, Self::Error> {
        serde_json::to_vec(value)
    }
    fn from_slice<T: serde::de::DeserializeOwned>(slice: &[u8]) -> std::result::Result<T, Self::Error> {
        serde_json::from_slice(slice)
    }
}

struct Provider {
    crypto: RustCrypto,
    storage: SqliteStorageProvider<JsonCodec, Connection>,
}
impl OpenMlsProvider for Provider {
    type CryptoProvider = RustCrypto;
    type RandProvider = RustCrypto;
    type StorageProvider = SqliteStorageProvider<JsonCodec, Connection>;
    fn storage(&self) -> &Self::StorageProvider {
        &self.storage
    }
    fn crypto(&self) -> &Self::CryptoProvider {
        &self.crypto
    }
    fn rand(&self) -> &Self::RandProvider {
        &self.crypto
    }
}

fn open_db(path: &Path) -> Result<Connection> {
    // Papote n'utilise jamais le mode WAL : un fichier « -wal » à côté de la base ne peut être qu'un
    // reste étranger. On le supprime avant d'ouvrir, ce qui neutralise CVE-2026-119375 (SQLite < 3.54 :
    // une base + un -wal piégés font lire de la mémoire non initialisée) en attendant qu'OpenMLS
    // passe à une version de SQLite corrigée.
    for ext in ["-wal", "-shm"] {
        let mut p = path.as_os_str().to_owned();
        p.push(ext);
        let _ = std::fs::remove_file(std::path::PathBuf::from(p));
    }
    let c = Connection::open(path)?;
    // et on s'assure qu'il ne sera jamais activé
    c.pragma_update(None, "journal_mode", "DELETE")?;
    c.busy_timeout(std::time::Duration::from_secs(5))?;
    // clés et secrets effacés = écrasés dans le fichier
    c.pragma_update(None, "secure_delete", "ON")?;
    Ok(c)
}

// ---------- un appareil = l'identité d'un compte sur cette machine ----------

pub struct Device {
    me: String,
    provider: Provider,
    /// Nos tables (identité, contacts épinglés, sessions), à côté de celles d'OpenMLS
    meta: Connection,
    signer: SignatureKeyPair,
    credential: CredentialWithKey,
    fresh: bool,
}

/// Empreinte lisible d'une clé publique d'identité : 12 groupes de 4 chiffres (style « numéro de sécurité »).
pub fn fingerprint(sig_key: &[u8]) -> String {
    let h = Sha256::digest(sig_key);
    h.chunks(2)
        .take(12)
        .map(|c| format!("{:04}", u16::from_be_bytes([c[0], c[1]]) % 10000))
        .collect::<Vec<_>>()
        .join(" ")
}

fn identity_of(cred: &Credential) -> Result<String> {
    let basic = BasicCredential::try_from(cred.clone()).map_err(e("identité"))?;
    String::from_utf8(basic.identity().to_vec()).map_err(|_| err("identité illisible"))
}

fn join_config() -> MlsGroupJoinConfig {
    MlsGroupJoinConfig::builder()
        // jusqu'à 1000 messages manqués ou désordonnés tolérés
        .sender_ratchet_configuration(SenderRatchetConfiguration::new(1000, 5000))
        // garde quelques époques passées : un message en retard reste lisible
        .max_past_epochs(5)
        .padding_size(64)
        .use_ratchet_tree_extension(true)
        .build()
}

/// Mêmes règles que le serveur. Sert aussi de garde-fou : l'identifiant devient un nom de fichier,
/// il ne doit jamais pouvoir contenir de chemin (`/`, `\`, `..`).
fn check_username(u: &str) -> Result<()> {
    let ok = (3..=20).contains(&u.len())
        && u.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'.')
        && !u.contains("..");
    if ok { Ok(()) } else { Err(err("identifiant invalide")) }
}

impl Device {
    pub fn open(dir: &Path, username: &str) -> Result<Self> {
        check_username(username)?;
        std::fs::create_dir_all(dir).map_err(e("dossier de données"))?;
        let path = dir.join(format!("{username}.e2e.sqlite"));
        let mut storage = SqliteStorageProvider::<JsonCodec, Connection>::new(open_db(&path)?);
        storage.run_migrations().map_err(e("préparation du stockage MLS"))?;
        let provider = Provider { crypto: RustCrypto::default(), storage };

        let meta = open_db(&path)?;
        meta.execute_batch(
            "CREATE TABLE IF NOT EXISTS papote_identity (id INTEGER PRIMARY KEY CHECK (id = 1), username TEXT NOT NULL, sig_public BLOB NOT NULL);
             CREATE TABLE IF NOT EXISTS papote_peers (username TEXT PRIMARY KEY, sig_public BLOB NOT NULL, first_seen INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS papote_sessions (group_id BLOB PRIMARY KEY, peer TEXT NOT NULL, creator TEXT NOT NULL, created_at INTEGER NOT NULL);
             CREATE INDEX IF NOT EXISTS papote_sessions_peer ON papote_sessions (peer);
             CREATE TABLE IF NOT EXISTS papote_notes (id INTEGER PRIMARY KEY, at INTEGER NOT NULL, text TEXT NOT NULL, font TEXT NOT NULL DEFAULT '{}');
             CREATE TABLE IF NOT EXISTS papote_control_nonces (peer TEXT NOT NULL, nonce BLOB NOT NULL, at INTEGER NOT NULL, PRIMARY KEY (peer, nonce));",
        )?;
        // Colonnes ajoutées (audit F02) : clé proposée en attente d'approbation, et empreinte vérifiée
        let cols: Vec<String> = {
            let mut st = meta.prepare("SELECT name FROM pragma_table_info('papote_peers')")?;
            let rows = st.query_map([], |r| r.get(0))?.collect::<std::result::Result<Vec<_>, _>>()?;
            rows
        };
        if !cols.iter().any(|c| c == "pending") {
            meta.execute_batch("ALTER TABLE papote_peers ADD COLUMN pending BLOB")?;
        }
        if !cols.iter().any(|c| c == "verified") {
            meta.execute_batch("ALTER TABLE papote_peers ADD COLUMN verified INTEGER NOT NULL DEFAULT 0")?;
        }

        let existing: Option<(String, Vec<u8>)> = meta
            .query_row("SELECT username, sig_public FROM papote_identity WHERE id = 1", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let (signer, fresh) = match existing {
            Some((u, public)) => {
                if u != username {
                    return Err(err("base de chiffrement d'un autre compte"));
                }
                let s = SignatureKeyPair::read(provider.storage(), &public, CIPHERSUITE.signature_algorithm())
                    .ok_or_else(|| err("clé d'identité introuvable"))?;
                (s, false)
            }
            None => {
                let s = SignatureKeyPair::new(CIPHERSUITE.signature_algorithm()).map_err(e("génération de l'identité"))?;
                s.store(provider.storage()).map_err(e("enregistrement de l'identité"))?;
                meta.execute(
                    "INSERT INTO papote_identity (id, username, sig_public) VALUES (1, ?1, ?2)",
                    params![username, s.public()],
                )?;
                (s, true)
            }
        };
        let credential = CredentialWithKey {
            credential: BasicCredential::new(username.as_bytes().to_vec()).into(),
            signature_key: signer.to_public_vec().into(),
        };
        Ok(Self { me: username.into(), provider, meta, signer, credential, fresh })
    }

    pub fn fingerprint(&self) -> String {
        fingerprint(self.signer.public())
    }

    /// Nouveaux KeyPackages à déposer sur le serveur (et un « de dernier recours », réutilisable).
    pub fn key_packages(&self, count: usize, last_resort: bool) -> Result<(Vec<Vec<u8>>, Option<Vec<u8>>)> {
        let make = |lr: bool| -> Result<Vec<u8>> {
            // Tous nos KeyPackages annoncent l'extension « dernier recours » dans leurs capacités, sinon
            // celui qui la porte serait refusé à la validation.
            let caps = Capabilities::new(None, None, Some(&[ExtensionType::LastResort]), None, None);
            let mut b = KeyPackage::builder().leaf_node_capabilities(caps);
            if lr {
                b = b.mark_as_last_resort();
            }
            let bundle = b.build(CIPHERSUITE, &self.provider, &self.signer, self.credential.clone()).map_err(e("KeyPackage"))?;
            bundle.key_package().tls_serialize_detached().map_err(e("KeyPackage"))
        };
        let list = (0..count.min(100)).map(|_| make(false)).collect::<Result<Vec<_>>>()?;
        let lr = if last_resort { Some(make(true)?) } else { None };
        Ok((list, lr))
    }

    /// Épingle la clé d'un contact au premier contact (confiance au premier usage). Renvoie `true` si la
    /// clé présentée DIFFÈRE de la clé approuvée : elle est alors mise de côté (« en attente ») et la clé
    /// approuvée n'est jamais remplacée sans `approve_key` (décision explicite de l'utilisateur).
    fn pin(&self, peer: &str, sig: &[u8]) -> Result<bool> {
        let known: Option<Vec<u8>> = self
            .meta
            .query_row("SELECT sig_public FROM papote_peers WHERE username = ?1", [peer], |r| r.get(0))
            .optional()?;
        match known {
            Some(k) if k == sig => Ok(false),
            Some(_) => {
                self.meta.execute("UPDATE papote_peers SET pending = ?2 WHERE username = ?1", params![peer, sig])?;
                Ok(true)
            }
            None => {
                self.meta.execute("INSERT INTO papote_peers (username, sig_public, first_seen) VALUES (?1, ?2, ?3)", params![peer, sig, now()])?;
                Ok(false)
            }
        }
    }

    /// Une nouvelle clé de ce contact attend-elle une approbation ?
    fn key_pending(&self, peer: &str) -> Result<bool> {
        let p: Option<Option<Vec<u8>>> =
            self.meta.query_row("SELECT pending FROM papote_peers WHERE username = ?1", [peer], |r| r.get(0)).optional()?;
        Ok(matches!(p, Some(Some(_))))
    }

    /// L'utilisateur a vérifié la nouvelle empreinte et l'accepte : elle devient la clé approuvée (non
    /// « vérifiée » tant qu'il ne l'a pas comparée), et les anciennes sessions sont oubliées.
    pub fn approve_key(&mut self, peer: &str) -> Result<Option<String>> {
        let p: Option<Option<Vec<u8>>> =
            self.meta.query_row("SELECT pending FROM papote_peers WHERE username = ?1", [peer], |r| r.get(0)).optional()?;
        let Some(Some(new)) = p else { return Ok(None) };
        self.meta.execute(
            "UPDATE papote_peers SET sig_public = ?2, pending = NULL, verified = 0, first_seen = ?3 WHERE username = ?1",
            params![peer, new, now()],
        )?;
        self.reset(peer)?;
        Ok(Some(fingerprint(&new)))
    }

    /// Refuse la clé proposée (l'utilisateur ne fait pas confiance) : rien ne change.
    pub fn reject_key(&self, peer: &str) -> Result<()> {
        self.meta.execute("UPDATE papote_peers SET pending = NULL WHERE username = ?1", [peer])?;
        Ok(())
    }

    /// L'utilisateur a comparé les empreintes de vive voix (ou annule cette vérification).
    pub fn set_verified(&self, peer: &str, verified: bool) -> Result<()> {
        self.meta.execute("UPDATE papote_peers SET verified = ?2 WHERE username = ?1", params![peer, verified as i64])?;
        Ok(())
    }

    /// État de confiance d'un contact : empreinte approuvée, empreinte en attente, vérifiée ou non.
    pub fn peer_status(&self, peer: &str) -> Result<Value> {
        let row: Option<(Vec<u8>, Option<Vec<u8>>, i64)> = self
            .meta
            .query_row("SELECT sig_public, pending, verified FROM papote_peers WHERE username = ?1", [peer], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .optional()?;
        Ok(match row {
            None => json!({ "peer": null, "pending": null, "verified": false }),
            Some((k, p, v)) => json!({ "peer": fingerprint(&k), "pending": p.map(|p| fingerprint(&p)), "verified": v != 0 }),
        })
    }

    /// Vérifie un KeyPackage du contact sans ouvrir de session : sert à détecter qu'il a changé de clé
    /// (réinstallation, nouvel appareil). Renvoie `true` si sa clé diffère de la clé approuvée.
    pub fn check_key_package(&self, peer: &str, key_package: &[u8]) -> Result<bool> {
        let kp = KeyPackageIn::tls_deserialize_exact(key_package).map_err(e("KeyPackage illisible"))?;
        let kp = kp.validate(self.provider.crypto(), ProtocolVersion::Mls10).map_err(e("KeyPackage invalide"))?;
        if identity_of(kp.leaf_node().credential())? != peer {
            return Err(err("le KeyPackage reçu n'appartient pas à ce contact"));
        }
        self.pin(peer, kp.leaf_node().signature_key().as_slice())
    }

    // ---------- messages de contrôle signés (audit F05) ----------
    // Une demande de réinitialisation (« oublie ce groupe », « je renouvelle la session ») est signée avec
    // la clé d'identité de l'expéditeur, et n'est suivie que si elle vérifie avec la clé APPROUVÉE de ce
    // contact, qu'elle lui est bien adressée, récente, et jamais vue (anti-rejeu).

    fn control_bytes(from: &str, to: &str, group: &str, why: &str, ts: i64, nonce: &[u8]) -> Vec<u8> {
        let mut b = CONTROL_DOMAIN.to_vec();
        for part in [from.as_bytes(), to.as_bytes(), group.as_bytes(), why.as_bytes(), ts.to_string().as_bytes(), nonce] {
            b.push(0);
            b.extend_from_slice(part);
        }
        b
    }

    pub fn sign_control(&self, peer: &str, group: &str, why: &str) -> Result<Value> {
        let ts = now();
        let nonce = self.provider.rand().random_vec(16).map_err(e("aléa"))?;
        let sig = self.signer.sign(&Self::control_bytes(&self.me, peer, group, why, ts, &nonce)).map_err(e("signature"))?;
        Ok(json!({ "ts": ts, "n": B64.encode(nonce), "s": B64.encode(sig) }))
    }

    pub fn verify_control(&self, peer: &str, group: &str, why: &str, ts: i64, nonce: &[u8], sig: &[u8]) -> Result<bool> {
        if (now() - ts).abs() > CONTROL_MAX_AGE_SECS || nonce.len() != 16 {
            return Ok(false);
        }
        let key: Option<Vec<u8>> =
            self.meta.query_row("SELECT sig_public FROM papote_peers WHERE username = ?1", [peer], |r| r.get(0)).optional()?;
        let Some(key) = key else { return Ok(false) };
        let msg = Self::control_bytes(peer, &self.me, group, why, ts, nonce);
        if self.provider.crypto().verify_signature(CIPHERSUITE.signature_algorithm(), &msg, &key, sig).is_err() {
            return Ok(false);
        }
        self.meta.execute("DELETE FROM papote_control_nonces WHERE at < ?1", [now() - 2 * CONTROL_MAX_AGE_SECS])?;
        let fresh = self.meta.execute(
            "INSERT OR IGNORE INTO papote_control_nonces (peer, nonce, at) VALUES (?1, ?2, ?3)",
            params![peer, nonce, now()],
        )?;
        Ok(fresh == 1)
    }

    pub fn peer_fingerprint(&self, peer: &str) -> Result<Option<String>> {
        let k: Option<Vec<u8>> =
            self.meta.query_row("SELECT sig_public FROM papote_peers WHERE username = ?1", [peer], |r| r.get(0)).optional()?;
        Ok(k.map(|k| fingerprint(&k)))
    }

    /// Groupe utilisé pour ENVOYER à ce contact. Les deux côtés font le même choix : d'abord les groupes
    /// créés par l'identifiant le plus petit (alphabétiquement), puis le plus récent.
    fn send_group(&self, peer: &str) -> Result<Option<GroupId>> {
        let preferred = std::cmp::min(self.me.as_str(), peer).to_string();
        let gid: Option<Vec<u8>> = self
            .meta
            .query_row(
                "SELECT group_id FROM papote_sessions WHERE peer = ?1
                 ORDER BY (creator = ?2) DESC, created_at DESC, group_id DESC LIMIT 1",
                params![peer, preferred],
                |r| r.get(0),
            )
            .optional()?;
        Ok(gid.map(|g| GroupId::from_slice(&g)))
    }

    pub fn has_session(&self, peer: &str) -> Result<bool> {
        Ok(self.send_group(peer)?.is_some())
    }

    fn load_group(&self, gid: &GroupId) -> Result<MlsGroup> {
        MlsGroup::load(self.provider.storage(), gid).map_err(e("lecture du groupe"))?.ok_or_else(|| err("groupe introuvable"))
    }

    /// Ouvre une session avec un contact à partir de son KeyPackage (récupéré sur le serveur).
    /// Renvoie le message Welcome à lui envoyer, et si sa clé a changé depuis la dernière fois.
    /// Si la clé du contact a changé (non approuvée), aucune session n'est ouverte : `KEY_CHANGED`.
    pub fn start_session(&mut self, peer: &str, key_package: &[u8]) -> Result<(Vec<u8>, bool)> {
        let kp = KeyPackageIn::tls_deserialize_exact(key_package).map_err(e("KeyPackage illisible"))?;
        let kp = kp.validate(self.provider.crypto(), ProtocolVersion::Mls10).map_err(e("KeyPackage invalide"))?;
        // Le serveur ne doit pas pouvoir nous donner les clés de quelqu'un d'autre
        if identity_of(kp.leaf_node().credential())? != peer {
            return Err(err("le KeyPackage reçu n'appartient pas à ce contact"));
        }
        if kp.ciphersuite() != CIPHERSUITE {
            return Err(err("suite cryptographique inattendue"));
        }
        if self.pin(peer, kp.leaf_node().signature_key().as_slice())? || self.key_pending(peer)? {
            return Err(err(KEY_CHANGED));
        }
        let changed = false;

        let create = MlsGroupCreateConfig::builder()
            .ciphersuite(CIPHERSUITE)
            .sender_ratchet_configuration(SenderRatchetConfiguration::new(1000, 5000))
            .max_past_epochs(5)
            .padding_size(64)
            .use_ratchet_tree_extension(true)
            .build();
        let mut group =
            MlsGroup::new(&self.provider, &self.signer, &create, self.credential.clone()).map_err(e("création du groupe"))?;
        let (_commit, welcome, _info) =
            group.add_members(&self.provider, &self.signer, core::slice::from_ref(&kp)).map_err(e("ajout du contact"))?;
        group.merge_pending_commit(&self.provider).map_err(e("validation du groupe"))?;
        self.meta.execute(
            "INSERT INTO papote_sessions (group_id, peer, creator, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![group.group_id().as_slice(), peer, self.me, now_nanos()],
        )?;
        Ok((welcome.tls_serialize_detached().map_err(e("Welcome"))?, changed))
    }

    pub fn encrypt(&mut self, peer: &str, plaintext: &[u8]) -> Result<Vec<u8>> {
        if plaintext.len() > MAX_PLAINTEXT {
            return Err(err("message trop long"));
        }
        if self.key_pending(peer)? {
            return Err(err(KEY_CHANGED));
        }
        let gid = self.send_group(peer)?.ok_or_else(|| err("pas de session"))?;
        let mut group = self.load_group(&gid)?;
        let msg = group.create_message(&self.provider, &self.signer, plaintext).map_err(e("chiffrement"))?;
        msg.tls_serialize_detached().map_err(e("chiffrement"))
    }

    /// Message reçu de `peer` (identité garantie par le serveur… et vérifiée ici, cryptographiquement).
    pub fn receive(&mut self, peer: &str, kind: &str, data: &[u8]) -> Result<Received> {
        let msg = MlsMessageIn::tls_deserialize_exact(data).map_err(e("message illisible"))?;
        match kind {
            "w" => self.receive_welcome(peer, msg),
            "m" => self.receive_message(peer, msg),
            _ => Err(err("type de message inconnu")),
        }
    }

    fn receive_welcome(&mut self, peer: &str, msg: MlsMessageIn) -> Result<Received> {
        let MlsMessageBodyIn::Welcome(welcome) = msg.extract() else { return Err(err("Welcome attendu")) };
        let staged = match StagedWelcome::new_from_welcome(&self.provider, &join_config(), welcome, None) {
            Ok(s) => s,
            // Welcome fait pour un ancien appareil ou un KeyPackage déjà utilisé : l'autre doit recommencer
            Err(_) => return Ok(Received::UnknownSession { group: None }),
        };
        let group = staged.into_group(&self.provider).map_err(e("entrée dans le groupe"))?;
        // Exactement deux membres : nous, et le contact qui nous l'a envoyé
        let members: Vec<(String, Vec<u8>)> = group
            .members()
            .map(|m| Ok((identity_of(&m.credential)?, m.signature_key.clone())))
            .collect::<Result<_>>()?;
        let others: Vec<_> = members.iter().filter(|(id, _)| id != &self.me).collect();
        if members.len() != 2 || others.len() != 1 || others[0].0 != peer {
            let mut g = group;
            let _ = g.delete(self.provider.storage());
            return Err(err("Welcome refusé : le groupe ne correspond pas à cette conversation"));
        }
        if self.pin(peer, &others[0].1)? {
            // Nouvelle clé non approuvée : on ne rejoint pas ce groupe (il sera recréé après approbation)
            let mut g = group;
            let _ = g.delete(self.provider.storage());
            return Ok(Received::KeyChanged);
        }
        let changed = false;
        self.meta.execute(
            "INSERT OR IGNORE INTO papote_sessions (group_id, peer, creator, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![group.group_id().as_slice(), peer, peer, now_nanos()],
        )?;
        Ok(Received::Joined { key_changed: changed })
    }

    fn receive_message(&mut self, peer: &str, msg: MlsMessageIn) -> Result<Received> {
        let proto: ProtocolMessage = msg.try_into_protocol_message().map_err(e("message MLS attendu"))?;
        let gid = proto.group_id().clone();
        let owner: Option<String> = self
            .meta
            .query_row("SELECT peer FROM papote_sessions WHERE group_id = ?1", [gid.as_slice()], |r| r.get(0))
            .optional()?;
        match owner {
            None => return Ok(Received::UnknownSession { group: Some(gid.as_slice().to_vec()) }),
            Some(o) if o != peer => return Err(err("message d'une autre conversation")),
            _ => {}
        }
        let mut group = self.load_group(&gid)?;
        let processed = match group.process_message(&self.provider, proto) {
            Ok(p) => p,
            Err(_) => return Ok(Received::Unreadable),
        };
        if identity_of(processed.credential())? != peer {
            return Err(err("signature d'un autre compte"));
        }
        match processed.into_content() {
            ProcessedMessageContent::ApplicationMessage(m) => Ok(Received::Message(m.into_bytes())),
            ProcessedMessageContent::StagedCommitMessage(c) => {
                group.merge_staged_commit(&self.provider, *c).map_err(e("mise à jour du groupe"))?;
                Ok(Received::Ignored)
            }
            _ => Ok(Received::Ignored),
        }
    }

    /// Nouvelle identité pour cet appareil (nouvelle empreinte) : nouvelle clé de signature, toutes les
    /// sessions oubliées (elles reposaient sur l'ancienne). Les contacts verront « clé changée » à la
    /// prochaine session. Renvoie les contacts qui avaient une session, à prévenir.
    pub fn rotate_identity(&mut self) -> Result<Vec<String>> {
        let peers: Vec<String> = {
            let mut st = self.meta.prepare("SELECT DISTINCT peer FROM papote_sessions")?;
            let rows = st.query_map([], |r| r.get(0))?.collect::<std::result::Result<Vec<_>, _>>()?;
            rows
        };
        for p in &peers {
            self.reset(p)?;
        }
        let new = SignatureKeyPair::new(CIPHERSUITE.signature_algorithm()).map_err(e("génération de l'identité"))?;
        new.store(self.provider.storage()).map_err(e("enregistrement de l'identité"))?;
        self.meta.execute("UPDATE papote_identity SET sig_public = ?1 WHERE id = 1", params![new.public()])?;
        let _ = SignatureKeyPair::delete(self.provider.storage(), self.signer.public(), CIPHERSUITE.signature_algorithm());
        self.credential = CredentialWithKey {
            credential: BasicCredential::new(self.me.as_bytes().to_vec()).into(),
            signature_key: new.to_public_vec().into(),
        };
        self.signer = new;
        Ok(peers)
    }

    // ---------- notes à soi-même : uniquement sur cet appareil, jamais envoyées ----------

    pub fn notes_list(&self) -> Result<Vec<serde_json::Value>> {
        let mut st = self.meta.prepare("SELECT id, at, text, font FROM papote_notes ORDER BY id")?;
        let rows = st
            .query_map([], |r| {
                let font: String = r.get(3)?;
                Ok(json!({ "id": r.get::<_, i64>(0)?, "at": r.get::<_, i64>(1)?, "text": r.get::<_, String>(2)?,
                           "font": serde_json::from_str::<Value>(&font).unwrap_or(json!({})) }))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn notes_add(&self, text: &str, font: &Value) -> Result<(i64, i64)> {
        if text.trim().is_empty() || text.len() > MAX_PLAINTEXT {
            return Err(err("note vide ou trop longue"));
        }
        let n: i64 = self.meta.query_row("SELECT COUNT(*) FROM papote_notes", [], |r| r.get(0))?;
        if n >= 10_000 {
            return Err(err("trop de notes : fais un peu de ménage"));
        }
        let at = now();
        self.meta.execute("INSERT INTO papote_notes (at, text, font) VALUES (?1, ?2, ?3)", params![at, text, font.to_string()])?;
        Ok((self.meta.last_insert_rowid(), at))
    }

    pub fn notes_clear(&self) -> Result<()> {
        self.meta.execute("DELETE FROM papote_notes", [])?;
        Ok(())
    }

    /// Oublie UN groupe avec ce contact (celui que son appareil ne connaît pas). Sans effet si le groupe
    /// n'appartient pas à cette conversation.
    pub fn reset_group(&mut self, peer: &str, group: &[u8]) -> Result<()> {
        let owner: Option<String> = self
            .meta
            .query_row("SELECT peer FROM papote_sessions WHERE group_id = ?1", [group], |r| r.get(0))
            .optional()?;
        if owner.as_deref() != Some(peer) {
            return Ok(());
        }
        if let Ok(mut g) = self.load_group(&GroupId::from_slice(group)) {
            let _ = g.delete(self.provider.storage());
        }
        self.meta.execute("DELETE FROM papote_sessions WHERE group_id = ?1", [group])?;
        Ok(())
    }

    /// Oublie toutes les sessions avec un contact (il a changé d'appareil) : la prochaine fois, on en recrée une.
    pub fn reset(&mut self, peer: &str) -> Result<()> {
        let gids: Vec<Vec<u8>> = {
            let mut st = self.meta.prepare("SELECT group_id FROM papote_sessions WHERE peer = ?1")?;
            let rows = st.query_map([peer], |r| r.get(0))?.collect::<std::result::Result<Vec<_>, _>>()?;
            rows
        };
        for g in gids {
            if let Ok(mut group) = self.load_group(&GroupId::from_slice(&g)) {
                let _ = group.delete(self.provider.storage());
            }
        }
        self.meta.execute("DELETE FROM papote_sessions WHERE peer = ?1", [peer])?;
        Ok(())
    }
}

#[derive(Debug, PartialEq)]
pub enum Received {
    Joined { key_changed: bool },
    Message(Vec<u8>),
    /// Message pour un groupe que cet appareil ne connaît pas (réinstallation, autre appareil…).
    /// `group` : le groupe en question (absent pour un Welcome illisible), à renvoyer à l'expéditeur
    /// pour qu'il oublie précisément celui-là.
    UnknownSession { group: Option<Vec<u8>> },
    /// Message qu'on ne peut pas déchiffrer (trop vieux, rejoué…)
    Unreadable,
    /// Le contact présente une nouvelle clé, pas encore approuvée : rien n'a été accepté
    KeyChanged,
    Ignored,
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}
fn now_nanos() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as i64).unwrap_or(0)
}

// ---------- API par commandes JSON (Tauri et banc de test) ----------

pub struct E2e {
    dir: PathBuf,
    device: Option<Device>,
}

/// Champ texte facultatif (vide si absent), limité pour rester raisonnable.
fn opt(a: &Value, k: &str) -> String {
    a[k].as_str().unwrap_or_default().chars().take(256).collect()
}
fn arg<'a>(a: &'a Value, k: &str) -> Result<&'a str> {
    a[k].as_str().ok_or_else(|| err(format!("paramètre manquant : {k}")))
}
fn b64d(s: &str) -> Result<Vec<u8>> {
    B64.decode(s).map_err(|_| err("base64 invalide"))
}

impl E2e {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into(), device: None }
    }

    fn dev(&mut self) -> Result<&mut Device> {
        self.device.as_mut().ok_or_else(|| err("chiffrement non initialisé"))
    }

    pub fn call(&mut self, cmd: &str, a: &Value) -> std::result::Result<Value, String> {
        self.call_inner(cmd, a).map_err(|e| e.to_string())
    }

    fn call_inner(&mut self, cmd: &str, a: &Value) -> Result<Value> {
        Ok(match cmd {
            "open" => {
                let d = Device::open(&self.dir, arg(a, "username")?)?;
                let out = json!({ "fingerprint": d.fingerprint(), "fresh": d.fresh });
                self.device = Some(d);
                out
            }
            "close" => {
                self.device = None;
                json!(null)
            }
            "key_packages" => {
                let n = a["count"].as_u64().unwrap_or(30) as usize;
                let (list, lr) = self.dev()?.key_packages(n, a["last_resort"].as_bool().unwrap_or(false))?;
                json!({ "key_packages": list.iter().map(|k| B64.encode(k)).collect::<Vec<_>>(), "last_resort": lr.map(|k| B64.encode(k)) })
            }
            "has_session" => json!(self.dev()?.has_session(arg(a, "peer")?)?),
            "start" => {
                let (w, changed) = self.dev()?.start_session(arg(a, "peer")?, &b64d(arg(a, "key_package")?)?)?;
                json!({ "welcome": B64.encode(w), "key_changed": changed })
            }
            "encrypt" => json!({ "data": B64.encode(self.dev()?.encrypt(arg(a, "peer")?, arg(a, "plaintext")?.as_bytes())?) }),
            "receive" => {
                let r = self.dev()?.receive(arg(a, "peer")?, arg(a, "t")?, &b64d(arg(a, "data")?)?)?;
                match r {
                    Received::Joined { key_changed } => json!({ "kind": "joined", "key_changed": key_changed }),
                    Received::Message(p) => {
                        json!({ "kind": "message", "plaintext": String::from_utf8(p).map_err(|_| err("texte illisible"))? })
                    }
                    Received::UnknownSession { group } => json!({ "kind": "unknown_session", "group": group.map(hex::encode) }),
                    Received::Unreadable => json!({ "kind": "unreadable" }),
                    Received::KeyChanged => json!({ "kind": "key_changed" }),
                    Received::Ignored => json!({ "kind": "ignored" }),
                }
            }
            "reset" => {
                self.dev()?.reset(arg(a, "peer")?)?;
                json!(null)
            }
            "notes_list" => json!(self.dev()?.notes_list()?),
            "notes_add" => {
                let (id, at) = self.dev()?.notes_add(arg(a, "text")?, &a["font"])?;
                json!({ "id": id, "at": at })
            }
            "notes_clear" => {
                self.dev()?.notes_clear()?;
                json!(null)
            }
            "rotate" => {
                let peers = self.dev()?.rotate_identity()?;
                json!({ "fingerprint": self.dev()?.fingerprint(), "peers": peers })
            }
            "reset_group" => {
                let g = hex::decode(arg(a, "group")?).map_err(|_| err("groupe invalide"))?;
                self.dev()?.reset_group(arg(a, "peer")?, &g)?;
                json!(null)
            }
            "approve_key" => json!({ "fingerprint": self.dev()?.approve_key(arg(a, "peer")?)? }),
            "reject_key" => {
                self.dev()?.reject_key(arg(a, "peer")?)?;
                json!(null)
            }
            "set_verified" => {
                self.dev()?.set_verified(arg(a, "peer")?, a["verified"].as_bool().unwrap_or(false))?;
                json!(null)
            }
            "peer_status" => self.dev()?.peer_status(arg(a, "peer")?)?,
            "check_key_package" => {
                json!({ "key_changed": self.dev()?.check_key_package(arg(a, "peer")?, &b64d(arg(a, "key_package")?)?)? })
            }
            "control_sign" => {
                let (peer, group, why) = (arg(a, "peer")?.to_string(), opt(a, "group"), opt(a, "why"));
                self.dev()?.sign_control(&peer, &group, &why)?
            }
            "control_verify" => {
                let (peer, group, why) = (arg(a, "peer")?.to_string(), opt(a, "group"), opt(a, "why"));
                let ts = a["ts"].as_i64().ok_or_else(|| err("ts manquant"))?;
                let (n, s) = (b64d(arg(a, "n")?)?, b64d(arg(a, "s")?)?);
                json!(self.dev()?.verify_control(&peer, &group, &why, ts, &n, &s)?)
            }
            "fingerprints" => {
                let peer = arg(a, "peer")?.to_string();
                let d = self.dev()?;
                json!({ "mine": d.fingerprint(), "peer": d.peer_fingerprint(&peer)? })
            }
            "wipe" => {
                // compte supprimé : on efface aussi ses clés de cet appareil
                let u = arg(a, "username")?.to_string();
                check_username(&u)?;
                if self.device.as_ref().is_some_and(|d| d.me == u) {
                    self.device = None;
                }
                for suffix in ["", "-wal", "-shm", "-journal"] {
                    let _ = std::fs::remove_file(self.dir.join(format!("{u}.e2e.sqlite{suffix}")));
                }
                json!(null)
            }
            _ => return Err(err(format!("commande inconnue : {cmd}"))),
        })
    }
}

#[cfg(test)]
mod tests;
