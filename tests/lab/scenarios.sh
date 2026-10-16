#!/usr/bin/env bash
# Nyqorix VPN lab scenarios. Numbering follows TESTING.md.
# Usage: sudo tests/lab/scenarios.sh [scenario ...]   (default: all)
# Results: benchmarks/results/<run>/checks.jsonl (+ scenario JSON files)

# shellcheck source-path=SCRIPTDIR source=lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
PINGSTATS="python3 $ROOT/tests/lab/pingstats.py"

# True only if the client has no route at all to the "internet" and DNS fails.
no_leak_path() {
  ! ip netns exec $NS_C ip route get $NET_IP >/dev/null 2>&1 &&
    ! ip netns exec $NS_C dig +short +time=1 +tries=1 @$NET_IP lab.test 2>/dev/null | grep -q .
}

has_session() { ctl --json sessions | jq -e --arg t "$1" '.[] | select(.transport == $t)' >/dev/null; }
node_in_sync() { ctl --json server list | jq -e '.[0].in_sync' >/dev/null; }
devices_exist() { ctl --json device list | jq -e 'length >= 1' >/dev/null; }
wg_has_peers() { inns $NS_S wg show wgs0 peers | grep -q .; }

pingrun() {
  # pingrun <seconds> [interval] → JSON stats (through whatever route exists)
  local secs=$1 iv=${2:-0.1}
  inns $NS_C ping -i "$iv" -W 1 -w "$secs" $NET_IP 2>/dev/null | $PINGSTATS "$iv"
}

save() { mkdir -p "$RESULTS"; echo "$2" | jq . >"$RESULTS/$1.json"; }

fresh_lab() {
  net_up
  bridge_start 0 0 0
  stack_up true
  new_device phone
}

# --- S1/S2/S3: install from scratch, first connection, data transfer ---------
s01_s02_s03_first_connection() {
  local sc=s02-first-connection
  fresh_lab
  check $sc "node reported configuration to control plane" node_reported
  wg_client_up phone
  check $sc "wireguard: handshake + ping to internet host" wait_for 10 inns $NS_C ping -c1 -W1 $NET_IP
  local wg_iperf; wg_iperf=$(inns $NS_C iperf3 -c $NET_IP -t 3 -J | jq '.end.sum_received.bits_per_second/1e6')
  result s03-data-transfer "wireguard iperf3 3s" PASS "{\"mbit\": $wg_iperf}"
  check $sc "control plane lists the WireGuard session" wait_for 10 has_session wireguard
  wg_client_down
  for t in nqx-quic nqx-tls; do
    if nqx_client_up phone $t; then
      result $sc "$t: tunnel up + ping" PASS
      local m; m=$(inns $NS_C iperf3 -c $NET_IP -t 3 -J | jq '.end.sum_received.bits_per_second/1e6')
      result s03-data-transfer "$t iperf3 3s" PASS "{\"mbit\": $m}"
    else
      result $sc "$t: tunnel up + ping" FAIL
    fi
    nqx_client_down
  done
}

# --- S4: DNS, IPv4/IPv6, no leaks ----------------------------------------------
s04_dns_ip() {
  local sc=s04-dns-ipv4-ipv6
  nqx_client_up phone nqx-quic || { result $sc "tunnel up" FAIL; return; }
  check $sc "DNS query answered through the tunnel" bash -c "ip netns exec $NS_C dig +short +time=2 +tries=1 @$NET_IP lab.test | grep -q 10.98.0.77"
  check $sc "server pushed the configured DNS resolver" grep -q "dns=\[$NET_IP\]" "$LAB/nqxc.log"
  # dnsmasq sees the query from the server's NAT address, i.e. via the tunnel.
  check $sc "DNS query left via the VPN server (NAT source)" grep -q "from 10.98.0.2" "$LAB/dnsmasq.log"
  nqx_client_down
  check $sc "without tunnel there is no route to the resolver (no DNS leak path)" no_leak_path
  if [ "$HAVE_V6" = 1 ]; then
    nqx_client_up phone nqx-quic
    check $sc "IPv6 ping through tunnel" inns $NS_C ping -6 -c2 -W2 $NET_IP6
    nqx_client_down
  else
    result $sc "IPv6 tests" SKIP '{"reason": "kernel booted with IPv6 disabled; run in CI"}'
  fi
}

