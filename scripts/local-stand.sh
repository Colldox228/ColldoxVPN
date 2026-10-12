#!/usr/bin/env bash
# Local test stand on one Linux machine (network namespaces), for manual
# experiments with the full stack: control plane + node + clients.
#
#   sudo scripts/local-stand.sh up                 # start (keeps running)
#   sudo scripts/local-stand.sh client wireguard   # connect the test client
#   sudo scripts/local-stand.sh client avp-quic|avp-tls
#   sudo scripts/local-stand.sh impair <loss%> <delay_ms> [rate_mbit]
#   sudo scripts/local-stand.sh shell              # shell inside the client namespace
#   sudo scripts/local-stand.sh status
#   sudo scripts/local-stand.sh down
#
# Layout: client ns (avl-cli) → impairment bridge → server ns (avl-srv, node
# + control plane) → "internet" ns (avl-net, 10.98.0.1: ping, DNS, iperf3).
# Needs: cargo build --release --workspace; wireguard-go, iperf3, dnsmasq,
# nftables, jq (same as tests/lab).
# shellcheck source-path=SCRIPTDIR source=../tests/lab/lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/../tests/lab/lib.sh"

need_root
case "${1:-}" in
  up)
    check_tools
    net_up
    bridge_start 0 0 0
    stack_up true
    new_device phone
    log "stand is up. Profile: $LAB/phone.profile.json"
    log "next: sudo $0 client wireguard   (then: sudo $0 shell → ping 10.98.0.1, iperf3 -c 10.98.0.1)"
    ;;
  client)
    t=${2:-wireguard}
    wg_client_down; avp_client_down
    if [ "$t" = wireguard ]; then wg_client_up phone; else avp_client_up phone "$t"; fi
    inns $NS_C ping -c 2 -W 2 $NET_IP && log "client connected via $t"
    ;;
  impair)
    labnet "set loss=${2:-0} delay=${3:-0} rate=${4:-0}"
    log "impairment: loss=${2:-0}% delay=${3:-0}ms rate=${4:-0}Mbit (0 = unlimited)"
    ;;
  shell)
    exec ip netns exec $NS_C bash
    ;;
  status)
    ctl status || true
    ctl sessions || true
    ;;
  down)
    lab_down
    log "stand stopped"
    ;;
  *)
    sed -n '2,15p' "$0"; exit 1 ;;
esac
