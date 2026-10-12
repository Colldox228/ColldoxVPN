#!/usr/bin/env bash
# End-to-end test of the server deployment scripts on a "fresh VPS":
# an Ubuntu 24.04 container with systemd as PID 1 (privileged, host kernel).
#
#   sudo tests/deploy/run.sh [release.tar.gz]
#
# Covers: dry-run changes nothing; install; hardened services start; client
# handshake and tunnel data path through the installed node; idempotent
# re-install keeps configuration; backup → change → restore; update; failed
# update rolls back automatically; manual rollback; uninstall keeps data;
# purge. Results: benchmarks/results/<run>/deploy-checks.jsonl
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"
[ "$(id -u)" = 0 ] || { echo "run as root (client TUN, docker)"; exit 1; }
ARCHIVE=${1:-}
if [ -z "$ARCHIVE" ]; then ARCHIVE=$(scripts/release.sh | tail -1); fi
CLIENT=${AETHER_CLIENT:-$ROOT/target/release/aether-client}
[ -x "$CLIENT" ] || cargo build --release --locked -p aether-client
RESULTS="${RESULTS_DIR:-$ROOT/benchmarks/results/latest}"
mkdir -p "$RESULTS"
OUT="$RESULTS/deploy-checks.jsonl"
: >"$OUT"
WORK=$(mktemp -d)
PASS=0 FAIL=0
VPS=aether-deploy-vps INET=aether-deploy-inet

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
    docker exec "$VPS" journalctl -u aether-node -u aether-control --no-pager -n 200 >"$RESULTS/deploy-logs/journal.log" 2>&1 || true
  fi
  pkill -f "aether-client connect --profile $WORK" 2>/dev/null || true
  docker rm -f "$VPS" "$INET" >/dev/null 2>&1 || true
  rm -rf "$WORK"
}
trap cleanup EXIT

log "image"
# Docker Hub rate-limits anonymous pulls (429): retry, then reuse a local image.
built=0
for i in 1 2 3; do
  if docker build -q -t aether-deploy-test tests/deploy >/dev/null; then built=1; break; fi
  sleep $((i * 10))
done
[ $built = 1 ] || docker image inspect aether-deploy-test >/dev/null 2>&1 || { log "cannot build the test image"; exit 1; }
docker rm -f "$VPS" "$INET" >/dev/null 2>&1 || true
docker run -d --name "$VPS" --privileged --cgroupns=host -v /sys/fs/cgroup:/sys/fs/cgroup:rw \
  --tmpfs /run --tmpfs /run/lock aether-deploy-test >/dev/null
docker run -d --name "$INET" aether-deploy-test sleep infinity >/dev/null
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
check "dry-run changes nothing" vx '! test -e /etc/aethervpn && ! test -e /opt/aethervpn && ! test -e /etc/sysctl.d/90-aethervpn.conf'

# --- install -------------------------------------------------------------------------
vx "$INST" >"$WORK/install.log" 2>&1 && result "install completes" PASS || result "install completes" FAIL "$(tail -5 "$WORK/install.log")"
check "control plane service active" vx 'systemctl is-active aether-control'
check "node service active" vx 'systemctl is-active aether-node'
check "node runs as unprivileged user" vx '[ "$(ps -o user= -p $(systemctl show -p MainPID --value aether-node))" = aethervpn ]'
check "admin API bound to loopback only" vx 'ss -ltn "sport = :7800" | grep -q "127.0.0.1:7800" && ! ss -ltn "sport = :7800" | grep -q "0.0.0.0:7800"'
check "secrets are mode 0600" vx '[ "$(stat -c %a /etc/aethervpn/admin.token /etc/aethervpn/node.token /etc/aethervpn/keys/* | sort -u)" = 600 ]'
check "nftables table installed" vx 'nft list table inet aethervpn'
check "first backup created" vx 'test -s "$(cat /var/backups/aethervpn/LATEST)"'
score=$(vx 'systemd-analyze security aether-node.service 2>/dev/null | tail -1 | grep -oE "[0-9]+\.[0-9]+"' || echo 10)
awk -v s="$score" 'BEGIN{exit !(s < 4.0)}' && result "node unit hardening (systemd exposure $score)" PASS || result "node unit hardening (systemd exposure $score)" FAIL

# --- client through the installed node ------------------------------------------------------
vx 'aetherctl --json device add "deploy test" --no-qr' | jq --arg h "$VIP" '.profile | .servers[0].host = $h' >"$WORK/p.json"
chmod 600 "$WORK/p.json"
sleep 7 # node poll interval
"$CLIENT" probe --profile "$WORK/p.json" --experimental --json >"$WORK/probe.json" 2>/dev/null || true
for t in avp-quic avp-tls; do
  check "$t handshake with installed node" jq -e --arg t "$t" '.report.probes[] | select(.key.transport == $t and .outcome == "ok")' "$WORK/probe.json"
done
if vx 'ip link show wg0' >/dev/null 2>&1; then
  check "wireguard handshake with installed node" jq -e '.report.probes[] | select(.key.transport == "wireguard" and .outcome == "ok")' "$WORK/probe.json"