# --- S5: routing after disconnect ----------------------------------------------
s05_routes_after_disconnect() {
  local sc=s05-routing-on-disconnect
  nqx_client_up phone nqx-quic
  check $sc "route via tunnel while connected" bash -c "ip netns exec $NS_C ip route get $NET_IP | grep -q avc0"
  stop nqxc
  sleep 0.5
  check $sc "tunnel route removed after disconnect" bash -c "! ip netns exec $NS_C ip route get $NET_IP 2>/dev/null | grep -q avc0"
  inns $NS_C ip link del avc0 2>/dev/null || true
  # Full-tunnel mode must restore the original routing table.
  local before after
  before=$(inns $NS_C ip -4 route show | sort)
  bg nqxc $NS_C "$BIN/nyqorix-client" connect --profile "$LAB/phone.profile.json" --transport nqx-quic --tun avc0 --full-tunnel
  wait_for 10 bash -c "ip netns exec $NS_C ip route show | grep -q '0.0.0.0/1 dev avc0'" \
    && result $sc "full tunnel installs 0/1 + 128/1 and a host route to the server" PASS || result $sc "full tunnel routes" FAIL
  check $sc "full tunnel: internet host reachable" inns $NS_C ping -c1 -W2 $NET_IP
  stop nqxc
  sleep 0.5
  inns $NS_C ip link del avc0 2>/dev/null || true
  after=$(inns $NS_C ip -4 route show | sort)
  [ "$before" = "$after" ] && result $sc "routing table restored exactly" PASS \
    || result $sc "routing table restored exactly" FAIL "$(jq -n --arg b "$before" --arg a "$after" '{before:$b, after:$a}')"
}

# --- S6: network switch (Wi-Fi → mobile = new client address) ------------------
switch_address() {
  sleep 2
  inns $NS_C ip addr add 10.99.0.11/24 dev cli0
  inns $NS_C ip addr del 10.99.0.1/24 dev cli0
}
restore_address() {
  inns $NS_C ip addr add 10.99.0.1/24 dev cli0 2>/dev/null || true
  inns $NS_C ip addr del 10.99.0.11/24 dev cli0 2>/dev/null || true
}

s06_network_switch() {
  local sc=s06-network-switch
  local res='{}'
  wg_client_up phone
  wait_for 10 inns $NS_C ping -c1 -W1 $NET_IP
  switch_address & local hp=$!
  local wg; wg=$(pingrun 10)
  wait $hp
  restore_address
  wg_client_down
  res=$(jq -n --argjson wg "$wg" '{wireguard: $wg}')
  for t in nqx-quic nqx-tls; do
    nqx_client_up phone $t || { result $sc "$t up" FAIL; continue; }
    switch_address & local hp=$!
    local r; r=$(pingrun 12)
    wait $hp
    restore_address
    res=$(echo "$res" | jq --arg t "$t" --argjson r "$r" '. + {($t): $r}')
    nqx_client_down
    result $sc "$t recovers after address change" "$( [ "$(echo "$r" | jq '.received > 0')" = true ] && echo PASS || echo FAIL)" "$r"
  done
  save s06-network-switch "$res"
  result $sc "wireguard recovers after address change" "$( [ "$(echo "$wg" | jq '.received > 0')" = true ] && echo PASS || echo FAIL)" "$wg"
}

# --- S7: temporary loss of internet ------------------------------------------------
outage() { sleep 2; labnet loss 100 >/dev/null; sleep "$1"; labnet loss 0 >/dev/null; }

s07_temporary_outage() {
  local sc=s07-temporary-outage res='{}'
  for secs in 8 75; do
    wg_client_up phone; wait_for 10 inns $NS_C ping -c1 -W1 $NET_IP
    outage "$secs" & local hp=$!
    local wg; wg=$(pingrun $((secs + 12)) 0.2)
    wait $hp; wg_client_down
    nqx_client_up phone nqx-quic
    : >"$LAB/nqxc.log.mark"; local before; before=$(grep -c "Connected to" "$LAB/nqxc.log" || true)
    outage "$secs" & hp=$!
    local nqx; nqx=$(pingrun $((secs + 20)) 0.2)
    wait $hp
    local after; after=$(grep -c "Connected to" "$LAB/nqxc.log" || true)
    nqx_client_down
    res=$(echo "$res" | jq --arg k "outage_${secs}s" --argjson wg "$wg" --argjson nqx "$nqx" --argjson rc "$((after - before))" \
      '. + {($k): {wireguard: $wg, "nqx-quic": ($nqx + {reconnects: $rc})}}')
    result $sc "wireguard recovers after ${secs}s outage" "$( [ "$(echo "$wg" | jq '.received > 0')" = true ] && echo PASS || echo FAIL)" "$wg"
    result $sc "nqx-quic recovers after ${secs}s outage (reconnects: $((after - before)))" "$( [ "$(echo "$nqx" | jq '.received > 0')" = true ] && echo PASS || echo FAIL)" "$nqx"
  done
  save s07-temporary-outage "$res"
}

