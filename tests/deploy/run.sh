#!/usr/bin/env bash
# End-to-end test of the server deployment scripts on a "fresh VPS":
# an Ubuntu 24.04 container with systemd as PID 1 (privileged, host kernel).
#
#   sudo tests/deploy/run.sh [release.tar.gz]
#
# Covers: dry-run changes nothing; install; hardened services start; client
# handshake and tunnel data path through the installed node; idempotent
# re-install keeps configuration; the Nyqorix portal added with --portal
# (no domain: local site, long polling) against a mock Telegram Bot API
# (portal/server/examples/mock_telegram.rs, run inside the container — the
# test needs no network and no real bot): service, sandbox, /healthz,
# landing page, bot replies, owner-only admin sign-in through a one-time
# link from the CLI, token rotation; backup → change → restore (portal
# database included); update; failed update rolls back automatically;
# manual rollback; the portal with --domain (Caddy installed from the Ubuntu
# archive in front of it, bot in webhook mode; no real DNS, so no
# certificate); uninstall keeps data and gives Caddy back its Caddyfile;
# purge.
# Results: benchmarks/results/<run>/deploy-checks.jsonl
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"
[ "$(id -u)" = 0 ] || { echo "run as root (client TUN, docker)"; exit 1; }
ARCHIVE=${1:-}
if [ -z "$ARCHIVE" ]; then ARCHIVE=$(scripts/release.sh | tail -1); fi
CLIENT=${NYQORIX_CLIENT:-$ROOT/target/release/nyqorix-client}
[ -x "$CLIENT" ] || cargo build --release --locked -p nyqorix-client
# Static, so it runs in the container whatever the host's libc is.
MOCK_TG=${NYQORIX_MOCK_TELEGRAM:-$ROOT/target/x86_64-unknown-linux-musl/release/examples/mock_telegram}
[ -x "$MOCK_TG" ] || cargo build --release --locked --target x86_64-unknown-linux-musl -p nyqorix-portal --example mock_telegram
RESULTS="${RESULTS_DIR:-$ROOT/benchmarks/results/latest}"
mkdir -p "$RESULTS"
OUT="$RESULTS/deploy-checks.jsonl"
: >"$OUT"
WORK=$(mktemp -d)
PASS=0 FAIL=0
VPS=nyqorix-deploy-vps INET=nyqorix-deploy-inet

