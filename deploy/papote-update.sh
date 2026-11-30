#!/usr/bin/env bash
# Mise à jour automatique du serveur Papote depuis la dernière Release GitHub.
# Lancé toutes les 5 minutes par papote-update.timer (en root, dans le conteneur).
#
# 1. lit la dernière Release ; rien à faire si elle est déjà installée ;
# 2. télécharge ses fichiers et vérifie leurs empreintes (SHA256SUMS) ;
# 3. installe le nouveau serveur, le redémarre, et revient à l'ancien s'il ne répond pas ;
# 4. met à jour le site, les téléchargements et les fichiers de mise à jour de l'appli
#    (latest.json en dernier : une appli ne voit jamais une version dont les fichiers manquent).
#
# Jeton GitHub (lecture seule, ce dépôt uniquement) : /etc/papote/github-token
# Clé publique de signature des Releases : /etc/papote/release.pub, OBLIGATOIRE (installée à la main,
# hors GitHub). Sans elle, ou si SHA256SUMS n'est pas signé par la clé privée correspondante, rien n'est
# installé. Une version plus ancienne que celle en place est refusée (pas de retour arrière imposé).
set -euo pipefail

REPO="${PAPOTE_REPO:-db25658/ploc-chat}"
# (les variables ci-dessous ne servent qu'aux tests ; en production, les valeurs par défaut)
API="${PAPOTE_API:-https://api.github.com}"
TOKEN_FILE="${PAPOTE_TOKEN_FILE:-/etc/papote/github-token}"
STATE="${PAPOTE_STATE:-/var/lib/papote-update}"
SITE="${PAPOTE_SITE_DIR:-/opt/papote/site}"
BIN="${PAPOTE_BIN:-/usr/local/bin/papote-server}"
HEALTH="${PAPOTE_HEALTH:-http://127.0.0.1:8787/api/health}"
SYSTEMCTL="${PAPOTE_SYSTEMCTL:-systemctl}"
SELF="${PAPOTE_SELF:-/usr/local/sbin/papote-update}"
PROTO="${PAPOTE_PROTO:-=https}"
PUBKEY="${PAPOTE_RELEASE_PUB:-/etc/papote/release.pub}"

log() { echo "[papote-update] $*"; }
[ -s "$TOKEN_FILE" ] || { log "jeton absent ($TOKEN_FILE)"; exit 1; }
openssl pkey -pubin -in "$PUBKEY" -noout 2>/dev/null \
  || { log "clé publique de signature absente ou illisible ($PUBKEY) : aucune mise à jour"; exit 1; }
TOKEN="$(tr -d '[:space:]' < "$TOKEN_FILE")"
api() { curl -fsSL --proto "$PROTO" -H "Authorization: Bearer $TOKEN" -H "X-GitHub-Api-Version: 2022-11-28" "$@"; }

mkdir -p "$STATE"
code="$(curl -s -o /dev/null -w '%{http_code}' --proto "$PROTO" -H "Authorization: Bearer $TOKEN" "$API/repos/$REPO/releases/latest")"
if [ "$code" = 404 ]; then
  # Pas encore de Release publiée (ou jeton sans accès au dépôt : vérifier « Contents : Read-only »)
  if [ "$(curl -s -o /dev/null -w '%{http_code}' --proto "$PROTO" -H "Authorization: Bearer $TOKEN" "$API/repos/$REPO")" = 200 ]; then
    log "aucune Release publiée pour l'instant"; exit 0
  fi
  log "le jeton n'a pas accès au dépôt $REPO (permission Contents : Read-only ?)"; exit 1