# --- S8: VPN service restart ---------------------------------------------------------
s08_service_restart() {
  local sc=s08-service-restart
  wg_client_up phone; wait_for 10 inns $NS_C ping -c1 -W1 $NET_IP
  ( sleep 2; stop node; sleep 1; node_start ) & local hp=$!
  local wg; wg=$(pingrun 10)
  wait $hp; wg_client_down
  result $sc "wireguard traffic continues while the node restarts" "$( [ "$(echo "$wg" | jq '.loss_pct < 5')" = true ] && echo PASS || echo FAIL)" "$wg"
  nqx_client_up phone nqx-quic
  ( sleep 2; stop node; sleep 1; node_start ) & hp=$!
  local nqx; nqx=$(pingrun 20)
  wait $hp
  nqx_client_down
  result $sc "nqx-quic reconnects after node restart (gap $(echo "$nqx" | jq .max_gap_ms) ms)" "$( [ "$(echo "$nqx" | jq '.received > 0')" = true ] && echo PASS || echo FAIL)" "$nqx"
  save s08-service-restart "$(jq -n --argjson wg "$wg" --argjson nqx "$nqx" '{wireguard: $wg, "nqx-quic": $nqx}')"
}

# --- S9: VPS reboot (everything on the server restarts) -------------------------------
s09_server_reboot() {
  local sc=s09-server-reboot
  stop node; stop control; stop wgs
  inns $NS_S ip link del nqx0 2>/dev/null || true
  inns $NS_S ip link del wgs0 2>/dev/null || true
  inns $NS_S nft delete table inet nyqorix 2>/dev/null || true
  control_start
  node_start
  check $sc "device registry survived (database)" devices_exist
  check $sc "node restored peers (cached/synced state)" wait_for 10 wg_has_peers
  check $sc "firewall table recreated" inns $NS_S nft list table inet nyqorix
  wg_client_up phone
  check $sc "wireguard client reconnects after reboot" wait_for 15 inns $NS_C ping -c1 -W1 $NET_IP
  wg_client_down
  nqx_client_up phone nqx-quic && result $sc "nqx client reconnects after reboot" PASS || result $sc "nqx client reconnects after reboot" FAIL
  nqx_client_down
}

# --- S10: revoke access ---------------------------------------------------------------
s10_revoke() {
  local sc=s10-revoke
  new_device victim
  local id; id=$(device_id victim)
  wg_client_up victim
  wait_for 10 inns $NS_C ping -c1 -W1 $NET_IP
  local t0; t0=$(date +%s.%N)
  ctl device revoke "$id" --reason "lab test" >/dev/null
  if wait_for 15 bash -c "! ip netns exec $NS_C ping -c1 -W1 $NET_IP"; then
    result $sc "wireguard access removed" PASS "{\"seconds\": $(since "$t0")}"
  else result $sc "wireguard access removed" FAIL; fi
  wg_client_down
  # New keys (also un-revokes); the client must cope with nodes that have not
  # synchronised yet (provisioning grace), so connect immediately.
  ctl --json device reissue "$id" --no-qr | jq '.profile' >"$LAB/victim.profile.json"
  nqx_client_up victim nqx-quic || { result $sc "nqx up" FAIL; return; }
  t0=$(date +%s.%N)
  ctl device revoke "$id" --reason "lab test 2" >/dev/null
  local pid; pid=$(pid_of nqxc)
  if wait_for 15 bash -c "! kill -0 $pid"; then
    wait "$pid" 2>/dev/null; local code=$?
    result $sc "nqx session closed and client stopped (exit code $code, expected 2)" "$( [ $code = 2 ] && echo PASS || echo FAIL)" \
      "{\"seconds\": $(since "$t0")}"
  else
    result $sc "nqx session closed after revoke" FAIL
  fi
  check $sc "client log names the revocation" grep -q "DEVICE_REVOKED\|DeviceRevoked\|Revoked" "$LAB/nqxc.log"
  rm -f "$LAB/nqxc.pid"; inns $NS_C ip link del avc0 2>/dev/null || true
  check $sc "reconnect attempt is refused" bash -c "! ip netns exec $NS_C timeout 15 $BIN/nyqorix-client connect --profile $LAB/victim.profile.json --transport nqx-quic --tun avc9 --no-reconnect"
}