log() { printf '[deploy %s] %s\n' "$(date +%H:%M:%S)" "$*" >&2; }
result() {
  jq -cn --arg n "$1" --arg s "$2" --arg d "${3:-}" '{ts: now, check: $n, status: $s, detail: $d}' >>"$OUT"
  if [ "$2" = PASS ]; then PASS=$((PASS + 1)); log "PASS $1"; else FAIL=$((FAIL + 1)); log "FAIL $1 ${3:-}"; fi
}
check() { local n=$1; shift; if "$@" >/dev/null 2>&1; then result "$n" PASS; else result "$n" FAIL; fi; }
vx() { docker exec "$VPS" bash -c "$*"; }
cleanup() {
  if [ "$FAIL" != 0 ]; then
    mkdir -p "$RESULTS/deploy-logs"; cp "$WORK"/*.log "$RESULTS/deploy-logs/" 2>/dev/null || true
    docker exec "$VPS" journalctl -u nyqorix-node -u nyqorix-control -u nyqorix-portal -u mock-telegram --no-pager -n 300 >"$RESULTS/deploy-logs/journal.log" 2>&1 || true
  fi
  pkill -f "nyqorix-client connect --profile $WORK" 2>/dev/null || true
  docker rm -f "$VPS" "$INET" >/dev/null 2>&1 || true
  rm -rf "$WORK"
}
trap cleanup EXIT

log "image"
# Docker Hub rate-limits anonymous pulls (429): retry, then reuse a local image.
built=0
for i in 1 2 3; do
  if docker build -q -t nyqorix-deploy-test tests/deploy >/dev/null; then built=1; break; fi
  sleep $((i * 10))
done
[ $built = 1 ] || docker image inspect nyqorix-deploy-test >/dev/null 2>&1 || { log "cannot build the test image"; exit 1; }
docker rm -f "$VPS" "$INET" >/dev/null 2>&1 || true
docker run -d --name "$VPS" --privileged --cgroupns=host -v /sys/fs/cgroup:/sys/fs/cgroup:rw \
  --tmpfs /run --tmpfs /run/lock nyqorix-deploy-test >/dev/null
docker run -d --name "$INET" nyqorix-deploy-test sleep infinity >/dev/null
for _ in $(seq 1 30); do vx 'systemctl is-system-running 2>/dev/null' | grep -qE 'running|degraded' && break; sleep 1; done
VIP=$(docker inspect "$VPS" | jq -r '.[0].NetworkSettings.Networks[].IPAddress' | head -1)
TIP=$(docker inspect "$INET" | jq -r '.[0].NetworkSettings.Networks[].IPAddress' | head -1)
NAME=$(basename "$ARCHIVE" .tar.gz)
docker cp "$ARCHIVE" "$VPS:/root/"
vx "cd /root && tar xzf $NAME.tar.gz"
INST="cd /root/$NAME && ./deploy/install.sh --yes --public-host 203.0.113.10 --server-id vps-1 --country NL --experimental"

# --- dry run -------------------------------------------------------------------------
vx "cd /root/$NAME && ./deploy/install.sh --dry-run --yes --public-host 203.0.113.10" >"$WORK/dry.log" 2>&1 || true
check "dry-run prints a plan" grep -q "План установки" "$WORK/dry.log"
check "dry-run changes nothing" vx '! test -e /etc/nyqorix && ! test -e /opt/nyqorix && ! test -e /etc/sysctl.d/90-nyqorix.conf'
# The portal with a public domain: only planned here (a certificate needs a
# real domain); the path through the Caddy step must work and touch nothing.
OWNER=100000001 ANNA=100000002 SITE=http://127.0.0.1:8090
printf '123456789:AAMockBotTokenForTheDeploymentTest\n' >"$WORK/bot.token"
docker cp "$WORK/bot.token" "$VPS:/root/bot.token"
vx "chmod 600 /root/bot.token && cd /root/$NAME && ./deploy/install.sh --dry-run --yes --public-host 203.0.113.10 --portal --bot-token-file /root/bot.token --owner $OWNER --domain vpn.example.com" >"$WORK/dry-portal.log" 2>&1 || true
check "dry-run with --portal --domain plans Caddy and webhook, changes nothing" bash -c "grep -q 'https://vpn.example.com — Caddy' '$WORK/dry-portal.log' && grep -q 'webhook https://vpn.example.com/tg/webhook' '$WORK/dry-portal.log' && grep -q 'dry-run. write /etc/caddy/Caddyfile' '$WORK/dry-portal.log' && grep -q 'dry-run завершён' '$WORK/dry-portal.log' && docker exec $VPS bash -c '! test -e /etc/nyqorix && ! test -e /etc/caddy && ! id nyqorix-portal'"

# --- install -------------------------------------------------------------------------
vx "$INST" >"$WORK/install.log" 2>&1 && result "install completes" PASS || result "install completes" FAIL "$(tail -5 "$WORK/install.log")"
check "control plane service active" vx 'systemctl is-active nyqorix-control'
check "node service active" vx 'systemctl is-active nyqorix-node'
check "node runs as unprivileged user" vx '[ "$(ps -o user= -p $(systemctl show -p MainPID --value nyqorix-node))" = nyqorix ]'
check "admin API bound to loopback only" vx 'ss -ltn "sport = :7800" | grep -q "127.0.0.1:7800" && ! ss -ltn "sport = :7800" | grep -q "0.0.0.0:7800"'
check "secrets are mode 0600" vx '[ "$(stat -c %a /etc/nyqorix/admin.token /etc/nyqorix/node.token /etc/nyqorix/keys/* | sort -u)" = 600 ]'
check "nftables table installed" vx 'nft list table inet nyqorix'
check "first backup created" vx 'test -s "$(cat /var/backups/nyqorix/LATEST)"'
score=$(vx 'systemd-analyze security nyqorix-node.service 2>/dev/null | tail -1 | grep -oE "[0-9]+\.[0-9]+"' || echo 10)
awk -v s="$score" 'BEGIN{exit !(s < 4.0)}' && result "node unit hardening (systemd exposure $score)" PASS || result "node unit hardening (systemd exposure $score)" FAIL

# --- client through the installed node ------------------------------------------------------
vx 'nyqctl --json device add "deploy test" --no-qr' | jq --arg h "$VIP" '.profile | .servers[0].host = $h' >"$WORK/p.json"
chmod 600 "$WORK/p.json"
sleep 7 # node poll interval
"$CLIENT" probe --profile "$WORK/p.json" --experimental --json >"$WORK/probe.json" 2>/dev/null || true
for t in nqx-quic nqx-tls; do
  check "$t handshake with installed node" jq -e --arg t "$t" '.report.probes[] | select(.key.transport == $t and .outcome == "ok")' "$WORK/probe.json"
done
if vx 'ip link show wg0' >/dev/null 2>&1; then
  check "wireguard handshake with installed node" jq -e '.report.probes[] | select(.key.transport == "wireguard" and .outcome == "ok")' "$WORK/probe.json"
fi
"$CLIENT" connect --profile "$WORK/p.json" --transport nqx-quic --tun avdt0 --route "$TIP/32" >"$WORK/client.log" 2>&1 &
CPID=$!
check "tunnel data path through NAT (ping)" bash -c "for i in \$(seq 1 20); do ping -c1 -W1 $TIP && exit 0; sleep 0.5; done; exit 1"
# Sessions reach the control plane with the node's next report (≤ 5 s).
check "session listed by nyqctl" bash -c "for i in \$(seq 1 20); do docker exec $VPS nyqctl sessions | grep -q nqx-quic && exit 0; sleep 0.5; done; exit 1"
kill "$CPID" 2>/dev/null; wait "$CPID" 2>/dev/null || true
check "client restored routes" bash -c "! ip route get $TIP | grep -q avdt0"

# --- idempotent re-install ---------------------------------------------------------------
before=$(vx 'sha256sum /etc/nyqorix/*.toml /etc/nyqorix/*.token /etc/nyqorix/keys/*')
vx "$INST" >"$WORK/install2.log" 2>&1 && result "re-install completes" PASS || result "re-install completes" FAIL
after=$(vx 'sha256sum /etc/nyqorix/*.toml /etc/nyqorix/*.token /etc/nyqorix/keys/*')
check "re-install keeps configuration, tokens and keys" test "$before" = "$after"

# --- the portal: bot + website, no domain ------------------------------------------------------
# A Bot API stand-in inside the "VPS"; the portal is pointed at it with
# --bot-api-url (an installer option for own Bot API servers).
docker cp "$MOCK_TG" "$VPS:/usr/local/bin/mock-telegram"
vx 'systemd-run --quiet --unit=mock-telegram /usr/local/bin/mock-telegram --token-file /root/bot.token --api-file /run/mock-telegram.api --control 127.0.0.1:18081'
for _ in $(seq 1 50); do vx 'test -s /run/mock-telegram.api' && break; sleep 0.2; done
TG_API=$(vx 'cat /run/mock-telegram.api')
PINST="$INST --portal --bot-token-file /root/bot.token --owner $OWNER --bot-api-url $TG_API"
vx "$PINST" >"$WORK/portal-install.log" 2>&1 && result "portal install (--portal, no domain) completes" PASS ||
  result "portal install (--portal, no domain) completes" FAIL "$(tail -5 "$WORK/portal-install.log")"
check "portal service active" vx 'systemctl is-active nyqorix-portal'
check "portal runs as its own unprivileged user" vx '[ "$(ps -o user= -p $(systemctl show -p MainPID --value nyqorix-portal))" = nyqorix-portal ]'
check "portal /healthz on 127.0.0.1:8090" vx "curl -fsS $SITE/healthz | grep -q '\"ok\"'"
check "portal bound to loopback only, nothing exposed (no 80/443)" vx 'ss -ltn "sport = :8090" | grep -q "127.0.0.1:8090" && ! ss -ltn | grep -qE "(0\.0\.0\.0|\*|\[::\]):(8090|80|443) "'
check "landing page served" vx "curl -fsS $SITE/ | grep -q 'Nyqorix VPN'"
check "portal secrets 0600, owned by nyqorix-portal" vx '[ "$(stat -c "%a %U" /etc/nyqorix/portal/* | sort -u)" = "600 nyqorix-portal" ] && [ "$(stat -c "%a %U:%G" /etc/nyqorix/portal.toml)" = "640 root:nyqorix-portal" ]'
check "control plane token: same value in two 0600 files, one per service user" vx '[ "$(stat -c "%a %U" /etc/nyqorix/portal.token)" = "600 nyqorix" ] && cmp -s /etc/nyqorix/portal.token /etc/nyqorix/portal/control.token && grep -q "^portal_token_file = \"/etc/nyqorix/portal.token\"" /etc/nyqorix/control.toml'
check "portal sees only its own files in /etc/nyqorix" vx '[ "$(ls -A /proc/$(systemctl show -p MainPID --value nyqorix-portal)/root/etc/nyqorix | sort | tr "\n" " ")" = "portal portal.toml " ]'
score=$(vx 'systemd-analyze security nyqorix-portal.service 2>/dev/null | tail -1 | grep -oE "[0-9]+\.[0-9]+"' || echo 10)
awk -v s="$score" 'BEGIN{exit !(s <= 2.5)}' && result "portal unit hardening (systemd exposure $score)" PASS || result "portal unit hardening (systemd exposure $score)" FAIL
vx "curl -fsS -X POST '127.0.0.1:18081/push?user=$ANNA&name=Anna&text=/start'" >/dev/null 2>&1 || true
check "bot answers /start over long polling" bash -c "for i in \$(seq 1 50); do docker exec $VPS curl -fsS '127.0.0.1:18081/calls?method=sendMessage&chat=$ANNA' | jq -e 'map(select(.ok)) | length > 0' && exit 0; sleep 0.2; done; exit 1"

# portal_sign_in <one-time link> <expected redirect> → prints the session
# cookie: the «Войти» page, then its form (POST /auth/link, same Origin).
portal_sign_in() {
  local url=$1 to=$2 page hdr
  # Whole outputs into variables: `vx … | grep -q` could fail with SIGPIPE
  # under pipefail.
  page=$(vx "curl -fsS '$url'") || return 1
  [[ "$page" == *Войти* ]] || return 1
  hdr=$(vx "curl -sS -o /dev/null -D - -X POST -H 'Origin: $SITE' --data-urlencode 't=${url#*t=}' $SITE/auth/link" | tr -d '\r')
  grep -qix "location: $to" <<<"$hdr" || return 1
  sed -n 's/^[Ss]et-[Cc]ookie: \(nq_session=[^;]*\).*/\1/p' <<<"$hdr" | grep -v '^nq_session=$' | head -1 || true
}
page_status() { vx "curl -s -o /dev/null -w '%{http_code}' -H 'Cookie: $1' $SITE$2"; }
ADMIN_COOKIE=$(portal_sign_in "$(vx "nyqorix-portal login-link --admin $OWNER" 2>/dev/null | tail -1)" /admin || true)
check "owner signs in to the admin panel with a one-time link from the CLI" test "$(page_status "$ADMIN_COOKIE" /admin)" = 200
check "admin panel lists the server through the control plane (portal token)" bash -c "docker exec $VPS curl -fsS -H 'Cookie: $ADMIN_COOKIE' $SITE/admin/servers | grep -q vps-1"
check "no admin link for a non-owner" vx "! nyqorix-portal login-link --admin $ANNA"
ANNA_COOKIE=$(portal_sign_in "$(vx "nyqorix-portal login-link $ANNA" 2>/dev/null | tail -1)" /cabinet || true)
check "non-owner: cabinet works, admin panel answers 403" bash -c "[ \"\$(docker exec $VPS curl -s -o /dev/null -w '%{http_code}' -H 'Cookie: $ANNA_COOKIE' $SITE/cabinet)\" = 200 ] && [ \"\$(docker exec $VPS curl -s -o /dev/null -w '%{http_code}' -H 'Cookie: $ANNA_COOKIE' $SITE/admin)\" = 403 ]"
before=$(vx 'sha256sum /etc/nyqorix/portal.toml /etc/nyqorix/portal/* /etc/nyqorix/portal.token /etc/nyqorix/control.toml' || true)
vx "$PINST" >"$WORK/portal-install2.log" 2>&1 && result "portal re-install completes" PASS || result "portal re-install completes" FAIL
after=$(vx 'sha256sum /etc/nyqorix/portal.toml /etc/nyqorix/portal/* /etc/nyqorix/portal.token /etc/nyqorix/control.toml' || true)
check "portal re-install keeps its configuration and secrets" test "$before" = "$after"
old_token=$(vx 'sha256sum </etc/nyqorix/portal.token' || true)
vx '/opt/nyqorix/current/deploy/portal-token.sh rotate --yes' >"$WORK/rotate.log" 2>&1 || true
check "token rotation rewrites both files" vx "[ \"\$(sha256sum </etc/nyqorix/portal.token)\" != '$old_token' ] && /opt/nyqorix/current/deploy/portal-token.sh check"
check "portal reaches the control plane after rotation" bash -c "docker exec $VPS curl -fsS -H 'Cookie: $ADMIN_COOKIE' $SITE/admin/servers | grep -q vps-1"
check "healthcheck covers the portal" bash -c "docker exec $VPS /opt/nyqorix/current/deploy/healthcheck.sh 2>&1 | grep -q 'nyqorix-portal.service работает'"

