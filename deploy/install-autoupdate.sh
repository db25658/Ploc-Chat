#!/usr/bin/env bash
# Active la mise à jour automatique dans le conteneur (une seule fois, en root).
#   bash install-autoupdate.sh
# Le jeton GitHub (lecture seule) est demandé s'il n'est pas déjà en place : colle-le puis Entrée.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
DEBIAN_FRONTEND=noninteractive apt-get install -y -qq jq curl ca-certificates openssl >/dev/null
install -m 0755 "$here/papote-update.sh" /usr/local/sbin/papote-update
install -m 0644 "$here/papote-update.service" /etc/systemd/system/papote-update.service
install -m 0644 "$here/papote-update.timer" /etc/systemd/system/papote-update.timer
install -d -m 0700 /etc/papote
if [ ! -s /etc/papote/github-token ]; then
  read -rsp "Jeton GitHub (lecture seule) : " t; echo
  ( umask 077; printf '%s\n' "$t" > /etc/papote/github-token )
fi
chmod 600 /etc/papote/github-token
# Clé publique de signature des Releases : obligatoire, fournie à la main (jamais téléchargée depuis GitHub)
if ! openssl pkey -pubin -in /etc/papote/release.pub -noout 2>/dev/null; then
  echo "Colle la clé publique de signature (de -----BEGIN PUBLIC KEY----- à -----END PUBLIC KEY-----) :"
  pem=""; while IFS= read -r l; do pem+="$l"$'\n'; [[ "$l" == "-----END PUBLIC KEY-----" ]] && break; done
  printf '%s' "$pem" > /etc/papote/release.pub
  openssl pkey -pubin -in /etc/papote/release.pub -noout || { echo "Clé invalide."; rm -f /etc/papote/release.pub; exit 1; }
fi
chmod 644 /etc/papote/release.pub
systemctl daemon-reload
systemctl enable --now papote-update.timer
echo "OK. Premier essai :"
systemctl start papote-update.service || true
journalctl -u papote-update -n 20 --no-pager