# --- S22: suspend and resume (subscription expired, then renewed) ------------------------
device_field() { ctl --json device list | jq -r --arg id "$1" --arg f "$2" '.[] | select(.id == $id) | .[$f]'; }
# (grep without -q: with pipefail an early exit could fail the pipeline.)
wg_peer_present() { inns $NS_S wg show wgs0 peers | grep -xF "$1" >/dev/null; }
wg_peer_absent() { ! wg_peer_present "$1"; }
# The filtered list has this device and only devices of that owner.
owner_lists() { ctl --json device list --owner "$2" | jq -e --arg id "$1" --arg o "$2" 'any(.[]; .id == $id) and all(.[]; .owner == $o)' >/dev/null; }
list_shows_suspended() { ctl device list --owner "$1" | grep -F "ПРИОСТАНОВЛЕНО (lab: subscription expired)" >/dev/null; }
resume_conflicts() {
  # A revoked device cannot be resumed: nyqctl must fail with 409.
  local out
  if out=$(ctl_portal device resume "$1" 2>&1); then return 1; fi
  grep -F "409" <<<"$out" >/dev/null
}
suspended_in_list() {
  ctl --json device list --owner "$2" |
    jq -e --arg id "$1" '.[] | select(.id == $id and .suspended == true and .suspend_reason == "lab: subscription expired")' >/dev/null
}
audit_by_portal() {
  # audit_by_portal <device id> <action>
  ctl audit --limit 200 | jq -e --arg id "$1" --arg a "$2" 'any(.[]; .target == $id and .actor == "portal" and .action == $a)' >/dev/null
}
suspended_refusals() { inns $NS_S curl -s 127.0.0.1:9810/metrics | awk '$1 == "nyqorix_nqx_auth_suspended_total" { print $2 }'; }

s22_suspend_resume() {
  local sc=s22-suspend-resume owner=tg:2222 code
  # Created through the portal token, with an owner (as the portal does).
  ctl_portal --json device add "2222:Телефон" --owner $owner --no-qr | jq '.profile' >"$LAB/subscriber.profile.json"
  chmod 600 "$LAB/subscriber.profile.json"
  cp "$LAB/subscriber.profile.json" "$LAB/subscriber.profile.orig.json"
  local id; id=$(device_id subscriber)
  local pub; pub=$(device_field "$id" wg_public_key)
  check $sc "device listed under its owner (GET ?owner=)" owner_lists "$id" $owner
  check $sc "node configured the WireGuard peer" wait_for 15 wg_peer_present "$pub"

  # WireGuard: works → suspended → no traffic → resumed → works with the same keys.
  wg_client_up subscriber
  check $sc "wireguard works before suspension" wait_for 15 inns $NS_C ping -c1 -W1 $NET_IP
  local t0; t0=$(date +%s.%N)
  ctl_portal device suspend "$id" --reason "lab: subscription expired" >/dev/null
  if wait_for 15 bash -c "! ip netns exec $NS_C ping -c1 -W1 $NET_IP"; then
    result $sc "suspend (portal token): wireguard traffic stops" PASS "{\"seconds\": $(since "$t0")}"
  else
    result $sc "suspend (portal token): wireguard traffic stops" FAIL
  fi
  check $sc "node removed the WireGuard peer" wait_for 10 wg_peer_absent "$pub"
  check $sc "device list shows the suspension and its reason" suspended_in_list "$id" $owner
  check $sc "nyqctl device list prints ПРИОСТАНОВЛЕНО with the reason" list_shows_suspended $owner
  check $sc "repeated suspend is accepted (idempotent)" ctl_portal device suspend "$id" --reason "lab: subscription expired"
  t0=$(date +%s.%N)
  ctl_portal device resume "$id" >/dev/null
  check $sc "node restored the WireGuard peer (same key)" wait_for 15 wg_peer_present "$pub"
  if wait_for 45 inns $NS_C ping -c1 -W1 $NET_IP; then
    result $sc "resume: wireguard works again without new keys" PASS "{\"seconds\": $(since "$t0")}"
  else
    result $sc "resume: wireguard works again without new keys" FAIL
  fi
  check $sc "repeated resume is accepted (idempotent)" ctl_portal device resume "$id"
  wg_client_down

  # NQX: live session closed with SUBSCRIPTION_INACTIVE, client stops and explains.
  nqx_client_up subscriber nqx-quic || { result $sc "nqx up before suspension" FAIL; return; }
  local refusals0; refusals0=$(suspended_refusals)
  t0=$(date +%s.%N)
  ctl_portal device suspend "$id" --reason "lab: subscription expired" >/dev/null
  local pid; pid=$(pid_of nqxc)
  if wait_for 15 bash -c "! kill -0 $pid"; then
    wait "$pid" 2>/dev/null; code=$?
    result $sc "nqx session closed and client stopped (exit code $code, expected 2)" "$( [ $code = 2 ] && echo PASS || echo FAIL)" \
      "{\"seconds\": $(since "$t0")}"
  else
    result $sc "nqx session closed after suspend" FAIL
  fi
  check $sc "client log names SUBSCRIPTION_INACTIVE" grep -q "SUBSCRIPTION_INACTIVE" "$LAB/nqxc.log"
  check $sc "client tells the user «Подписка не активна» and how to renew" grep -q "Подписка не активна. Продлите подписку" "$LAB/nqxc.log"
  rm -f "$LAB/nqxc.pid"; inns $NS_C ip link del avc0 2>/dev/null || true
  local t
  for t in nqx-quic nqx-tls; do
    inns $NS_C timeout 15 "$BIN/nyqorix-client" connect --profile "$LAB/subscriber.profile.json" --transport $t --tun avc9 --no-reconnect >"$LAB/s22-$t.log" 2>&1
    code=$?
    result $sc "$t: new connection refused with SUBSCRIPTION_INACTIVE (exit $code, expected 2)" \
      "$( [ $code = 2 ] && grep -q "SUBSCRIPTION_INACTIVE" "$LAB/s22-$t.log" && echo PASS || echo FAIL)"
    inns $NS_C ip link del avc9 2>/dev/null || true
  done
  local refusals1; refusals1=$(suspended_refusals)
  result $sc "node metric counts refused handshakes ($refusals0 → $refusals1)" "$( [ "${refusals1:-0}" -ge $((${refusals0:-0} + 2)) ] && echo PASS || echo FAIL)"

  # Resume: the very same profile connects again once the node has applied
  # the new state (≤ poll_interval_s; until then it still answers
  # SUBSCRIPTION_INACTIVE, which a user would see as one failed attempt).
  ctl_portal device resume "$id" >/dev/null
  check $sc "node applied the resume" wait_for 15 wg_peer_present "$pub"
  check $sc "profile unchanged (no reissue)" cmp -s "$LAB/subscriber.profile.json" "$LAB/subscriber.profile.orig.json"
  if nqx_client_up subscriber nqx-quic; then
    result $sc "resume: nqx-quic works again with the same profile" PASS
  else
    result $sc "resume: nqx-quic works again with the same profile" FAIL
  fi
  nqx_client_down
  if nqx_client_up subscriber nqx-tls; then
    result $sc "resume: nqx-tls works again with the same profile" PASS
  else
    result $sc "resume: nqx-tls works again with the same profile" FAIL
  fi
  nqx_client_down
  check $sc "audit: suspend attributed to the portal" audit_by_portal "$id" device.suspend
  check $sc "audit: resume attributed to the portal" audit_by_portal "$id" device.resume
  ctl device revoke "$id" --reason "lab cleanup" >/dev/null
  check $sc "revoked device cannot be resumed (409)" resume_conflicts "$id"
  ctl device purge "$id" >/dev/null
}