# --- backup / restore ----------------------------------------------------------------------
vx '/opt/nyqorix/current/deploy/backup.sh --quiet'
check "backup holds portal.db and the portal's settings" vx 'd=$(mktemp -d); gpg --batch -q --pinentry-mode loopback --passphrase-file /etc/nyqorix/backup.pass -d "$(cat /var/backups/nyqorix/LATEST)" | tar -C "$d" -xz && test -s "$d/nyqorix/portal.db" && tar -tf "$d/nyqorix/etc.tar" | grep -qx etc/nyqorix/portal.toml && tar -tf "$d/nyqorix/etc.tar" | grep -qx etc/nyqorix/portal/bot.token; rc=$?; rm -rf "$d"; exit $rc'
vx 'systemctl stop nyqorix-portal && rm -f /var/lib/nyqorix-portal/portal.db* && systemctl start nyqorix-portal'
id=$(vx 'nyqctl --json device list' | jq -r '.[0].id // .[0].device.id')
vx "nyqctl device revoke $id" >/dev/null
check "device revoked before restore" vx "nyqctl --json device list | grep -q revoked_at.*[0-9]"
vx '/opt/nyqorix/current/deploy/restore.sh "$(cat /var/backups/nyqorix/LATEST)" --yes' >"$WORK/restore.log" 2>&1 || true
check "restore brings the device back" vx "nyqctl device list | grep -q 'активно'"
check "services healthy after restore" vx 'systemctl is-active nyqorix-node nyqorix-control'
check "restore brings back the portal database" vx "systemctl is-active nyqorix-portal && [ \"\$(runuser -u nyqorix-portal -- sqlite3 /var/lib/nyqorix-portal/portal.db 'SELECT COUNT(*) FROM users WHERE tg_id IN ($OWNER, $ANNA)')\" = 2 ] && curl -fsS $SITE/healthz"

