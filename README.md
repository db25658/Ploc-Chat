# Ploc

> La messagerie de 2006, refaite pour aujourd'hui : Wizz, clins d'œil, émoticônes perso, pseudos à rallonge… et chiffrement de bout en bout.

Ploc est une messagerie instantanée **open source**, inspirée de l'ambiance des messageries des années 2000 (thèmes Windows XP et Windows 7), mais construite avec des technologies modernes et respectueuses de la vie privée.

Ploc n'est affilié à aucune entreprise. Toutes les illustrations, icônes, animations et tous les sons sont des créations originales du projet.

## Fonctionnalités prévues

- **Wizz** : la fenêtre de ton contact tremble
- **Clins d'œil** : des animations en grand, ou ton propre GIF
- **Émoticônes perso** avec raccourcis texte (oui, tu peux mettre « a » comme raccourci)
- **Polices et couleurs** propres à chaque personne
- **Image perso** (GIF animés acceptés), pseudo, message perso, statut
- **Thèmes** Windows XP (Bleu, Olive, Argent) et Windows 7 Aero
- **Fenêtre unique à onglets** ou **fenêtres séparées**, au choix
- **Comptes anonymes** : identifiant + mot de passe, sans email ni numéro de téléphone
- **Chiffrement de bout en bout** (MLS) : le serveur ne peut pas lire les messages
- Windows (.exe), Android et iOS

## Où en est le projet

| Étape | État |
|---|---|
| Maquette de l'interface (`maquette/index.html`) | ✅ Terminée |
| Application Tauri (fenêtre Windows) | 🚧 Branchée sur le serveur : vrais comptes, contacts, messages, Wizz, clins d'œil, statuts |
| Serveur Rust (comptes, contacts, présence, relais des messages) | 🚧 Version 0 : fonctionne et testé |
| Connexion sans envoyer le mot de passe (OPAQUE) | ⏳ À venir (remplacera la connexion Argon2 actuelle) |
| Chiffrement de bout en bout (MLS, RFC 9420) | ✅ Conversations 1:1 chiffrées (`crypto/`, OpenMLS) |
| Android / iOS | ⏳ Plus tard |
| Multi-appareil | ⏳ V2 |

Pour voir la maquette (fausses données, sans serveur), ouvre `maquette/index.html` dans un navigateur. Compte de démo : `demo` / `papote2006`.

> 🔒 **Chiffrement de bout en bout** : texte, Wizz, clins d'œil et « est en train d'écrire » sont chiffrés par l'appli (MLS). Le serveur ne voit que des octets illisibles. Le chiffrement n'existe que dans l'appli (pas dans un simple navigateur) ; pour tester à deux sur un même PC, copie `Papote-portable.exe` dans deux dossiers différents.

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
- `Papote-portable.exe` : un seul fichier, sans installation. Ses données (réglages, session) vont dans un dossier `PapoteData` à côté de lui. Le mode portable s'active si le nom du `.exe` contient « portable » ou si un dossier `PapoteData` existe à côté.

Les deux sont proposés au téléchargement sur https://ploc.chat (voir `deploy/README.md`).

L'appli se connecte au serveur indiqué dans le petit champ « Serveur » de l'écran de connexion : par défaut le serveur officiel **`https://ploc.chat`**. Crée un compte avec « Créer un compte », et c'est parti.

Pour développer avec un serveur lancé sur ton PC, mets `http://127.0.0.1:8787` dans ce champ (il est mémorisé).

### Tester à deux sur le même PC

1. Lance le serveur (`cd server`, puis `cargo run`), ou utilise le serveur officiel.
2. Ouvre l'appli (`client\dev.cmd`) : c'est le premier compte. Pour le serveur local, mets `http://127.0.0.1:8787` dans le champ « Serveur ».
3. Pour le second compte, sers l'interface dans un navigateur : `cd client/src`, puis `python -m http.server 1420 --bind 127.0.0.1`, et ouvre `http://localhost:1420`.
4. Crée deux comptes, invite l'autre (tape son identifiant dans la barre de recherche, puis **+**), accepte, et papote.

Pour l'instant, on ne peut envoyer que du texte, des Wizz et les clins d'œil livrés avec Ploc. Les images perso (dessinées ou importées) sont transmises à tes contacts. Les émoticônes et clins d'œil GIF perso et l'envoi de fichiers ne le sont pas encore.

Connexion : « Rester connecté sur cet ordinateur » garde ta session (30 jours) pour ne plus retaper ton mot de passe ; le mot de passe lui-même n'est jamais enregistré, et « Se déconnecter » efface la session. Ton identifiant est affiché sous ton message perso : clique dessus pour le copier et l'envoyer à un ami.

Affichage : par défaut, Ploc est une fenêtre simple ; « Détacher » ouvre les conversations dans une **vraie fenêtre Windows séparée**, déplaçable n'importe où (la liste de contacts reste seule dans la fenêtre principale). **Outils › Bureau rétro** remet le faux bureau Windows avec sa barre des tâches. Le réglage et le thème sont mémorisés. La double authentification et l'email de secours ne sont pas encore gérés par le serveur.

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
| `POST /api/recover` | Mot de passe oublié : `username`, `recovery_phrase`, `new_password` |
| `GET` / `PUT /api/me` | Lire / changer son pseudo, son message perso et son image dessinée (`avatar_preset`) |
| `PUT /api/me/avatar` | Image perso importée (corps = l'image : PNG, JPEG, GIF ou WebP, 512 Ko max) |
| `GET /api/avatar/{identifiant}` | Image perso d'un contact (réservé au propriétaire et à ses contacts acceptés) |
| `GET /api/contacts` | Contacts (avec statut en direct), invitations reçues et envoyées |
| `POST /api/contacts` | Inviter quelqu'un par son identifiant |
| `POST /api/contacts/{identifiant}/accept` | Accepter une invitation |
| `DELETE /api/contacts/{identifiant}` | Refuser, annuler ou retirer un contact |
| `GET /ws` | WebSocket temps réel : présence et messages (détails dans `server/src/ws.rs`) |

Les routes protégées attendent l'en-tête `Authorization: Bearer <jeton>`.

### Ce que le serveur garde (et ne garde pas)

- Les comptes : identifiant, pseudo, message perso, image perso, et seulement des **empreintes Argon2id** du mot de passe et de la phrase de récupération.
- Les sessions : seulement l'**empreinte** du jeton, jamais le jeton lui-même.
- Les contacts et les invitations.
- Les messages **en attente** de livraison : contenu opaque (chiffré par les applis), **supprimé dès la livraison**, ou au bout de 30 jours.
- Pas d'email, pas de numéro, pas d'historique des conversations.

Base de données : SQLite pour l'instant (zéro installation), PostgreSQL prévu pour la mise en ligne.

## Organisation du dépôt

```
maquette/   la maquette HTML de l'interface
client/     l'application Tauri (interface HTML/CSS/JS + Rust)
server/     le serveur Rust (axum, WebSocket, SQLite puis PostgreSQL)
crypto/     le chiffrement de bout en bout (MLS via OpenMLS), utilisé par l'appli
site/       le site public (présentation + téléchargements), servi par le serveur
deploy/     installation du serveur (LXC + systemd + Traefik)
```

## Vie privée

- Aucun email ni numéro de téléphone demandé.
- Les messages sont chiffrés sur ton appareil et ne sont lisibles que par tes contacts.
- Le serveur ne garde un message chiffré que jusqu'à sa livraison.
- L'historique est enregistré uniquement sur ton appareil, et seulement si tu le veux.

## Licence

Ce projet sera publié sous licence **AGPL-3.0**.
