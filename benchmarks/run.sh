#!/usr/bin/env bash
# Nyqorix VPN benchmark: WireGuard vs NQX (QUIC cubic/bbr, TLS) on the same lab
# hardware, path and impairment settings. Writes JSON lines + a report.
#
#   sudo benchmarks/run.sh            # full matrix (~20 min)
#   QUICK=1 sudo benchmarks/run.sh    # shorter runs
#
# What is compared: userspace WireGuard (wireguard-go — the engine used by the
# Android app) against NQX, both through the same L2 impairment bridge.
# Kernel WireGuard on a real VPS is faster than wireguard-go; see REPORT.md.

source "$(dirname "${BASH_SOURCE[0]}")/../tests/lab/lib.sh"

RUN_ID="${RUN_ID:-$(date +%Y%m%d-%H%M%S)}"
RESULTS="$ROOT/benchmarks/results/$RUN_ID"
OUT="$RESULTS/bench.jsonl"
DUR=${DUR:-10}
[ "${QUICK:-0}" = 1 ] && DUR=4
LOSSES=${LOSSES:-"0 1 3 5"}
TRANSPORTS=${TRANSPORTS:-"wireguard nqx-quic:cubic nqx-quic:bbr nqx-tls"}
SECTIONS=${SECTIONS:-"clean wan mtu"}

cpu_of() { local t=0; for p in "$@"; do t=$(awk -v a="$t" -v b="$(cpu_seconds "$p")" 'BEGIN{print a+b}'); done; echo "$t"; }

# Processes doing the tunnel work on each side.
client_pids() { case $1 in wireguard) pid_of wgc ;; *) pid_of nqxc ;; esac; }
server_pids() { case $1 in wireguard) pid_of wgs ;; *) pid_of node ;; esac; }