# --- update / automatic rollback / manual rollback --------------------------------------------
mk() { # mk <version> [broken]
  local d="$WORK/rel/nyqorix-$1-x86_64"
  rm -rf "$d"; mkdir -p "$WORK/rel"; tar -C "$WORK/rel" -xzf "$ARCHIVE"; mv "$WORK/rel/$NAME" "$d"
  echo "$1" >"$d/VERSION"
  if [ "${2:-}" = broken ]; then
    mv "$d/bin/nyqorix-node" "$d/bin/nyqorix-node.real"
    printf '#!/bin/sh\nfor a in "$@"; do [ "$a" = run ] && exit 1; done\nexec "$(dirname "$0")/nyqorix-node.real" "$@"\n' >"$d/bin/nyqorix-node"
    chmod +x "$d/bin/nyqorix-node"
  fi
  tar -C "$WORK/rel" -czf "$d.tar.gz" "$(basename "$d")"
  (cd "$WORK/rel" && sha256sum "$(basename "$d").tar.gz" >"$(basename "$d").tar.gz.sha256")
  docker cp "$d.tar.gz" "$VPS:/root/"; docker cp "$d.tar.gz.sha256" "$VPS:/root/"
}
mk 9.9.0-next; mk 9.9.1-broken broken
vx '/opt/nyqorix/current/deploy/update.sh /root/nyqorix-9.9.0-next-x86_64.tar.gz --yes' >"$WORK/upd.log" 2>&1 || true
check "update switches version" vx '[ "$(readlink /opt/nyqorix/current)" = /opt/nyqorix/releases/9.9.0-next ]'
check "portal restarted on the new release" vx '[ "$(readlink /proc/$(systemctl show -p MainPID --value nyqorix-portal)/exe)" = /opt/nyqorix/releases/9.9.0-next/bin/nyqorix-portal ] && curl -fsS http://127.0.0.1:8090/healthz'
vx '/opt/nyqorix/current/deploy/update.sh /root/nyqorix-9.9.1-broken-x86_64.tar.gz --yes' >"$WORK/upd2.log" 2>&1 || true
check "failed update rolls back automatically" vx '[ "$(readlink /opt/nyqorix/current)" = /opt/nyqorix/releases/9.9.0-next ] && systemctl is-active nyqorix-node'
vx '/opt/nyqorix/current/deploy/rollback.sh --yes' >"$WORK/rb.log" 2>&1 || true
check "manual rollback returns to the installed release" vx "[ \"\$(cat /opt/nyqorix/current/VERSION)\" = \"\$(cat /root/$NAME/VERSION)\" ] && systemctl is-active nyqorix-node"
check "portal healthy after failed update and rollback" vx 'systemctl is-active nyqorix-portal && curl -fsS http://127.0.0.1:8090/healthz'

