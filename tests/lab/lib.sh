#!/usr/bin/env bash
# Nyqorix VPN network lab: shared functions.
#
# Topology (all on one Linux host, root required):
#
#   avl-cli            avl-rtr                      avl-srv                     avl-net
#   cli0 10.99.0.1 ── rtr-c ═[nyqorix-labnet]═ rtr-s ── srv0 10.99.0.2   wan0 10.98.0.2 ── net0 10.98.0.1
#   (clients)          (loss/delay/rate/replay)        (control+node, NAT)            ("internet": iperf3, DNS)
#
# Clients reach 10.98.0.0/24 ("the internet") only through a tunnel, so any
# traffic that arrives there proves the tunnel works, and nothing can leak.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BIN="${NYQORIX_BIN:-$ROOT/target/release}"
WGGO="${WIREGUARD_GO:-$(command -v wireguard-go || echo "$HOME/go/bin/wireguard")}"
LAB="${LAB_DIR:-$ROOT/lab-run}"
NS_C=avl-cli NS_R=avl-rtr NS_S=avl-srv NS_N=avl-net
SRV_IP=10.99.0.2
NET_IP=10.98.0.1
NET_IP6=fd98::1
# Optional command prefix for the server processes (least-privilege scenario).
NODE_WRAP=()

# IPv6 is optional: some kernels boot with ipv6.disable=1.
if [ -d /proc/sys/net/ipv6 ]; then HAVE_V6=1; else HAVE_V6=0; fi

log() { printf '[lab %s] %s\n' "$(date +%H:%M:%S)" "$*" >&2; }
die() { log "ERROR: $*"; exit 1; }
inns() { local ns=$1; shift; ip netns exec "$ns" "$@"; }

need_root() { [ "$(id -u)" = 0 ] || die "run as root (network namespaces)"; }

check_tools() {
  for t in ip nft ethtool iperf3 wg jq dnsmasq; do command -v "$t" >/dev/null || die "missing tool: $t"; done
  [ -x "$WGGO" ] || die "wireguard-go not found (set WIREGUARD_GO)"
  for b in nyqorix-node nyqorix-control nyqctl nyqorix-client nyqorix-labnet; do
    [ -x "$BIN/$b" ] || die "missing $BIN/$b (cargo build --release --workspace)"
  done
}

noofload() { inns "$1" ethtool -K "$2" tso off gso off gro off tx off rx off >/dev/null 2>&1 || true; }

# A pid file holds "<pid> <start time>": a stale file never kills an
# unrelated process that reused the PID.
pid_ok() {
  local f=$1 pid st
  [ -f "$f" ] || return 1
  read -r pid st <"$f" || return 1
  [ -n "$pid" ] && [ "$(awk '{print $22}' "/proc/$pid/stat" 2>/dev/null)" = "${st:-x}" ]
}