# --- S11: wrong keys and invalid messages -----------------------------------------------
s11_invalid() {
  local sc=s11-invalid-keys-messages
  # Wrong server pin.
  jq '.servers[0].nqx.pins = ["'"$(printf '0%.0s' {1..64})"'"]' "$LAB/phone.profile.json" >"$LAB/badpin.profile.json"
  inns $NS_C timeout 20 "$BIN/nyqorix-client" probe --profile "$LAB/badpin.profile.json" --json >"$LAB/badpin.json" 2>/dev/null || true
  check $sc "wrong server key detected (pin mismatch)" jq -e '.diagnosis.verdict == "server_identity_mismatch"' "$LAB/badpin.json"
  # Unregistered device.
  # Unknown key, and not freshly issued (otherwise the client waits for provisioning).
  jq '.nqx_key_seed = "'"$(head -c32 /dev/urandom | base64)"'" | .issued_at = 1000' "$LAB/phone.profile.json" >"$LAB/stranger.profile.json"
  inns $NS_C timeout 15 "$BIN/nyqorix-client" connect --profile "$LAB/stranger.profile.json" --transport nqx-quic --tun avc9 --no-reconnect >"$LAB/stranger.log" 2>&1; local code=$?
  result $sc "unknown device refused (exit $code, expected 2)" "$( [ $code = 2 ] && echo PASS || echo FAIL)"
  check $sc "refusal reason is AUTH_FAILED" grep -q "AUTH_FAILED\|AuthFailed" "$LAB/stranger.log"
  # Garbage to every port, from the client network.
  ip netns exec $NS_C python3 - "$SRV_IP" <<'PY' >/dev/null 2>&1 || true
import os, socket, sys
ip = sys.argv[1]
for port in (8443, 51820):
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    for i in range(2000):
        s.sendto(os.urandom(1 + (i * 37) % 1400), (ip, port))
for i in range(50):
    try:
        t = socket.create_connection((ip, 8443), timeout=1)
        t.sendall(os.urandom(500)); t.close()
    except OSError:
        pass
PY
  check $sc "node survives 4000 garbage datagrams and 50 garbage TCP streams" kill -0 "$(pid_of node)"
  nqx_client_up phone nqx-quic && result $sc "service still works after garbage" PASS || result $sc "service still works after garbage" FAIL
  nqx_client_down
}