fi
[ "$code" = 401 ] && { log "jeton refusé (expiré ou invalide)"; exit 1; }
release="$(api -H "Accept: application/vnd.github+json" "$API/repos/$REPO/releases/latest")"
tag="$(jq -r '.tag_name' <<<"$release")"
[[ "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || { log "tag inattendu : $tag"; exit 1; }
[ "$tag" = "$(cat "$STATE/deployed" 2>/dev/null || true)" ] && exit 0
# Version déjà essayée sans succès : on attend la suivante (pas de redémarrages en boucle)
[ "$tag" = "$(cat "$STATE/failed" 2>/dev/null || true)" ] && exit 0
version="${tag#v}"
deployed="$(cat "$STATE/deployed" 2>/dev/null || true)"
if [ -n "$deployed" ] && [ "$(printf '%s\n%s\n' "${deployed#v}" "$version" | sort -V | tail -1)" != "$version" ]; then
  log "$tag est plus ancienne que $deployed : refusée"; exit 1
fi
log "nouvelle version : $tag"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
fetch() {
  local name="$1" id
  id="$(jq -r --arg n "$name" '.assets[] | select(.name == $n) | .id' <<<"$release")"
  [[ "$id" =~ ^[0-9]+$ ]] || { log "fichier manquant dans la Release : $name"; exit 1; }
  api -H "Accept: application/octet-stream" -o "$work/$name" "$API/repos/$REPO/releases/assets/$id"
}
# Fichiers attendus, et rien d'autre (noms vérifiés : pas de chemin possible)
expected=(SHA256SUMS SHA256SUMS.sig papote-server papote-update.sh site.tar.gz latest.json version.json)
for name in "${expected[@]}"; do fetch "$name"; done
# Noms des deux .exe : ceux que latest.json donne aux applis (Ploc-…, ou Papote-… pour les anciennes Releases).
# Forme imposée : <Nom>-setup-<version>.exe / <Nom>-portable-<version>.exe. Tout est revérifié par SHA256SUMS.
SETUP="$(jq -r '.platforms["windows-x86_64"].url' "$work/latest.json")"; SETUP="${SETUP##*/}"
PORTABLE="$(jq -r '.platforms["windows-x86_64-portable"].url' "$work/latest.json")"; PORTABLE="${PORTABLE##*/}"
[[ "$SETUP" =~ ^([A-Z][a-z]+)-setup-${version//./\\.}\.exe$ ]] || { log "nom d'installeur inattendu : $SETUP"; exit 1; }
NAME="${BASH_REMATCH[1]}"
[ "$PORTABLE" = "$NAME-portable-$version.exe" ] || { log "nom de version portable inattendu : $PORTABLE"; exit 1; }
for name in "$SETUP" "$SETUP.sig" "$PORTABLE" "$PORTABLE.sig"; do fetch "$name"; expected+=("$name"); done
# Signature des empreintes (tout le reste en découle)
openssl pkeyutl -verify -pubin -inkey "$PUBKEY" -rawin -in "$work/SHA256SUMS" -sigfile "$work/SHA256SUMS.sig" >/dev/null 2>&1 \
  || { log "SIGNATURE INVALIDE pour $tag : rien n'est installé"; exit 1; }
log "signature vérifiée"
# Chaque fichier utilisé doit figurer dans SHA256SUMS avec la bonne empreinte. Les fichiers qu'une version
# plus récente ajouterait sont ignorés : un ancien script ne bloque jamais une nouvelle version.
for name in "${expected[@]}"; do
  [[ "$name" = SHA256SUMS || "$name" = SHA256SUMS.sig ]] && continue
  grep -qE "^[0-9a-f]{64}  $(printf '%s' "$name" | sed 's/[.[\*^$]/\\&/g')$" "$work/SHA256SUMS" \
    || { log "empreinte absente pour $name : rien n'est installé"; exit 1; }
done
(cd "$work" && sha256sum --quiet --ignore-missing -c SHA256SUMS) || { log "empreintes incorrectes : rien n'est installé"; exit 1; }
[ "$(jq -r .version "$work/latest.json")" = "$version" ] || { log "latest.json ne correspond pas à $tag"; exit 1; }

# --- serveur, avec retour arrière automatique ---
if ! cmp -s "$work/papote-server" "$BIN"; then
  cp -a "$BIN" "$BIN.prev"
  install -m 0755 "$work/papote-server" "$BIN.new" && mv -f "$BIN.new" "$BIN"
  $SYSTEMCTL restart papote
  ok=0
  for _ in $(seq 1 20); do curl -fsS "$HEALTH" >/dev/null 2>&1 && { ok=1; break; }; sleep 1; done
  if [ "$ok" != 1 ]; then
    log "le nouveau serveur ne répond pas : retour à l'ancien"
    mv -f "$BIN.prev" "$BIN"; $SYSTEMCTL restart papote
    echo "$tag" > "$STATE/failed"; exit 1
  fi
  log "serveur mis à jour"
fi

# --- site (sans toucher aux dossiers de fichiers) ---
mkdir -p "$work/site" "$SITE/telecharger" "$SITE/maj"
tar -xzf "$work/site.tar.gz" -C "$work/site" --no-same-owner
find "$SITE" -mindepth 1 -maxdepth 1 ! -name telecharger ! -name maj -exec rm -rf {} +
cp -r "$work/site/." "$SITE/"

# --- téléchargements et mises à jour : chaque fichier remplacé d'un coup (copie puis renommage) ---
put() { install -m 0644 "$1" "$2.tmp" && mv -f "$2.tmp" "$2"; }
for f in "$SETUP" "$SETUP.sig" "$PORTABLE" "$PORTABLE.sig"; do
  put "$work/$f" "$SITE/maj/$f"
done
put "$work/$SETUP" "$SITE/telecharger/$NAME-setup.exe"
put "$work/$PORTABLE" "$SITE/telecharger/$NAME-portable.exe"
put "$work/version.json" "$SITE/telecharger/version.json"
put "$work/latest.json" "$SITE/maj/latest.json"
# anciennes versions de maj/ et anciens noms de telecharger/ : on ne garde que la courante
find "$SITE/maj" -maxdepth 1 -type f \( -name 'Papote-*' -o -name 'Ploc-*' \) \
  ! -name "$SETUP" ! -name "$SETUP.sig" ! -name "$PORTABLE" ! -name "$PORTABLE.sig" -delete
find "$SITE/telecharger" -maxdepth 1 -type f -name '*-*.exe' ! -name "$NAME-setup.exe" ! -name "$NAME-portable.exe" -delete
[ "$(id -u)" = 0 ] && chown -R root:root "$SITE"
chmod -R u=rwX,go=rX "$SITE"

echo "$tag" > "$STATE/deployed"
log "version $tag en ligne"

# --- ce script lui-même (vérifié comme le reste ; remplacé d'un coup, sans gêner l'exécution en cours) ---
if ! cmp -s "$work/papote-update.sh" "$SELF" && bash -n "$work/papote-update.sh"; then
  install -m 0755 "$work/papote-update.sh" "$SELF.new" && mv -f "$SELF.new" "$SELF"
  log "script de mise à jour mis à jour"
fi
