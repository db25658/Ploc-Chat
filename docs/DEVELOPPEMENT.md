# Guide de développement

> Ploc s'appelait Papote : certains fichiers, variables et noms internes gardent encore l'ancien nom.

## Lancer l'application (développement)

Prérequis : [Rust](https://rustup.rs), [Node.js LTS](https://nodejs.org) et, sous Windows, Visual Studio Build Tools (« Développement Desktop en C++ »).

```
cd client
.\dev.cmd
```

Le premier lancement télécharge et compile Tauri : compte quelques minutes. Les lancements suivants sont rapides.

**Publier une version** : augmente `"version"` dans `client/src-tauri/tauri.conf.json`, et amène-le dans `main` : GitHub crée le tag, compile, signe et publie ; le serveur s'installe tout seul et les applis se mettent à jour d'elles-mêmes (voir `deploy/README.md`).

Pour fabriquer les versions Windows à la main (sans mises à jour automatiques) : `cd client`, puis `.\release.cmd`. Résultat dans `client/release/` :

- `Papote-setup.exe` : installeur (sans droits administrateur) ;
- `Papote-portable.exe` : un seul fichier, sans installation. Ses données (réglages, session) vont dans un dossier `PlocData` à côté de lui. Le mode portable s'active si le nom du `.exe` contient « portable » ou si un dossier `PlocData` existe à côté.

Les deux sont proposés au téléchargement sur https://ploc.chat (voir `deploy/README.md`).

L'appli se connecte au serveur indiqué dans le petit champ « Serveur » de l'écran de connexion : par défaut le serveur officiel **`https://ploc.chat`**. Crée un compte avec « Créer un compte », et c'est parti.

Pour développer avec un serveur lancé sur ton PC, mets `http://127.0.0.1:8787` dans ce champ (il est mémorisé).

### Tester à deux sur le même PC

1. Lance le serveur (`cd server`, puis `cargo run`), ou utilise le serveur officiel.
2. Ouvre l'appli (`client\dev.cmd`) : c'est le premier compte. Pour le serveur local, mets `http://127.0.0.1:8787` dans le champ « Serveur ».
3. Pour le second compte, copie `Papote-portable.exe` (fabriqué par `release.cmd`) dans un autre dossier et lance-le. Le chiffrement n'existe que dans l'appli : l'interface ouverte dans un simple navigateur ne peut pas envoyer de messages.
4. Crée deux comptes, invite l'autre (tape son identifiant dans la barre de recherche, puis **+**), accepte, et papote.

Pour l'instant, on ne peut envoyer que du texte, des Wizz et les clins d'œil livrés avec Ploc. Les images perso (dessinées ou importées) sont transmises à tes contacts. Les émoticônes et clins d'œil GIF perso et l'envoi de fichiers ne le sont pas encore.

Connexion : « Rester connecté sur cet ordinateur » garde ta session (30 jours) pour ne plus retaper ton mot de passe ; le mot de passe lui-même n'est jamais enregistré, et « Se déconnecter » efface la session. Ton identifiant est affiché sous ton message perso : clique dessus pour le copier et l'envoyer à un ami.

Affichage : par défaut, Ploc est une fenêtre simple ; « Détacher » ouvre les conversations dans une **vraie fenêtre Windows séparée**, déplaçable n'importe où (la liste de contacts reste seule dans la fenêtre principale). **Outils › Bureau rétro** remet le faux bureau Windows avec sa barre des tâches. Le réglage et le thème sont mémorisés. L'email de secours n'est pas encore géré par le serveur.

## Lancer le serveur (développement)

```
cd server
cargo run
```

Le serveur écoute sur `http://127.0.0.1:8787` (uniquement ce PC) et crée sa base `papote.db` à côté de lui. Il sert aussi le site public (`site/`) sur `/`. Réglages possibles : variables d'environnement `PAPOTE_ADDR` (adresse d'écoute), `PAPOTE_DB` (base de données) et `PAPOTE_SITE` (dossier du site, par défaut `../site`).

Tests automatiques : `cd server`, puis `cargo test`.

### API (version 0)

| Route | Rôle |
|---|---|
| `POST /api/register` | Inscription : `username`, `password`, `recovery_phrase` (12 mots), `display_name` facultatif |
| `POST /api/login` | Connexion : renvoie un jeton de session (30 jours) |
| `POST /api/logout` | Ferme la session |
| `POST /api/logout_all` | Ferme toutes les sessions du compte |
| `GET /api/2fa`, `POST /api/2fa/setup`, `confirm`, `disable` | Double authentification (codes TOTP) |
| `POST /api/recover` | Mot de passe oublié : `username`, `recovery_phrase`, `new_password` |
| `GET` / `PUT /api/me` | Lire / changer son pseudo, son message perso et son image dessinée (`avatar_preset`) |
| `PUT /api/me/avatar` | Image perso importée (corps = l'image : PNG, JPEG, GIF ou WebP, 512 Ko max) |
| `GET /api/avatar/{identifiant}` | Image perso d'un contact (réservé au propriétaire et à ses contacts acceptés) |
| `DELETE /api/me` | Supprimer son compte |
| `GET` / `POST /api/keypackages`, `POST /api/keypackages/{identifiant}/claim` | Clés publiques à usage unique, pour démarrer une conversation chiffrée |
| `GET /api/contacts` | Contacts (avec statut en direct), invitations reçues et envoyées |
| `POST /api/contacts` | Inviter quelqu'un par son identifiant |
| `POST /api/contacts/{identifiant}/accept` | Accepter une invitation |
| `DELETE /api/contacts/{identifiant}` | Refuser, annuler ou retirer un contact |
| `POST` / `DELETE /api/blocks/{identifiant}` | Bloquer / débloquer un compte |
| `GET /ws` | WebSocket temps réel : présence et messages (détails dans `server/src/ws.rs`) |

Les routes protégées attendent l'en-tête `Authorization: Bearer <jeton>`.

### Ce que le serveur garde (et ne garde pas)

- Les comptes : identifiant, pseudo, message perso, image perso, et seulement des **empreintes Argon2id** du mot de passe et de la phrase de récupération.
- Les sessions : seulement l'**empreinte** du jeton, jamais le jeton lui-même.
- Les contacts et les invitations.
- Les messages **en attente** de livraison : contenu opaque (chiffré par les applis), **supprimé dès que l'appli du destinataire confirme l'avoir reçu**, ou au bout de 30 jours.
- Pas d'email, pas de numéro, pas d'historique des conversations.

Base de données : SQLite pour l'instant (zéro installation), PostgreSQL envisagé plus tard.

## Organisation du dépôt

```
maquette/   la maquette HTML de l'interface
client/     l'application Tauri (interface HTML/CSS/JS + Rust)
server/     le serveur Rust (axum, WebSocket, SQLite)
crypto/     le chiffrement de bout en bout (MLS via OpenMLS), utilisé par l'appli
site/       le site public (présentation + téléchargements), servi par le serveur
deploy/     installation du serveur (LXC + systemd + Traefik)
```

La maquette de départ (fausses données, sans serveur) s'ouvre dans un navigateur : `maquette/index.html`, compte de démo `demo` / `papote2006`.