# --- the portal with a domain: Caddy in front ---------------------------------------------------
# No real DNS here, so no certificate: the checks stop at Caddy's own HTTP
# side (redirect to HTTPS) and the portal's webhook mode.
vx "$PINST --domain vpn.example.com" >"$WORK/portal-domain.log" 2>&1 && result "portal with --domain (Caddy) completes" PASS ||
  result "portal with --domain (Caddy) completes" FAIL "$(tail -5 "$WORK/portal-domain.log")"
check "Caddy fronts the site: HTTP redirects to https://<domain>" vx '[ "$(curl -s -o /dev/null -w "%{http_code} %{redirect_url}" -H "Host: vpn.example.com" http://127.0.0.1/cabinet)" = "308 https://vpn.example.com/cabinet" ] && grep -q "reverse_proxy 127.0.0.1:8090" /etc/caddy/Caddyfile && test -f /etc/caddy/Caddyfile.before-nyqorix'
check "bot switched to webhook" bash -c "for i in \$(seq 1 50); do docker exec $VPS curl -fsS '127.0.0.1:18081/calls?method=setWebhook' | jq -e 'map(select(.ok)) | length > 0' && exit 0; sleep 0.2; done; exit 1"
check "portal in webhook mode, still on loopback only" vx 'grep -q "^public_url = \"https://vpn.example.com\"" /etc/nyqorix/portal.toml && grep -q "^mode = \"webhook\"" /etc/nyqorix/portal.toml && test -s /etc/nyqorix/portal/webhook.secret && [ "$(curl -s -o /dev/null -w %{http_code} -X POST -d {} http://127.0.0.1:8090/tg/webhook)" = 401 ] && ss -ltn "sport = :8090" | grep -q 127.0.0.1:8090'