iperf_run() {
  # iperf_run <transport> <dir up|down> → JSON
  local t=$1 dir=$2 rflag=()
  [ "$dir" = down ] && rflag=(-R)
  local cp sp c0 s0 c1 s1 j
  cp=$(client_pids "${t%%:*}"); sp=$(server_pids "${t%%:*}")
  c0=$(cpu_of $cp); s0=$(cpu_of $sp)
  # A run that hangs on a broken path must not stall the whole matrix.
  j=$(timeout $((DUR + 30)) ip netns exec $NS_C iperf3 -c $NET_IP -t "$DUR" --connect-timeout 10000 -J "${rflag[@]}" 2>/dev/null || true)
  echo "$j" | jq -e . >/dev/null 2>&1 || j='{"error":"iperf3 produced no result (timeout)"}'
  c1=$(cpu_of $cp); s1=$(cpu_of $sp)
  num() { [[ "$1" =~ ^[0-9.]+$ ]] && echo "$1" || echo 0; }
  c0=$(num "$c0"); c1=$(num "$c1"); s0=$(num "$s0"); s1=$(num "$s1")
  echo "$j" | jq -c --arg d "$dir" --argjson cc "$(sub "$c1" "$c0")" --argjson sc "$(sub "$s1" "$s0")" --argjson dur "$DUR" '{
      dir: $d,
      mbit: ((.end.sum_received.bits_per_second // 0) / 1e6),
      retransmits: (.end.sum_sent.retransmits // null),
      client_cpu_pct: (100 * $cc / $dur),
      server_cpu_pct: (100 * $sc / $dur),
      error: (.error // null)
    }'
}

bring_up() {
  # bring_up <transport[:cc]>
  local t=${1%%:*} cc=${1#*:}
  [ "$cc" = "$1" ] && cc=cubic
  case $t in
    wireguard) wg_client_up bench ;;
    *)
      if [ "$CURRENT_CC" != "$cc" ]; then
        sed -i "s/^congestion = .*/congestion = \"$cc\"/" "$LAB/etc/node.toml"
        stop node; node_start; CURRENT_CC=$cc
      fi
      nqx_client_up bench "$t" --congestion "$cc"
      ;;
  esac
}

bring_down() { wg_client_down; nqx_client_down; }

measure() {
  # measure <condition-name> <loss> <delay> <rate>
  local cond=$1 loss=$2 delay=$3 rate=$4
  for tr in $TRANSPORTS; do
    log "bench: $cond loss=$loss% delay=${delay}ms rate=${rate}Mbit transport=$tr"
    labnet loss 0 >/dev/null
    if ! bring_up "$tr"; then
      jq -cn --arg c "$cond" --arg t "$tr" '{condition: $c, transport: $t, error: "tunnel did not come up"}' >>"$OUT"
      bring_down; continue
    fi
    labnet loss "$loss" >/dev/null
    local ping up down
    ping=$(inns $NS_C ping -i 0.1 -c 50 -W 1 $NET_IP 2>/dev/null | python3 "$ROOT/tests/lab/pingstats.py" 0.1 || true)
    up=$(iperf_run "$tr" up)
    down=$(iperf_run "$tr" down)
    for v in ping up down; do echo "${!v}" | jq -e . >/dev/null 2>&1 || printf -v "$v" '%s' '{"error":"no data"}'; done
    local rss_c rss_s
    rss_c=$(rss_kb "$(client_pids "${tr%%:*}")"); rss_s=$(rss_kb "$(server_pids "${tr%%:*}")")
    jq -cn --arg c "$cond" --arg t "$tr" --argjson loss "$loss" --argjson delay "$delay" --argjson rate "$rate" \
      --argjson ping "$ping" --argjson up "$up" --argjson down "$down" --argjson rc "${rss_c:-0}" --argjson rs "${rss_s:-0}" \
      '{condition: $c, transport: $t, loss_pct: $loss, one_way_delay_ms: $delay, rate_mbit: $rate,
        idle_ping: $ping, upload: $up, download: $down, client_rss_kb: $rc, server_rss_kb: $rs}' >>"$OUT"
    labnet loss 0 >/dev/null
    bring_down
  done
}

main() {
  need_root; check_tools
  mkdir -p "$RESULTS"
  log "results: $RESULTS"
  net_up
  bridge_start 0 0 0
  stack_up true cubic
  CURRENT_CC=cubic
  new_device bench
  {
    echo "{"
    echo "  \"run_id\": \"$RUN_ID\", \"date\": \"$(date -Is)\", \"kernel\": \"$(uname -r)\","
    echo "  \"cpu\": \"$(grep -m1 'model name' /proc/cpuinfo | cut -d: -f2 | xargs)\", \"cpus\": $(nproc),"
    echo "  \"git\": \"$(git -C "$ROOT" rev-parse --short HEAD 2>/dev/null || echo unknown)\","
    echo "  \"inner_tcp_cc\": \"$(inns $NS_C cat /proc/sys/net/ipv4/tcp_congestion_control)\","
    echo "  \"wireguard_go\": \"$($WGGO --version 2>&1 | head -1)\", \"duration_s\": $DUR"
    echo "}"
  } >"$RESULTS/environment.json"

  # 1. Clean path: CPU-bound maximum throughput.
  if [[ " $SECTIONS " == *" clean "* ]]; then measure clean 0 0 0; fi
  # 2. WAN-like path: 40 ms RTT, 100 Mbit/s bottleneck, increasing random loss.
  if [[ " $SECTIONS " == *" wan "* ]]; then
    stop labnet; bridge_start 0 20 100 --queue-kb 512
    for l in $LOSSES; do measure "wan-loss-$l" "$l" 20 100; done
  fi
  # 3. MTU impact (smaller tunnel MTU = more packets per byte), clean path.
  if [[ " $SECTIONS " == *" mtu "* ]]; then
    stop labnet; bridge_start 0 0 0
    measure_mtu
  fi
  lab_down
  python3 "$ROOT/benchmarks/report.py" "$RESULTS"
  log "report: $RESULTS/REPORT.md"
}

measure_mtu() {
  # Default congestion control (BBR) on both sides, set explicitly.
  if [ "$CURRENT_CC" != bbr ]; then
    sed -i "s/^congestion = .*/congestion = \"bbr\"/" "$LAB/etc/node.toml"
    stop node; node_start; CURRENT_CC=bbr
  fi
  for mtu in 1280 1361; do
    log "bench: nqx-quic mtu=$mtu"
    nqx_client_up bench nqx-quic --mtu "$mtu" --congestion bbr || continue
    local up down
    up=$(iperf_run nqx-quic up); down=$(iperf_run nqx-quic down)
    jq -cn --argjson m "$mtu" --argjson up "$up" --argjson down "$down" \
      '{condition: "mtu", transport: "nqx-quic:bbr", tunnel_mtu: $m, upload: $up, download: $down}' >>"$OUT"
    nqx_client_down
  done
  for mtu in 1280 1420; do
    log "bench: wireguard mtu=$mtu"
    WG_MTU=$mtu wg_client_up bench
    local up down
    up=$(iperf_run wireguard up); down=$(iperf_run wireguard down)
    jq -cn --argjson m "$mtu" --argjson up "$up" --argjson down "$down" \
      '{condition: "mtu", transport: "wireguard", tunnel_mtu: $m, upload: $up, download: $down}' >>"$OUT"
    wg_client_down
  done
}

main "$@"