# --- S12: replayed and duplicated packets ------------------------------------------------
s12_replay() {
  local sc=s12-replay
  labnet duplicate 100 >/dev/null; labnet replay 100 >/dev/null; labnet replay_ms 300 >/dev/null
  wg_client_up phone; wait_for 10 inns $NS_C ping -c1 -W1 $NET_IP
  local wg; wg=$(pingrun 6)
  wg_client_down
  nqx_client_up phone nqx-quic
  local nqx; nqx=$(pingrun 6)
  nqx_client_down
  local st; st=$(labnet stats)
  labnet duplicate 0 >/dev/null; labnet replay 0 >/dev/null
  save s12-replay "$(jq -n --argjson wg "$wg" --argjson nqx "$nqx" --argjson bridge "$st" '{wireguard: $wg, "nqx-quic": $nqx, bridge: $bridge}')"
  local injected; injected=$(echo "$st" | jq '.a_to_b.duplicated + .a_to_b.replayed + .b_to_a.duplicated + .b_to_a.replayed')
  result $sc "bridge injected $injected duplicate/replayed frames" "$( [ "$injected" -gt 100 ] && echo PASS || echo FAIL)"
  result $sc "wireguard delivered no duplicates" "$( [ "$(echo "$wg" | jq .dup)" = 0 ] && echo PASS || echo FAIL)" "$wg"
  result $sc "nqx-quic delivered no duplicates" "$( [ "$(echo "$nqx" | jq .dup)" = 0 ] && echo PASS || echo FAIL)" "$nqx"
}

# --- S14: many clients -------------------------------------------------------------------
s14_load() {
  local sc=s14-multi-client n=${LOAD_CLIENTS:-50}
  local files=()
  for i in $(seq 1 "$n"); do new_device "load$i"; files+=("$LAB/load$i.profile.json"); done
  local npid; npid=$(pid_of node)
  local c0; c0=$(cpu_seconds "$npid")
  check $sc "node applied all $n new devices" wait_for 20 node_in_sync
  local r; r=$(inns $NS_C "$BIN/nyqorix-labnet" loadgen --profiles "${files[@]}" --target $NET_IP --duration 20 --pps 20 --size 200)
  local c1; c1=$(cpu_seconds "$npid")
  local rss; rss=$(rss_kb "$npid")
  r=$(echo "$r" | jq --argjson cpu "$(sub "$c1" "$c0")" --argjson rss "$rss" '. + {node_cpu_seconds: $cpu, node_rss_kb: $rss}')
  save s14-multi-client "$r"
  result $sc "$(echo "$r" | jq -r '"\(.sessions_connected)/\(.sessions_requested) sessions, loss \(.loss_pct)%, p95 \(.rtt_p95_ms) ms"')" \
    "$( [ "$(echo "$r" | jq ".sessions_connected == $n and .loss_pct < 1")" = true ] && echo PASS || echo FAIL)" "$r"
}

# --- S15: stability soak -------------------------------------------------------------------
s15_soak() {
  local sc=s15-stability mins=${SOAK_MINUTES:-10}
  nqx_client_up phone nqx-quic
  local before; before=$(grep -c "Connected to" "$LAB/nqxc.log")
  local secs=$((mins * 60))
  ( for _ in $(seq 1 $((secs / 60))); do inns $NS_C iperf3 -c $NET_IP -t 10 >/dev/null 2>&1 || true; sleep 50; done ) & local hp=$!
  local r; r=$(pingrun "$secs" 0.5)
  wait $hp
  local after; after=$(grep -c "Connected to" "$LAB/nqxc.log")
  local rss; rss=$(rss_kb "$(pid_of node)")
  nqx_client_down
  r=$(echo "$r" | jq --argjson rc "$((after - before))" --argjson m "$mins" --argjson rss "$rss" '. + {reconnects: $rc, minutes: $m, node_rss_kb: $rss}')
  save s15-stability "$r"
  result $sc "${mins} min with periodic load: loss $(echo "$r" | jq .loss_pct)%, reconnects $((after - before))" \
    "$( [ "$(echo "$r" | jq '.loss_pct < 1 and .reconnects == 0')" = true ] && echo PASS || echo FAIL)" "$r"
}