# --- uninstall -------------------------------------------------------------------------------
vx '/opt/nyqorix/current/deploy/uninstall.sh --yes' >/dev/null 2>&1 || true
check "uninstall removes services and firewall table" vx '! systemctl cat nyqorix-node >/dev/null 2>&1 && ! nft list table inet nyqorix >/dev/null 2>&1 && ! test -e /opt/nyqorix'
check "uninstall keeps keys and database" vx 'test -s /var/lib/nyqorix/control.db && ls /etc/nyqorix/keys | grep -q .'
check "uninstall removes the portal service, keeps its data" vx '! systemctl cat nyqorix-portal >/dev/null 2>&1 && ! ss -ltn | grep -q ":8090 " && test -s /var/lib/nyqorix-portal/portal.db && test -s /etc/nyqorix/portal.toml'
check "uninstall gives Caddy back the Caddyfile it had" vx 'test -f /etc/caddy/Caddyfile && ! grep -q nyqorix-portal /etc/caddy/Caddyfile && ! test -e /etc/caddy/Caddyfile.before-nyqorix'
vx "cd /root/$NAME && ./deploy/uninstall.sh --purge --yes" >/dev/null 2>&1 || true
check "purge removes everything" vx '! test -e /etc/nyqorix && ! test -e /var/lib/nyqorix && ! id nyqorix'
check "purge removes the portal user and data" vx '! test -e /var/lib/nyqorix-portal && ! id nyqorix-portal'

log "done: $PASS passed, $FAIL failed ($OUT)"
[ "$FAIL" = 0 ]
