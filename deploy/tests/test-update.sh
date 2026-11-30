#!/usr/bin/env bash
# Tests de papote-update.sh contre une fausse API GitHub locale (aucun accès réseau, rien en production).
#   bash deploy/tests/test-update.sh
set -uo pipefail
here="$(cd "$(dirname "$0")" && pwd)"; script="$here/../papote-update.sh"
T="$(mktemp -d)"; trap 'kill $srv 2>/dev/null; rm -rf "$T"' EXIT
cd "$T"; mkdir -p site/telecharger site/maj state bin srv; echo old > bin/srv; echo tok > token
openssl genpkey -algorithm ed25519 -out k.pem 2>/dev/null; openssl pkey -in k.pem -pubout -out pub.pem
port=$((20000 + RANDOM % 20000)); (cd srv && exec python3 -m http.server "$port" >/dev/null 2>&1) & srv=$!; sleep 1
fails=0
run(){ PAPOTE_REPO=o/r PAPOTE_API=http://127.0.0.1:$port PAPOTE_TOKEN_FILE=$T/token PAPOTE_STATE=$T/state \
  PAPOTE_SITE_DIR=$T/site PAPOTE_BIN=$T/bin/srv PAPOTE_HEALTH=http://127.0.0.1:$port/ PAPOTE_SYSTEMCTL=true \
  PAPOTE_SELF=$T/bin/self PAPOTE_PROTO==http PAPOTE_RELEASE_PUB=$1 bash "$script" >/dev/null 2>&1; echo $?; }
rel(){ rm -rf "$T/srv/repos"; python3 "$here/fake_release.py" "$T" "$1" Ploc "$script"; }
asset(){ python3 -c "import json,sys;print([a['id'] for a in json.load(open('$T/srv/repos/o/r/releases/latest'))['assets'] if a['name']==sys.argv[1]][0])" "$1"; }
check(){ if [ "$2" = "$3" ]; then echo "ok   $1"; else echo "ÉCHEC $1 (attendu $3, obtenu $2)"; fails=$((fails+1)); fi; }
untouched(){ [ "$(cat bin/srv)" = old ] && [ ! -e state/deployed ] && echo y || echo n; }

rel 0.4.7; check "clé absente : refus" "$(run "$T/absente.pem")" 1; check "clé absente : rien installé" "$(untouched)" y
echo "0000  x" >> "srv/repos/o/r/releases/assets/$(asset SHA256SUMS)"
check "SHA256SUMS modifié : refus" "$(run "$T/pub.pem")" 1; check "SHA256SUMS modifié : rien installé" "$(untouched)" y
rel 0.4.7; printf 'X' >> "srv/repos/o/r/releases/assets/$(asset papote-server)"
check "binaire modifié : refus" "$(run "$T/pub.pem")" 1; check "binaire modifié : rien installé" "$(untouched)" y
rel 0.4.7; python3 - "$T" <<'PY'
import json,sys;p=sys.argv[1]+'/srv/repos/o/r/releases/latest';d=json.load(open(p))
d['assets']=[a for a in d['assets'] if a['name']!='SHA256SUMS.sig'];json.dump(d,open(p,'w'))
PY
check "signature absente : refus" "$(run "$T/pub.pem")" 1; check "signature absente : rien installé" "$(untouched)" y
rel 0.4.7; check "Release signée : installée" "$(run "$T/pub.pem")" 0; check "version notée" "$(cat state/deployed)" v0.4.7
rel 0.4.6; check "version plus ancienne : refus" "$(run "$T/pub.pem")" 1; check "version en place inchangée" "$(cat state/deployed)" v0.4.7
[ "$fails" = 0 ] && echo "Tous les tests passent." || { echo "$fails échec(s)"; exit 1; }