fi
"$CLIENT" connect --profile "$WORK/p.json" --transport avp-quic --tun avdt0 --route "$TIP/32" >"$WORK/client.log" 2>&1 &
CPID=$!
check "tunnel data path through NAT (ping)" bash -c "for i in \$(seq 1 20); do ping -c1 -W1 $TIP && exit 0; sleep 0.5; done; exit 1"
# Sessions reach the control plane with the node's next report (≤ 5 s).
check "session listed by aetherctl" bash -c "for i in \$(seq 1 20); do docker exec $VPS aetherctl sessions | grep -q avp-quic && exit 0; sleep 0.5; done; exit 1"
kill "$CPID" 2>/dev/null; wait "$CPID" 2>/dev/null || true
check "client restored routes" bash -c "! ip route get $TIP | grep -q avdt0"

# --- idempotent re-install ---------------------------------------------------------------
before=$(vx 'sha256sum /etc/aethervpn/*.toml /etc/aethervpn/*.token /etc/aethervpn/keys/*')
vx "$INST" >"$WORK/install2.log" 2>&1 && result "re-install completes" PASS || result "re-install completes" FAIL
after=$(vx 'sha256sum /etc/aethervpn/*.toml /etc/aethervpn/*.token /etc/aethervpn/keys/*')
check "re-install keeps configuration, tokens and keys" test "$before" = "$after"

# --- backup / restore ----------------------------------------------------------------------
vx '/opt/aethervpn/current/deploy/backup.sh --quiet'
id=$(vx 'aetherctl --json device list' | jq -r '.[0].id // .[0].device.id')
vx "aetherctl device revoke $id" >/dev/null
check "device revoked before restore" vx "aetherctl --json device list | grep -q revoked_at.*[0-9]"
vx '/opt/aethervpn/current/deploy/restore.sh "$(cat /var/backups/aethervpn/LATEST)" --yes' >"$WORK/restore.log" 2>&1 || true
check "restore brings the device back" vx "aetherctl device list | grep -q 'активно'"
check "services healthy after restore" vx 'systemctl is-active aether-node aether-control'

# --- update / automatic rollback / manual rollback --------------------------------------------
mk() { # mk <version> [broken]
  local d="$WORK/rel/aethervpn-$1-x86_64"
  rm -rf "$d"; mkdir -p "$WORK/rel"; tar -C "$WORK/rel" -xzf "$ARCHIVE"; mv "$WORK/rel/$NAME" "$d"
  echo "$1" >"$d/VERSION"
  if [ "${2:-}" = broken ]; then
    mv "$d/bin/aether-node" "$d/bin/aether-node.real"
    printf '#!/bin/sh\nfor a in "$@"; do [ "$a" = run ] && exit 1; done\nexec "$(dirname "$0")/aether-node.real" "$@"\n' >"$d/bin/aether-node"
    chmod +x "$d/bin/aether-node"
  fi
  tar -C "$WORK/rel" -czf "$d.tar.gz" "$(basename "$d")"
  (cd "$WORK/rel" && sha256sum "$(basename "$d").tar.gz" >"$(basename "$d").tar.gz.sha256")
  docker cp "$d.tar.gz" "$VPS:/root/"; docker cp "$d.tar.gz.sha256" "$VPS:/root/"
}
mk 9.9.0-next; mk 9.9.1-broken broken
vx '/opt/aethervpn/current/deploy/update.sh /root/aethervpn-9.9.0-next-x86_64.tar.gz --yes' >"$WORK/upd.log" 2>&1 || true
check "update switches version" vx '[ "$(readlink /opt/aethervpn/current)" = /opt/aethervpn/releases/9.9.0-next ]'
vx '/opt/aethervpn/current/deploy/update.sh /root/aethervpn-9.9.1-broken-x86_64.tar.gz --yes' >"$WORK/upd2.log" 2>&1 || true
check "failed update rolls back automatically" vx '[ "$(readlink /opt/aethervpn/current)" = /opt/aethervpn/releases/9.9.0-next ] && systemctl is-active aether-node'
vx '/opt/aethervpn/current/deploy/rollback.sh --yes' >"$WORK/rb.log" 2>&1 || true
check "manual rollback returns to the installed release" vx "[ \"\$(cat /opt/aethervpn/current/VERSION)\" = \"\$(cat /root/$NAME/VERSION)\" ] && systemctl is-active aether-node"

# --- uninstall -------------------------------------------------------------------------------
vx '/opt/aethervpn/current/deploy/uninstall.sh --yes' >/dev/null 2>&1 || true
check "uninstall removes services and firewall table" vx '! systemctl cat aether-node >/dev/null 2>&1 && ! nft list table inet aethervpn >/dev/null 2>&1 && ! test -e /opt/aethervpn'
check "uninstall keeps keys and database" vx 'test -s /var/lib/aethervpn/control.db && ls /etc/aethervpn/keys | grep -q .'
vx "cd /root/$NAME && ./deploy/uninstall.sh --purge --yes" >/dev/null 2>&1 || true
check "purge removes everything" vx '! test -e /etc/aethervpn && ! test -e /var/lib/aethervpn && ! id aethervpn'

log "done: $PASS passed, $FAIL failed ($OUT)"
[ "$FAIL" = 0 ]
