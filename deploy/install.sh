#!/usr/bin/env bash
# Installe (ou met à jour) le serveur Papote dans un conteneur Debian 13.
# À lancer en root DANS le conteneur :
#   bash install.sh /root/papote-server.tar.gz
#
# Ce que fait le script :
#   1. installe les outils de compilation et Rust (dans /opt/rust, hors du dossier de root) ;
#   2. décompresse le code dans /opt/papote/src et compile le serveur en version optimisée ;
#   3. met à jour le site public (/opt/papote/site, les .exe déjà en ligne sont gardés) ;
#      crée l'utilisateur système « papote » (sans shell, sans mot de passe) et son dossier /var/lib/papote ;
#   4. installe et démarre le service systemd « papote » ;
#   5. vérifie que le serveur répond.
# Relancer le script avec un nouveau paquet = mise à jour (la base de données est conservée).
set -euo pipefail

ARCHIVE="${1:-/root/papote-server.tar.gz}"
[ -f "$ARCHIVE" ] || { echo "Paquet introuvable : $ARCHIVE" >&2; exit 1; }

echo "==> 1/5 Outils de compilation"
apt-get update -qq
DEBIAN_FRONTEND=noninteractive apt-get install -y -qq build-essential pkg-config curl ca-certificates >/dev/null

echo "==> 2/5 Rust"
export RUSTUP_HOME=/opt/rust/rustup CARGO_HOME=/opt/rust/cargo
export PATH=/opt/rust/cargo/bin:$PATH
if [ ! -x /opt/rust/cargo/bin/cargo ]; then
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --no-modify-path
else
  rustup update stable >/dev/null
fi

echo "==> 3/5 Compilation (plusieurs minutes la première fois)"
rm -rf /opt/papote/src
mkdir -p /opt/papote/src
tar -xzf "$ARCHIVE" -C /opt/papote/src
cd /opt/papote/src/server
# Dossier de compilation hors des sources (qui sont remplacées à chaque mise à jour) : seules les
# parties modifiées sont recompilées, pas toutes les dépendances.
export CARGO_TARGET_DIR=/opt/papote/target
cargo build --release --locked
install -m 0755 "$CARGO_TARGET_DIR/release/papote-server" /usr/local/bin/papote-server

echo "==> 4/5 Site public, utilisateur et service"
# Le site (index.html…) est remplacé à chaque mise à jour ; les .exe de telecharger/ sont conservés.
install -d -m 0755 /opt/papote/site /opt/papote/site/telecharger
if [ -d /opt/papote/src/site ]; then
  find /opt/papote/site -mindepth 1 -maxdepth 1 ! -name telecharger -exec rm -rf {} +
  cp -r /opt/papote/src/site/. /opt/papote/site/
  chown -R root:root /opt/papote/site
  chmod -R u=rwX,go=rX /opt/papote/site
fi
id papote >/dev/null 2>&1 || useradd --system --home-dir /var/lib/papote --create-home --shell /usr/sbin/nologin papote
install -d -o papote -g papote -m 0700 /var/lib/papote
install -m 0644 /opt/papote/src/deploy/papote.service /etc/systemd/system/papote.service
systemctl daemon-reload
systemctl enable papote >/dev/null
systemctl restart papote

echo "==> 5/5 Vérification"
for _ in 1 2 3 4 5 6 7 8 9 10; do
  if curl -fsS http://127.0.0.1:8787/api/health >/dev/null 2>&1; then
    echo "OK : le serveur Papote répond sur le port 8787."
    curl -fsS -o /dev/null http://127.0.0.1:8787/ && echo "OK : le site public répond." || echo "Attention : le site public ne répond pas." >&2
    ls -l /opt/papote/site/telecharger/ 2>/dev/null | grep -i '\.exe$' || echo "(aucun .exe en ligne pour l'instant)"
    systemctl --no-pager --lines=3 status papote | head -5
    exit 0
  fi
  sleep 1
done
echo "ERREUR : le serveur ne répond pas. Journal :" >&2
journalctl -u papote --no-pager -n 30 >&2
exit 1