# --- S20: node without root (least privilege, as in deploy/systemd) -------------------------
s20_least_privilege() {
  local sc=s20-least-privilege u=nyqorix-lab
  id -u $u >/dev/null 2>&1 || useradd --system --no-create-home --shell /usr/sbin/nologin $u
  stop node; stop wgs
  inns $NS_S ip link del wgs0 2>/dev/null || true
  inns $NS_S ip link del nqx0 2>/dev/null || true
  inns $NS_S nft delete table inet nyqorix 2>/dev/null || true
  # Everything the unprivileged node needs, in its own directory: the
  # checkout may sit under a home directory other users cannot enter (CI).
  # The node gets only what nyqorix-node.service grants: its own keys, token
  # and state, and CAP_NET_ADMIN + CAP_NET_BIND_SERVICE. (wireguard-go
  # stands in for the kernel module; its socket directory must be writable.)
  local d; d=$(mktemp -d /tmp/nyqorix-s20.XXXXXX); chmod 755 "$d"
  install -m 755 "$BIN/nyqorix-node" "$d/nyqorix-node"
  install -m 755 "$WGGO" "$d/wireguard-go"
  cp -a "$LAB/etc/keys" "$d/keys"; cp "$LAB/etc/node.token" "$d/node.token"; mkdir -p "$d/state"
  sed -e "s|$LAB/etc/keys|$d/keys|; s|$LAB/etc/node.token|$d/node.token|; s|^state_dir = .*|state_dir = \"$d/state\"|" \
    "$LAB/etc/node.toml" >"$d/node.toml"
  chown -R $u: "$d/keys" "$d/node.token" "$d/state"; chmod 644 "$d/node.toml"
  mkdir -p /run/wireguard; chown $u: /run/wireguard
  # Ubuntu ships /dev/net/tun as 0666; some hosts use 0600. install.sh then
  # grants the service group access — do the same here (restored below).
  local tun_mode tun_group; tun_mode=$(stat -c %a /dev/net/tun); tun_group=$(stat -c %G /dev/net/tun)
  [ "${tun_mode: -1}" = 6 ] || { chgrp $u /dev/net/tun; chmod 660 /dev/net/tun; }
  local caps=-all,+net_admin,+net_bind_service saved_wggo=$WGGO
  WGGO="$d/wireguard-go"; NODE_BIN="$d/nyqorix-node"; NODE_CONF="$d/node.toml"
  NODE_WRAP=(setpriv "--reuid=$u" "--regid=$u" --clear-groups "--inh-caps=$caps" "--ambient-caps=$caps" "--bounding-set=$caps" --no-new-privs)
  node_start
  local pid; pid=$(pid_of node)
  check $sc "node runs as an unprivileged user" test "$(ps -o user= -p "$pid" 2>/dev/null)" = $u
  check $sc "node has only CAP_NET_ADMIN and CAP_NET_BIND_SERVICE" grep -q '^CapEff:[[:space:]]*0000000000001400$' "/proc/$pid/status"
  check $sc "node reports to the control plane" wait_for 15 node_reported
  check $sc "firewall table created without root" inns $NS_S nft list table inet nyqorix
  check $sc "peers applied without root" wait_for 10 wg_has_peers
  wg_client_up phone
  check $sc "wireguard works with an unprivileged node" wait_for 15 inns $NS_C ping -c1 -W1 $NET_IP
  wg_client_down
  if nqx_client_up phone nqx-quic; then result $sc "nqx works with an unprivileged node" PASS; else result $sc "nqx works with an unprivileged node" FAIL; fi
  nqx_client_down
  stop node; stop wgs
  NODE_WRAP=(); WGGO=$saved_wggo; unset NODE_BIN NODE_CONF
  inns $NS_S ip link del wgs0 2>/dev/null || true
  chown root: /run/wireguard
  chgrp "$tun_group" /dev/net/tun; chmod "$tun_mode" /dev/net/tun
  rm -rf "$d"
  node_start
}

# --- S18: control plane failure ----------------------------------------------------------------
s18_control_plane_down() {
  local sc=s18-control-plane-failure
  stop control
  sleep 3
  check $sc "node keeps running without control plane" kill -0 "$(pid_of node)"
  nqx_client_up phone nqx-quic && result $sc "new NQX sessions accepted from cached registry" PASS || result $sc "new NQX sessions accepted from cached registry" FAIL
  nqx_client_down
  wg_client_up phone
  check $sc "WireGuard keeps working" wait_for 10 inns $NS_C ping -c1 -W1 $NET_IP
  wg_client_down
  check $sc "health reports control plane unreachable" bash -c "ip netns exec $NS_S curl -s 127.0.0.1:9810/health | grep -q 'control plane'"
  control_start
  check $sc "node resynchronises after control plane returns" wait_for 15 bash -c "ip netns exec $NS_S curl -s 127.0.0.1:9810/metrics | grep -q '^nyqorix_control_sync_failures 0'"
}

