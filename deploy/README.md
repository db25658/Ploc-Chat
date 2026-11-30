# Déploiement du serveur Papote

## Publier une nouvelle version (le cas normal)

Augmenter `"version"` dans `client/src-tauri/tauri.conf.json` (ex. 0.3.1 → 0.3.2) et l'amener dans
`main`. C'est tout : GitHub voit le nouveau numéro, crée le tag `v0.3.2` et la Release. (Ou, sans rien
changer : onglet *Actions* > *Publier une version* > *Run workflow*, qui publie la version courante si
elle ne l'est pas encore.)

GitHub Actions (`.github/workflows/release.yml`) compile l'appli Windows (signée) et le serveur, puis
publie une Release. Dans les 5 minutes, le conteneur l'installe tout seul (`papote-update.timer`) :
serveur (retour automatique à l'ancien s'il ne répond pas), site, téléchargements, et `maj/latest.json`.
Les applis installées se mettent ensuite à jour d'elles-mêmes (signature vérifiée avant installation).

Suivre : `journalctl -u papote-update -f` dans le conteneur.

## Mise en place de la publication automatique (une seule fois)

**Clé de signature des mises à jour** (sur le PC, jamais ailleurs que dans GitHub) :
```
cd client
npx tauri signer generate -w "$HOME\.tauri\papote-updater.key"
```
Choisis un mot de passe. **Sauvegarde ce fichier et ce mot de passe** (gestionnaire de mots de passe) :
s'ils sont perdus, les applis déjà installées ne pourront plus jamais se mettre à jour toutes seules.

Dans GitHub, *Settings > Secrets and variables > Actions* :
- onglet **Secrets** : `TAURI_SIGNING_PRIVATE_KEY` = contenu de `papote-updater.key`,
  `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` = son mot de passe ;
- onglet **Variables** : `TAURI_UPDATER_PUBKEY` = contenu de `papote-updater.key.pub`.

**Jeton de lecture pour le serveur** : https://github.com/settings/personal-access-tokens/new
(*fine-grained*) → *Repository access* : uniquement `ploc-chat` → *Permissions* : `Contents: Read-only`.

**Dans le conteneur** (depuis l'hôte, avec le paquet habituel) :
```bash
pct push <CTID> /root/papote-server.tar.gz /root/papote-server.tar.gz
pct exec <CTID> -- bash -c "mkdir -p /tmp/p && tar -xzf /root/papote-server.tar.gz -C /tmp/p deploy && bash /tmp/p/deploy/install-autoupdate.sh"
```
Le script demande le jeton (colle-le, il ne s'affiche pas) et l'enregistre dans `/etc/papote/github-token`
(lisible par root uniquement).

## Signature des Releases du serveur (recommandé)

Sans elle, le conteneur fait confiance à tout ce que contient la Release GitHub. Avec elle, il exige que
`SHA256SUMS` soit signé (Ed25519) par une clé dont il connaît la partie publique.

Sur une machine Linux de confiance (ou dans le conteneur) :
```bash
openssl genpkey -algorithm ed25519 -out papote-release.key
openssl pkey -in papote-release.key -pubout -out release.pub
```
1. GitHub, *Settings > Secrets and variables > Actions > Secrets* : `PAPOTE_RELEASE_KEY` = contenu
   de `papote-release.key`. Puis sauvegarde la clé hors ligne et efface-la de la machine.
2. Attendre une Release signée (fichier `SHA256SUMS.sig` dans la Release), puis dans le conteneur :
   `apt-get install -y openssl` et copier `release.pub` dans `/etc/papote/release.pub` (`chmod 644`).

Dès que `release.pub` est présent, une Release non signée ou mal signée n'est jamais installée
(« SIGNATURE INVALIDE » dans `journalctl -u papote-update`).

Limite : quelqu'un qui prend le contrôle de ton compte GitHub peut aussi utiliser ce secret (en modifiant
le workflow). La signature protège contre une Release ou un jeton trafiqués, pas contre un compte volé :
**double authentification obligatoire sur GitHub**.

## Installation manuelle (secours)

Schéma type : un conteneur LXC dédié (numéro `<CTID>` ci-dessous, IP privée `<IP_PAPOTE>`), derrière un
reverse-proxy Traefik qui porte le HTTPS. Remplace `<CTID>`, `<IP_PAPOTE>` et `papote.example.org` par tes valeurs.

## Fichiers

| Fichier | Rôle |
|---|---|
| `install.sh` | Installe ou met à jour le serveur dans le conteneur (compilation, utilisateur `papote`, service) |
| `papote.service` | Service systemd : démarre au boot, redémarre en cas de plantage |
| `traefik-papote.yml` | Route Traefik `papote.example.org` vers `<IP_PAPOTE>:8787` (HTTPS Let's Encrypt) |

## Fabriquer le paquet (sur le PC de dev)

```
git archive --format=tar.gz -o papote-server.tar.gz HEAD server deploy site
```

## Installer / mettre à jour (sur l'hôte Proxmox)

1. Envoyer `papote-server.tar.gz` dans `/root/` de l'hôte (MobaXterm : glisser-déposer dans le panneau SFTP).
2. Puis :

```bash
pct push <CTID> /root/papote-server.tar.gz /root/papote-server.tar.gz
pct exec <CTID> -- bash -c "tar -xzf /root/papote-server.tar.gz -C /tmp deploy/install.sh && bash /tmp/deploy/install.sh /root/papote-server.tar.gz"
```

La base (`/var/lib/papote/papote.db`) est conservée entre les mises à jour.

## Site public et téléchargements

Le serveur sert aussi le site `https://papote.example.org/` (dossier `site/` du dépôt, installé dans
`/opt/papote/site`). Toute adresse qui n'est pas `/api/…` ou `/ws` y est cherchée.

Les `.exe` ne sont pas dans git. Pour mettre en ligne une nouvelle version :

1. Sur le PC Windows : `client\release.cmd` → `client\release\Papote-setup.exe` et `Papote-portable.exe`
   (empreintes SHA-256 affichées à la fin).
2. Envoyer les deux fichiers dans `/root/` de l'hôte Proxmox, puis :

```bash
for f in Papote-setup.exe Papote-portable.exe version.json; do
  pct push <CTID> /root/$f /opt/papote/site/telecharger/$f --perms 0644
done
pct exec <CTID> -- sha256sum /opt/papote/site/telecharger/*.exe   # comparer avec celles du PC
```

Pas besoin de redémarrer : les fichiers sont servis tels quels. Les mises à jour du serveur (`install.sh`)
ne touchent pas à `telecharger/`.

## Commandes utiles (dans le conteneur : `pct enter <CTID>`)

```bash
systemctl status papote          # état du service
journalctl -u papote -f          # journal en direct
systemctl restart papote         # redémarrer
```
