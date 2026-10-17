#!/usr/bin/env bash
# Nyqorix VPN health check: services, local endpoints, interfaces, firewall
# table, forwarding, disk space, certificate-free key files; the portal
# (service, /healthz, its secrets, the shared control plane token) if set up.
#   sudo ./healthcheck.sh [--quiet] [--json]
# Exit code 0 = healthy, 1 = problems found (also written to the journal by
# nyqorix-healthcheck.timer).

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

for s in nyqorix-control nyqorix-node; do
  if systemctl is-active --quiet "$s"; then good "служба $s работает"; else bad "служба $s не работает (journalctl -u $s -n 50)"; fi
done

if curl -fsS --max-time 3 http://127.0.0.1:7800/healthz >/dev/null 2>&1; then good "control plane отвечает"; else bad "control plane не отвечает на 127.0.0.1:7800"; fi

h=$(node_health)
if [ -n "$h" ]; then
  good "узел отвечает"
  for k in wireguard nqx; do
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
    if nft list table inet nyqorix >/dev/null 2>&1; then good "таблица nftables nyqorix на месте"; else bad "нет таблицы nftables inet nyqorix"; fi
  fi
  if grep -A2 '^\[wireguard\]' "$ETC/node.toml" | grep -q 'enabled = true'; then
    ip link show wg0 >/dev/null 2>&1 && good "интерфейс wg0 есть" || bad "нет интерфейса wg0"
  fi
fi
[ "$(cat /proc/sys/net/ipv4/ip_forward 2>/dev/null)" = 1 ] && good "пересылка IPv4 включена" || bad "net.ipv4.ip_forward = 0: клиенты не выйдут в интернет"

if portal_installed; then
  if systemctl is-active --quiet "$PORTAL_UNIT"; then good "служба $PORTAL_UNIT работает"; else bad "служба $PORTAL_UNIT не работает (journalctl -u $PORTAL_UNIT -n 50)"; fi
  ph=$(curl -fsS --max-time 3 "$(portal_local_url)/healthz" 2>/dev/null)
  if [[ "$ph" == *'"ok"'* ]]; then
    good "портал отвечает ($(portal_local_url)/healthz)"
  else
    bad "портал не отвечает на $(portal_local_url)/healthz"
  fi
  if [ -f "$CONTROL_PORTAL_TOKEN" ] && [ -f "$PORTAL_CONTROL_TOKEN" ] && ! cmp -s "$CONTROL_PORTAL_TOKEN" "$PORTAL_CONTROL_TOKEN"; then
    bad "токены портала в $CONTROL_PORTAL_TOKEN и $PORTAL_CONTROL_TOKEN различаются: sudo $DEPLOY_DIR/portal-token.sh sync"
  fi
fi

for f in "$ETC/admin.token" "$ETC/node.token" "$ETC"/keys/* "$CONTROL_PORTAL_TOKEN" "$PORTAL_ETC"/*; do
  [ -e "$f" ] || continue
  m=$(stat -c %a "$f")
  [ "${m: -2}" = 00 ] || bad "файл с секретом $f доступен другим пользователям (права $m): chmod 600 $f"
done

avail=$(df -Pk "$STATE" 2>/dev/null | awk 'NR==2{print $4}')
[ -n "$avail" ] && [ "$avail" -lt 262144 ] && bad "мало места на диске для $STATE: $((avail / 1024)) МБ"

last=$(find "$BACKUPS" -name 'nyqorix-*.tar*' -mtime -2 2>/dev/null | head -1)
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