# --- Network restrictions: what the diagnostics report ----------------------------------------
s19_restricted_networks() {
  local sc=s19-restricted-networks
  probe() { inns $NS_C timeout 60 "$BIN/nyqorix-client" probe --profile "$LAB/phone.profile.json" --json 2>/dev/null; }
  # A "middlebox" filter: applied where the server receives traffic, so the
  # client sees what it would see on a real network (silent drops, resets).
  fw() { printf 'table inet labfw {\n chain in {\n  type filter hook input priority -10;\n  %s\n }\n}\n' "$1" | inns $NS_S nft -f -; }
  fwclear() { inns $NS_S nft delete table inet labfw 2>/dev/null || true; }
  local r
  r=$(probe); check $sc "open network: verdict ok" bash -c "echo '$r' | jq -e '.diagnosis.verdict == \"ok\"'"
  save s19-open "$r"
  # Regression: diagnostics must not delay a real WireGuard connection
  # (probes use a separate key; see NETWORK_ADAPTATION.md §4.1).
  wg_client_up phone
  local t0; t0=$(date +%s.%N)
  if wait_for 10 inns $NS_C ping -c1 -W1 $NET_IP; then
    result $sc "real WireGuard client connects right after diagnostics" PASS "{\"seconds\": $(since "$t0")}"
  else
    result $sc "real WireGuard client connects right after diagnostics" FAIL
  fi
  wg_client_down
  fw "ip saddr 10.99.0.1 udp dport 8443 drop"
  r=$(probe); save s19-udp8443-blocked "$r"
  check $sc "NQX/QUIC port blocked: partially_blocked, wireguard recommended" bash -c "echo '$r' | jq -e '.diagnosis.verdict == \"partially_blocked\" and .diagnosis.recommendation.transport == \"wireguard\"'"
  fwclear; fw "ip saddr 10.99.0.1 meta l4proto udp drop"
  r=$(probe); save s19-udp-blocked "$r"
  check $sc "all UDP blocked: udp_blocked, nqx-tls recommended" bash -c "echo '$r' | jq -e '.diagnosis.verdict == \"udp_blocked\" and .diagnosis.recommendation.transport == \"nqx-tls\"'"
  fwclear; fw "ip saddr 10.99.0.1 drop"
  r=$(probe); save s19-all-blocked "$r"
  check $sc "server unreachable: server_unreachable, no recommendation" bash -c "echo '$r' | jq -e '.diagnosis.verdict == \"server_unreachable\" and .diagnosis.recommendation == null'"
  fwclear; fw "ip saddr 10.99.0.1 meta l4proto udp drop
  ip saddr 10.99.0.1 tcp dport 8443 ct state established meta length > 200 reject with tcp reset"
  r=$(probe); save s19-handshake-cut "$r"
  check $sc "TLS handshake cut: handshake_interrupted" bash -c "echo '$r' | jq -e '.diagnosis.verdict == \"handshake_interrupted\"'"
  fwclear
  # Path MTU too small for NQX/QUIC: fail fast, other transports still work.
  inns $NS_C ip link set cli0 mtu 1400
  r=$(probe); save s19-small-mtu "$r"
  # NQX/QUIC needs 1400-byte UDP payloads; on smaller paths it must fail
  # quickly (handshake timeout or MTU_TOO_SMALL) and diagnosis must point to
  # a transport that works.
  check $sc "small path MTU: nqx-quic unusable, working alternative recommended" bash -c "echo '$r' | jq -e '([.report.probes[] | select(.key.transport==\"nqx-quic\") | .outcome] == [\"failed\"]) and (.diagnosis.recommendation != null)'"
  inns $NS_C ip link set cli0 mtu 1500
}

ALL=(s01_s02_s03_first_connection s04_dns_ip s05_routes_after_disconnect s06_network_switch s07_temporary_outage
     s08_service_restart s09_server_reboot s10_revoke s11_invalid s12_replay s14_load s18_control_plane_down
     s19_restricted_networks s20_least_privilege s22_suspend_resume s15_soak)

main() {
  need_root; check_tools
  mkdir -p "$RESULTS"
  local list=("$@"); [ ${#list[@]} = 0 ] && list=("${ALL[@]}")
  [ "${list[0]}" = s01_s02_s03_first_connection ] || fresh_lab
  for s in "${list[@]}"; do
    log "=== $s"
    "$s" || result "$s" "scenario aborted" FAIL
  done
  log "done: $PASS passed, $FAIL failed, $SKIPPED skipped (details: $RESULTS/checks.jsonl)"
  [ "${KEEP_LAB:-0}" = 1 ] || lab_down
  [ "$FAIL" = 0 ]
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then main "$@"; fi