lab_down() {
  for p in "$LAB"/*.pid; do
    pid_ok "$p" && kill "$(cut -d' ' -f1 "$p")" 2>/dev/null || true
  done
  sleep 0.3
  for p in "$LAB"/*.pid; do
    pid_ok "$p" && kill -9 "$(cut -d' ' -f1 "$p")" 2>/dev/null || true
    rm -f "$p"
  done
  for ns in $NS_C $NS_R $NS_S $NS_N; do ip netns del "$ns" 2>/dev/null || true; done
  rm -f /var/run/wireguard/wgs0.sock /var/run/wireguard/wgc0.sock
}

# Starts a background process and records its PID: bg <name> <ns> <cmd...>
bg() {
  local name=$1 ns=$2; shift 2
  ip netns exec "$ns" "$@" >"$LAB/$name.log" 2>&1 &
  echo "$! $(awk '{print $22}' "/proc/$!/stat" 2>/dev/null)" >"$LAB/$name.pid"
}

stop() {
  local name=$1 sig=${2:-TERM} pid
  if pid_ok "$LAB/$name.pid"; then
    pid=$(cut -d' ' -f1 "$LAB/$name.pid")
    kill -s "$sig" "$pid" 2>/dev/null || true
    for _ in $(seq 1 50); do kill -0 "$pid" 2>/dev/null || break; sleep 0.1; done
    kill -9 "$pid" 2>/dev/null || true
  fi
  rm -f "$LAB/$name.pid"
}
pid_of() { if pid_ok "$LAB/$1.pid"; then cut -d' ' -f1 "$LAB/$1.pid"; fi; }

# wait_for <seconds> <command...>
wait_for() {
  local t=$1; shift
  for _ in $(seq 1 $((t * 10))); do "$@" >/dev/null 2>&1 && return 0; sleep 0.1; done
  return 1
}

labnet() { printf '%s\n' "$*" | nc -U -q1 "$LAB/labnet.sock" 2>/dev/null || true; }

net_up() {
  lab_down
  mkdir -p "$LAB"
  for ns in $NS_C $NS_R $NS_S $NS_N; do ip netns add "$ns"; inns "$ns" ip link set lo up; done
  ip link add cli0 netns $NS_C type veth peer name rtr-c netns $NS_R
  ip link add srv0 netns $NS_S type veth peer name rtr-s netns $NS_R
  ip link add wan0 netns $NS_S type veth peer name net0 netns $NS_N
  inns $NS_C ip addr add 10.99.0.1/24 dev cli0
  inns $NS_S ip addr add $SRV_IP/24 dev srv0
  inns $NS_S ip addr add 10.98.0.2/24 dev wan0
  inns $NS_N ip addr add $NET_IP/24 dev net0
  if [ "$HAVE_V6" = 1 ]; then
    inns $NS_C ip -6 addr add fd99::1/64 dev cli0 nodad
    inns $NS_S ip -6 addr add fd99::2/64 dev srv0 nodad
    inns $NS_S ip -6 addr add fd98::2/64 dev wan0 nodad
    inns $NS_N ip -6 addr add $NET_IP6/64 dev net0 nodad
  fi
  for i in "$NS_C cli0" "$NS_R rtr-c" "$NS_R rtr-s" "$NS_S srv0" "$NS_S wan0" "$NS_N net0"; do
    set -- $i; inns "$1" ip link set "$2" up; noofload "$1" "$2"
  done
  inns $NS_S ip route add default via $NET_IP
  # "Internet" services.
  bg iperf avl-net iperf3 -s -B $NET_IP
  if [ "$HAVE_V6" = 1 ]; then
    inns $NS_S ip -6 route add default via $NET_IP6
    bg iperf6 avl-net iperf3 -s -B $NET_IP6 -p 5202
  fi
  printf 'address=/lab.test/10.98.0.77\naddress=/lab.test/fd98::77\nlisten-address=%s\nbind-interfaces\nno-resolv\nlog-queries\nlog-facility=-\n' "$NET_IP" >"$LAB/dnsmasq.conf"
  bg dnsmasq avl-net dnsmasq -k -C "$LAB/dnsmasq.conf" --pid-file="$LAB/dnsmasq.realpid"
  log "namespaces up"
}

bridge_start() {
  # bridge_start [loss] [delay_ms] [rate_mbit] [extra args...]
  local loss=${1:-0} delay=${2:-0} rate=${3:-0}; shift 3 || true
  stop labnet
  bg labnet $NS_R "$BIN/nyqorix-labnet" bridge --a rtr-c --b rtr-s --loss "$loss" --delay-ms "$delay" \
    --rate-mbit "$rate" --seed "${LAB_SEED:-42}" --control "$LAB/labnet.sock" "$@"
  wait_for 5 test -S "$LAB/labnet.sock" || die "labnet did not start"
  wait_for 5 inns $NS_C ping -c1 -W1 $SRV_IP || die "no connectivity through the bridge"
}

write_configs() {
  # write_configs <ipv6_egress true|false> [congestion]
  local v6=${1:-true} cc=${2:-bbr}
  mkdir -p "$LAB/etc/keys" "$LAB/state"
  chmod 700 "$LAB/etc" "$LAB/etc/keys"
  cat >"$LAB/etc/control.toml" <<EOF
product_name = "Nyqorix VPN Lab"
database = "$LAB/state/control.db"
admin_listen = "127.0.0.1:7800"
node_listen = "127.0.0.1:7801"
admin_token_file = "$LAB/etc/admin.token"
portal_token_file = "$LAB/etc/portal.token"
[profiles]
dns = ["$NET_IP"]
allow_experimental = true
EOF
  cat >"$LAB/etc/node.toml" <<EOF
product_name = "Nyqorix VPN Lab"
server_id = "lab-1"
state_dir = "$LAB/state"
key_dir = "$LAB/etc/keys"
[control]
url = "http://127.0.0.1:7801"
token_file = "$LAB/etc/node.token"
poll_interval_s = 1
[network]
egress_interface = "wan0"
public_ips = ["$SRV_IP"]
dns = ["$NET_IP"]
ipv6_egress = $v6
[wireguard]
interface = "wgs0"
mode = "existing"
ipv4 = "10.66.0.0/16"
ipv6 = "fd42:a37b:91c0:1::/64"
mtu = 1420
[nqx]
listen = "0.0.0.0:8443"
tcp_listen = "0.0.0.0:8443"
interface = "nqx0"
ipv4 = "10.67.0.0/16"
ipv6 = "fd42:a37b:91c0:2::/64"
max_mtu = 1380
congestion = "$cc"
[firewall]
manage = true
[metrics]
listen = "127.0.0.1:9810"
EOF
}

ctl() { inns $NS_S "$BIN/nyqctl" --token-file "$LAB/etc/admin.token" "$@"; }
# Same CLI with the portal's token (audited as "portal").
ctl_portal() { inns $NS_S "$BIN/nyqctl" --token-file "$LAB/etc/portal.token" "$@"; }
node_reported() { ctl --json server list | jq -e '.[0].server.info != null' >/dev/null; }

control_start() {
  inns $NS_S "$BIN/nyqorix-control" --config "$LAB/etc/control.toml" init >/dev/null
  bg control $NS_S "$BIN/nyqorix-control" --config "$LAB/etc/control.toml" run
  wait_for 10 inns $NS_S bash -c "exec 3<>/dev/tcp/127.0.0.1/7800" || die "control plane did not start"
}

node_start() {
  if ! inns $NS_S ip link show wgs0 >/dev/null 2>&1; then
    bg wgs $NS_S "${NODE_WRAP[@]}" env WG_PROCESS_FOREGROUND=1 "$WGGO" -f wgs0
    wait_for 5 inns $NS_S ip link show wgs0 || die "wireguard-go (server) did not start"
  fi
  bg node $NS_S "${NODE_WRAP[@]}" "${NODE_BIN:-$BIN/nyqorix-node}" --config "${NODE_CONF:-$LAB/etc/node.toml}" run
  wait_for 15 inns $NS_S bash -c "exec 3<>/dev/tcp/127.0.0.1/9810" || { cat "$LAB/node.log" >&2; die "node did not start"; }
}

stack_up() {
  # stack_up <ipv6_egress> [congestion]
  write_configs "${1:-true}" "${2:-bbr}"
  control_start
  inns $NS_S "$BIN/nyqorix-node" --config "$LAB/etc/node.toml" init-keys >/dev/null
  if [ ! -f "$LAB/etc/node.token" ]; then
    ctl server add --id lab-1 --name "Lab Server" --host $SRV_IP --country DE --token-out "$LAB/etc/node.token" >/dev/null
  fi
  node_start
  wait_for 15 node_reported || die "node did not report to the control plane"
  log "control plane and node running"
}

new_device() {
  # new_device <name> → writes $LAB/<name>.profile.json
  ctl --json device add "$1" --no-qr | jq '.profile' >"$LAB/$1.profile.json"
  chmod 600 "$LAB/$1.profile.json"
}

device_id() { jq -r .device_id "$LAB/$1.profile.json"; }

wg_client_up() {
  # wg_client_up <profile name>
  local p="$LAB/$1.profile.json"
  stop wgc
  inns $NS_C ip link del wgc0 2>/dev/null || true
  bg wgc $NS_C env WG_PROCESS_FOREGROUND=1 "$WGGO" -f wgc0
  wait_for 5 inns $NS_C ip link show wgc0 || die "wireguard-go (client) did not start"
  jq -r .wg_private_key "$p" >"$LAB/wgc.key"
  jq -r .wg_preshared_key "$p" >"$LAB/wgc.psk"
  chmod 600 "$LAB/wgc.key" "$LAB/wgc.psk"
  local pub ep4 ep6 mtu
  pub=$(jq -r '.servers[0].wg.public_key' "$p")
  ep4=$(jq -r '.servers[0].wg.ipv4' "$p")
  ep6=$(jq -r '.servers[0].wg.ipv6' "$p")
  mtu=$(jq -r '.servers[0].wg.mtu' "$p")
  inns $NS_C wg set wgc0 private-key "$LAB/wgc.key" peer "$pub" preshared-key "$LAB/wgc.psk" \
    endpoint "$SRV_IP:51820" allowed-ips 0.0.0.0/0,::/0 persistent-keepalive 25
  inns $NS_C ip addr add "$ep4" dev wgc0
  inns $NS_C ip link set wgc0 mtu "${WG_MTU:-$mtu}" up
  inns $NS_C ip route replace 10.98.0.0/24 dev wgc0
  if [ "$HAVE_V6" = 1 ] && [ "$ep6" != null ]; then
    inns $NS_C ip -6 addr add "$ep6" dev wgc0 nodad
    inns $NS_C ip -6 route replace fd98::/64 dev wgc0
  fi
}

wg_client_down() {
  stop wgc
  inns $NS_C ip link del wgc0 2>/dev/null || true
}

nqx_client_up() {
  # nqx_client_up <profile name> <nqx-quic|nqx-tls> [extra client args...]
  local name=$1 transport=$2; shift 2
  stop nqxc
  local v6route=()
  [ "$HAVE_V6" = 1 ] && v6route=(--route fd98::/64)
  bg nqxc $NS_C "$BIN/nyqorix-client" connect --profile "$LAB/$name.profile.json" --transport "$transport" \
    --tun avc0 --route 10.98.0.0/24 "${v6route[@]}" --stats-interval 1 --stats-json "$LAB/nqxc-stats.jsonl" "$@"
  wait_for 15 inns $NS_C ip route get $NET_IP oif avc0 || { cat "$LAB/nqxc.log" >&2; return 1; }
  wait_for 10 inns $NS_C ping -c1 -W1 $NET_IP
}

nqx_client_down() {
  stop nqxc
  inns $NS_C ip link del avc0 2>/dev/null || true
}

# CPU seconds (user+sys) consumed by a PID so far.
cpu_seconds() {
  local pid=$1
  awk -v hz="$(getconf CLK_TCK)" '{print ($14+$15)/hz}' "/proc/$pid/stat" 2>/dev/null || echo 0
}

since() { awk -v a="$(date +%s.%N)" -v b="$1" 'BEGIN { printf "%.2f", a - b }'; }
sub() { awk -v a="$1" -v b="$2" 'BEGIN { printf "%.3f", a - b }'; }

rss_kb() { awk '/VmRSS/ {print $2}' "/proc/$1/status" 2>/dev/null || echo 0; }

# Results helpers --------------------------------------------------------------
RESULTS="${RESULTS_DIR:-$ROOT/benchmarks/results/latest}"
PASS=0 FAIL=0 SKIPPED=0

result() {
  # result <scenario> <name> <PASS|FAIL> [json-details]
  local sc=$1 name=$2 status=$3 details=${4:-'{}'}
  mkdir -p "$RESULTS"
  jq -cn --arg sc "$sc" --arg n "$name" --arg s "$status" --argjson d "$details" \
    '{ts: now, scenario: $sc, check: $n, status: $s, details: $d}' >>"$RESULTS/checks.jsonl"
  case "$status" in
    PASS) PASS=$((PASS + 1)); log "PASS $sc: $name" ;;
    SKIP) SKIPPED=$((SKIPPED + 1)); log "SKIP $sc: $name $details" ;;
    *) FAIL=$((FAIL + 1)); log "FAIL $sc: $name $details" ;;
  esac
}

check() {
  # check <scenario> <name> <command...>
  local sc=$1 name=$2; shift 2
  if "$@" >/dev/null 2>&1; then result "$sc" "$name" PASS; else result "$sc" "$name" FAIL; fi
}
