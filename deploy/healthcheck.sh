#!/usr/bin/env bash
# AetherVPN health check: services, local endpoints, interfaces, firewall
# table, forwarding, disk space, certificate-free key files.
#   sudo ./healthcheck.sh [--quiet] [--json]
# Exit code 0 = healthy, 1 = problems found (also written to the journal by
# aether-healthcheck.timer).

# shellcheck source-path=SCRIPTDIR
DEPLOY_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
source "$DEPLOY_DIR/lib.sh"
set +e

QUIET=0 JSON=0
for a in "$@"; do case "$a" in --quiet) QUIET=1 ;; --json) JSON=1 ;; esac; done
problems=() oks=()
good() { oks+=("$1"); }
bad() { problems+=("$1"); }

for s in aether-control aether-node; do
  if systemctl is-active --quiet "$s"; then good "служба $s работает"; else bad "служба $s не работает (journalctl -u $s -n 50)"; fi
done

if curl -fsS --max-time 3 http://127.0.0.1:7800/healthz >/dev/null 2>&1; then good "control plane отвечает"; else bad "control plane не отвечает на 127.0.0.1:7800"; fi

h=$(node_health)
if [ -n "$h" ]; then
  good "узел отвечает"
  for k in wireguard avp; do
    v=$(printf '%s' "$h" | sed -n "s/.*\"$k\":\"\([^\"]*\)\".*/\1/p")
    [ -z "$v" ] || [ "$v" = ok ] || bad "$k: $v"
  done
  w=$(printf '%s' "$h" | sed -n 's/.*"warnings":\[\(.*\)\].*/\1/p')
  [ -n "$w" ] && bad "предупреждения узла: $w"
else
  bad "узел не отвечает на 127.0.0.1:9810/health"
fi

if [ -f "$ETC/node.toml" ]; then
  if grep -q '^manage = true' "$ETC/node.toml"; then
    if nft list table inet aethervpn >/dev/null 2>&1; then good "таблица nftables aethervpn на месте"; else bad "нет таблицы nftables inet aethervpn"; fi
  fi
  if grep -A2 '^\[wireguard\]' "$ETC/node.toml" | grep -q 'enabled = true'; then
    ip link show wg0 >/dev/null 2>&1 && good "интерфейс wg0 есть" || bad "нет интерфейса wg0"
  fi
fi
[ "$(cat /proc/sys/net/ipv4/ip_forward 2>/dev/null)" = 1 ] && good "пересылка IPv4 включена" || bad "net.ipv4.ip_forward = 0: клиенты не выйдут в интернет"

for f in "$ETC/admin.token" "$ETC/node.token" "$ETC"/keys/*; do
  [ -e "$f" ] || continue
  m=$(stat -c %a "$f")
  [ "${m: -2}" = 00 ] || bad "файл с секретом $f доступен другим пользователям (права $m): chmod 600 $f"
done

avail=$(df -Pk "$STATE" 2>/dev/null | awk 'NR==2{print $4}')
[ -n "$avail" ] && [ "$avail" -lt 262144 ] && bad "мало места на диске для $STATE: $((avail / 1024)) МБ"

last=$(find "$BACKUPS" -name 'aethervpn-*.tar*' -mtime -2 2>/dev/null | head -1)
[ -n "$last" ] && good "свежая резервная копия есть" || bad "нет резервной копии за последние 2 дня ($BACKUPS)"

if [ $JSON = 1 ]; then
  printf '{"healthy":%s,"problems":[' "$([ ${#problems[@]} = 0 ] && echo true || echo false)"
  for i in "${!problems[@]}"; do [ "$i" -gt 0 ] && printf ','; printf '"%s"' "${problems[$i]//\"/\'}"; done
  printf ']}\n'
else
  if [ $QUIET = 0 ]; then for o in "${oks[@]}"; do ok "$o"; done; fi
  for p in "${problems[@]}"; do warn "$p"; done
  [ ${#problems[@]} = 0 ] && [ $QUIET = 0 ] && ok "всё в порядке"
fi
[ ${#problems[@]} = 0 ]
