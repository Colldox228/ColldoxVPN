#!/usr/bin/env bash
# Nyqorix VPN server installer for Ubuntu 22.04 / 24.04 LTS.
#
#   sudo ./install.sh [options]          (from an unpacked release directory)
#
# Safe to run again (idempotent): existing configuration, keys, tokens and the
# database are never overwritten. Before changing anything it prints a plan,
# warns about everything that touches the network (sysctl, firewall) and
# asks for confirmation. Nothing is exposed except the VPN ports.
#
# Options:
#   --public-host HOST   address clients connect to (default: detected IP)
#   --server-id ID       short id of this server (default: hostname)
#   --server-name NAME   display name (default: same as id)
#   --country CC         two-letter country code shown in the app
#   --experimental       allow the experimental NQX protocol in new profiles
#   --configure-firewall also add the needed ufw rules (otherwise only printed)
#   --no-start           install but do not start the services
#   --dry-run            show what would be done, change nothing
#   --yes                answer "yes" to all questions (non-interactive)

# shellcheck source-path=SCRIPTDIR
DEPLOY_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
source "$DEPLOY_DIR/lib.sh"
RELEASE_DIR="$(cd "$DEPLOY_DIR/.." && pwd)"

PUBLIC_HOST="" SERVER_ID="" SERVER_NAME="" COUNTRY="" EXPERIMENTAL=0 CONFIGURE_FW=0 START=1
while [ $# -gt 0 ]; do
  case "$1" in
    --public-host) PUBLIC_HOST=$2; shift 2 ;;
    --server-id) SERVER_ID=$2; shift 2 ;;
    --server-name) SERVER_NAME=$2; shift 2 ;;
    --country) COUNTRY=$2; shift 2 ;;
    --experimental) EXPERIMENTAL=1; shift ;;
    --configure-firewall) CONFIGURE_FW=1; shift ;;
    --no-start) START=0; shift ;;
    --dry-run) DRY_RUN=1; shift ;;
    --yes|-y) ASSUME_YES=1; shift ;;
    -h|--help) sed -n '2,22p' "$0"; exit 0 ;;
    *) die "неизвестный параметр: $1 (см. --help)" ;;
  esac
done

need_root "$@"

# ---------------------------------------------------------------- preflight --
step "Проверка системы"
. /etc/os-release
case "${ID}:${VERSION_ID}" in
  ubuntu:22.04|ubuntu:24.04) ok "ОС: $PRETTY_NAME" ;;
  *) warn "ОС $PRETTY_NAME не проверялась (поддерживаются Ubuntu 22.04 и 24.04)."
     confirm "Продолжить на свой риск?" || exit 1 ;;
esac
has_systemd || die "systemd не запущен — установщик рассчитан на обычный VPS с systemd."
VERSION=$(cat "$RELEASE_DIR/VERSION" 2>/dev/null || echo dev)
for b in "${BINARIES[@]}"; do
  [ -x "$RELEASE_DIR/bin/$b" ] || die "нет $RELEASE_DIR/bin/$b — запускайте install.sh из распакованного релиза (scripts/release.sh)."
done
ok "релиз $VERSION ($(uname -m))"
"$RELEASE_DIR/bin/nyqorix-node" --version >/dev/null 2>&1 || die "бинарники не запускаются на этой машине (другая архитектура?)."

for t in ip ss curl; do command -v "$t" >/dev/null || die "нет утилиты $t"; done

# Egress interface and addresses.
EGRESS=$(ip -4 route show default 2>/dev/null | awk '{for(i=1;i<NF;i++) if($i=="dev"){print $(i+1); exit}}')
[ -n "$EGRESS" ] || die "не найден маршрут по умолчанию (default route). Настройте сеть сервера."
IP4=$(ip -4 -o addr show dev "$EGRESS" scope global | awk '{print $4}' | cut -d/ -f1 | head -1)
IP6=$(ip -6 -o addr show dev "$EGRESS" scope global 2>/dev/null | awk '{print $4}' | cut -d/ -f1 | grep -v '^f[cd]' | head -1 || true)
ok "внешний интерфейс: $EGRESS, IPv4: ${IP4:-нет}, IPv6: ${IP6:-нет}"
is_private4() { [[ "$1" =~ ^(10\.|192\.168\.|172\.(1[6-9]|2[0-9]|3[01])\.|100\.(6[4-9]|[7-9][0-9]|1[01][0-9]|12[0-7])\.) ]]; }
if [ -z "$PUBLIC_HOST" ]; then
  if [ -n "$IP4" ] && ! is_private4 "$IP4"; then
    PUBLIC_HOST=$IP4
  else
    die "адрес $EGRESS частный (${IP4:-нет IPv4}) — сервер за NAT. Укажите публичный адрес: --public-host <IP или DNS-имя>, и пробросьте порты у провайдера."
  fi
fi
IPV6_EGRESS=false
if [ -n "$IP6" ] && ip -6 route show default 2>/dev/null | grep -q .; then IPV6_EGRESS=true; fi
SERVER_ID=${SERVER_ID:-$(hostname -s | tr -c 'a-zA-Z0-9-\n' '-' | cut -c1-32)}
SERVER_NAME=${SERVER_NAME:-$SERVER_ID}

# Kernel WireGuard (built into Ubuntu kernels; DKMS not needed).
WG_MODULE=1
# Loaded already (/sys/module) or loadable (modprobe -n).
if [ ! -d /sys/module/wireguard ] && ! modprobe -n wireguard 2>/dev/null; then
  WG_MODULE=0
  warn "модуль ядра wireguard недоступен — WireGuard не запустится (NQX будет работать)."
fi

# Ports: refuse to take ports somebody else uses.
port_busy() { ss -H -l -n "$1" "sport = :$2" 2>/dev/null | grep -q .; }
ours_running() { systemctl is-active --quiet nyqorix-node 2>/dev/null; }
conflicts=()
if ! ours_running; then
  port_busy -u 51820 && conflicts+=("UDP 51820 (WireGuard)")
  port_busy -u 8443 && conflicts+=("UDP 8443 (NQX/QUIC)")
  port_busy -t 8443 && conflicts+=("TCP 8443 (NQX/TLS)")
  port_busy -t 9810 && conflicts+=("TCP 127.0.0.1:9810 (метрики)")
fi
if ! systemctl is-active --quiet nyqorix-control 2>/dev/null; then
  port_busy -t 7800 && conflicts+=("TCP 127.0.0.1:7800 (админ-API)")
  port_busy -t 7801 && conflicts+=("TCP 127.0.0.1:7801 (API узлов)")
fi
for i in wg0 nqx0; do
  if ip link show "$i" >/dev/null 2>&1 && ! ours_running && [ ! -f "$ETC/node.toml" ]; then
    conflicts+=("сетевой интерфейс $i уже существует (другой VPN?)")
  fi
done
if [ ${#conflicts[@]} -gt 0 ]; then
  for c in "${conflicts[@]}"; do warn "занято: $c"; done
  die "порты/интерфейсы уже используются. Освободите их или измените порты в $ETC/node.toml после установки (установщик ничего не трогал)."
fi
ok "порты 51820/udp, 8443/udp+tcp свободны"

# Firewalls that would block VPN traffic regardless of our nftables table.
FW_NOTES=()
UFW_ACTIVE=0
if command -v ufw >/dev/null && ufw status 2>/dev/null | grep -q "Status: active"; then
  UFW_ACTIVE=1
  FW_NOTES+=("ufw включён: нужны правила для портов VPN и пересылки (forward), иначе трафик будет заблокирован.")
fi
if systemctl is-active --quiet firewalld 2>/dev/null; then
  FW_NOTES+=("firewalld включён: откройте порты и разрешите пересылку (см. docs/OPERATIONS.md, раздел «firewalld»). Установщик firewalld не меняет.")
fi
if command -v docker >/dev/null && iptables -S FORWARD 2>/dev/null | grep -q -- "-P FORWARD DROP"; then
  FW_NOTES+=("Docker установил политику FORWARD DROP в iptables: VPN-трафик будет заблокирован, пока не добавлено правило DOCKER-USER (см. docs/OPERATIONS.md).")
fi
if nft list ruleset 2>/dev/null | grep -v "table inet nyqorix" | grep -q "hook forward.*policy drop"; then
  FW_NOTES+=("В nftables есть цепочка forward с политикой drop (не наша): разрешите пересылку для wg0/nqx0 → $EGRESS.")
fi

# /dev/net/tun must be usable by the service user (Ubuntu default: 0666).
TUN_FIX=0
if [ -e /dev/net/tun ] && [ "$(stat -c %a /dev/net/tun | cut -c3)" != 6 ]; then TUN_FIX=1; fi

# Sysctl: forwarding. With IPv6 forwarding on, Linux ignores router
# advertisements unless accept_ra=2 — set it first so the server does not
# lose its own IPv6 default route.
SYSCTL_CONTENT="# Nyqorix VPN: packet forwarding for VPN clients (installed by deploy/install.sh)
net.ipv4.ip_forward = 1
# Large UDP buffers for the tunnels.
net.core.rmem_max = 7340032
net.core.wmem_max = 7340032"
NEED_RA=0
if [ "$IPV6_EGRESS" = true ]; then
  if [ "$(cat "/proc/sys/net/ipv6/conf/$EGRESS/accept_ra" 2>/dev/null)" = 1 ] &&
     ip -6 route show default dev "$EGRESS" 2>/dev/null | grep -q "proto ra"; then
    NEED_RA=1
    SYSCTL_CONTENT+="
# The default IPv6 route of $EGRESS comes from router advertisements: keep
# accepting them while forwarding is enabled.
net.ipv6.conf.$EGRESS.accept_ra = 2"
  fi
  SYSCTL_CONTENT+="
net.ipv6.conf.all.forwarding = 1"
fi
CONFLICT_SYSCTL=$(grep -lsE '^\s*net\.ipv4\.ip_forward\s*=\s*0' /etc/sysctl.conf /etc/sysctl.d/*.conf 2>/dev/null | grep -v "$SYSCTL_FILE" || true)

# ------------------------------------------------------------------- plan --
step "План установки"
cat <<PLAN
  Версия:              $VERSION (текущая: $(current_version))
  Сервер:              id=$SERVER_ID, имя «$SERVER_NAME», адрес для клиентов: $PUBLIC_HOST
  Файлы:               $PREFIX/releases/$VERSION (+ ссылка $PREFIX/current)
  Настройки и ключи:   $ETC (существующие файлы не перезаписываются)
  Данные:              $STATE (база устройств)
  Служебный пользователь: $SVC_USER (без root; только CAP_NET_ADMIN для узла)
  Службы:              nyqorix-control, nyqorix-node (+ ежедневная резервная копия, проверка здоровья)
  Порты в интернет:    $([ $WG_MODULE = 1 ] && echo "51820/udp (WireGuard), ")8443/udp (NQX/QUIC), 8443/tcp (NQX/TLS)
  Только локально:     127.0.0.1:7800 (админ-API), 127.0.0.1:7801, 127.0.0.1:9810
  IPv6 для клиентов:   $([ "$IPV6_EGRESS" = true ] && echo "да" || echo "нет (IPv6 клиентов блокируется, без утечек)")
  Экспериментальный NQX в новых профилях: $([ $EXPERIMENTAL = 1 ] && echo "разрешён" || echo "выключен")

  Изменения сетевых настроек системы:
    • $SYSCTL_FILE — включает пересылку пакетов (ip_forward$([ "$IPV6_EGRESS" = true ] && echo ", IPv6 forwarding"))$([ $NEED_RA = 1 ] && echo "
      и accept_ra=2 на $EGRESS, чтобы сервер не потерял свой IPv6-маршрут")
    • nftables: отдельная таблица «inet nyqorix» (NAT и пересылка только для VPN-сетей).
      Другие таблицы и правила (ufw, firewalld, docker) не изменяются.
    • $MODULES_FILE — загрузка модуля wireguard при старте.
PLAN
[ $TUN_FIX = 1 ] && warn "/dev/net/tun недоступен обычным пользователям: будет добавлено правило udev (группа $SVC_USER, режим 0660)."
[ -n "$CONFLICT_SYSCTL" ] && warn "в $CONFLICT_SYSCTL пересылка выключена (ip_forward = 0); наш файл $SYSCTL_FILE применяется позже и включит её. Проверьте, не нужна ли эта настройка чему-то ещё."
for n in "${FW_NOTES[@]}"; do warn "$n"; done
info ""
info "  Не забудьте открыть порты 51820/udp и 8443/udp+tcp в панели провайдера (security group), если она есть."

if [ "$DRY_RUN" = 1 ]; then
  info ""; info "Режим --dry-run: ничего не изменено. Действия, которые были бы выполнены:"
fi
confirm "Установить?" || { info "Отменено. Ничего не изменено."; exit 1; }

# ---------------------------------------------------------------- install --
step "Пакеты"
missing=()
command -v wg >/dev/null || missing+=(wireguard-tools)
command -v nft >/dev/null || missing+=(nftables)
command -v sqlite3 >/dev/null || missing+=(sqlite3)
command -v gpg >/dev/null || missing+=(gnupg)
if [ ${#missing[@]} -gt 0 ]; then
  info "  будут установлены: ${missing[*]}"
  log=/var/log/nyqorix-install.log
  run apt-get update -qq >>"$log" 2>&1 || die "apt-get update не удался (см. $log)"
  run env DEBIAN_FRONTEND=noninteractive apt-get install -y -qq "${missing[@]}" >>"$log" 2>&1 ||
    die "не удалось установить ${missing[*]} (см. $log)"
fi
ok "wireguard-tools, nftables, sqlite3, gnupg"

step "Пользователь и каталоги"
if ! id -u "$SVC_USER" >/dev/null 2>&1; then
  run useradd --system --home-dir "$STATE" --no-create-home --shell /usr/sbin/nologin "$SVC_USER"
fi
run install -d -m 0755 -o root -g root "$PREFIX" "$PREFIX/releases"
run install -d -m 0750 -o root -g "$SVC_USER" "$ETC"
run install -d -m 0700 -o "$SVC_USER" -g "$SVC_USER" "$ETC/keys" "$STATE"
run install -d -m 0700 -o root -g root "$BACKUPS"
ok "$ETC, $STATE, $BACKUPS"

step "Файлы релиза"
DEST="$PREFIX/releases/$VERSION"
if [ "$(readlink -f "$RELEASE_DIR")" != "$(readlink -f "$DEST")" ]; then
  run rm -rf "$DEST.tmp"
  run mkdir -p "$DEST.tmp"
  run cp -a "$RELEASE_DIR/." "$DEST.tmp/"
  run rm -rf "$DEST"
  run mv "$DEST.tmp" "$DEST"
fi
run chown -R root:root "$DEST"
run ln -sfn "$DEST" "$PREFIX/current.new"
run mv -T "$PREFIX/current.new" "$PREFIX/current"
for b in nyqctl nyqorix-node nyqorix-control; do run ln -sfn "$PREFIX/current/bin/$b" "/usr/local/bin/$b"; done
ok "$PREFIX/current → $VERSION"

step "Настройки"
if [ ! -f "$ETC/control.toml" ]; then
  sed -e "s/^allow_experimental = false/allow_experimental = $([ $EXPERIMENTAL = 1 ] && echo true || echo false)/" \
    "$DEPLOY_DIR/config/control.example.toml" | write_file "$ETC/control.toml" 0640 "root:$SVC_USER"
  ok "создан $ETC/control.toml"
else
  ok "оставлен существующий $ETC/control.toml"
fi
if [ ! -f "$ETC/node.toml" ]; then
  # public_ips must be addresses: the given IP, else the interface address
  # if it is public, else nothing (only shown to users as "your IP").
  pubs=""
  if [[ "$PUBLIC_HOST" =~ ^[0-9.]+$|: ]]; then pubs="\"$PUBLIC_HOST\""
  elif [ -n "$IP4" ] && ! is_private4 "$IP4"; then pubs="\"$IP4\""; fi
  if [ -n "$IP6" ] && [ "$IPV6_EGRESS" = true ]; then pubs+="${pubs:+, }\"$IP6\""; fi
  sed -e "s/@SERVER_ID@/$SERVER_ID/" -e "s/@EGRESS@/$EGRESS/" -e "s/@PUBLIC_IP@/$pubs/" -e "s/@IPV6_EGRESS@/$IPV6_EGRESS/" \
    "$DEPLOY_DIR/config/node.example.toml" | write_file "$ETC/node.toml" 0640 "root:$SVC_USER"
  if [ $WG_MODULE = 0 ]; then run sed -i '/^\[wireguard\]/,/^\[/ s/^enabled = true/enabled = false/' "$ETC/node.toml"; fi
  ok "создан $ETC/node.toml"
else
  ok "оставлен существующий $ETC/node.toml"
fi
run "$PREFIX/current/bin/nyqorix-node" --config "$ETC/node.toml" check-config

step "Сетевые настройки ядра"
printf '%s\n' "$SYSCTL_CONTENT" | write_file "$SYSCTL_FILE" 0644 root:root
# Container-based VPS (LXC/OpenVZ) may refuse global keys such as
# net.core.rmem_max: that only costs some throughput. Forwarding is required.
if ! run sysctl -q -p "$SYSCTL_FILE" 2>/dev/null; then
  warn "часть параметров $SYSCTL_FILE не применилась (контейнерный VPS?) — буферы UDP останутся системными"
fi
if [ "$DRY_RUN" = 0 ] && [ "$(cat /proc/sys/net/ipv4/ip_forward)" != 1 ]; then
  run sysctl -q -w net.ipv4.ip_forward=1 || die "не удалось включить пересылку пакетов (net.ipv4.ip_forward): VPN не сможет выпускать клиентов в интернет"
fi
echo wireguard | write_file "$MODULES_FILE" 0644 root:root
if [ $WG_MODULE = 1 ] && [ ! -d /sys/module/wireguard ]; then run modprobe wireguard; fi
if [ $TUN_FIX = 1 ]; then
  echo "KERNEL==\"tun\", GROUP=\"$SVC_USER\", MODE=\"0660\"" | write_file /etc/udev/rules.d/60-nyqorix-tun.rules 0644 root:root
  run chgrp "$SVC_USER" /dev/net/tun
  run chmod 0660 /dev/net/tun
fi
ok "пересылка включена$([ $WG_MODULE = 1 ] && echo ", модуль wireguard загружен")"

step "Ключи и токены (создаются один раз, права 0600)"
secure() { for f in "$@"; do [ -e "$f" ] && run chown "$SVC_USER:$SVC_USER" "$f" && run chmod 0600 "$f"; done; return 0; }
run "$PREFIX/current/bin/nyqorix-control" --config "$ETC/control.toml" init
secure "$ETC/admin.token"
run chown -R "$SVC_USER:$SVC_USER" "$STATE"
run "$PREFIX/current/bin/nyqorix-node" --config "$ETC/node.toml" init-keys
run chown -R "$SVC_USER:$SVC_USER" "$ETC/keys"
ok "ключи сервера: $ETC/keys"

step "Службы systemd"
for u in nyqorix-control.service nyqorix-node.service nyqorix-backup.service nyqorix-backup.timer nyqorix-healthcheck.service nyqorix-healthcheck.timer; do
  write_file "$UNIT_DIR/$u" 0644 root:root <"$DEPLOY_DIR/systemd/$u"
done
run systemctl daemon-reload
run systemctl enable --quiet nyqorix-control.service nyqorix-node.service nyqorix-backup.timer nyqorix-healthcheck.timer

if [ $START = 1 ]; then
  run systemctl restart nyqorix-control.service
  if [ "$DRY_RUN" = 0 ]; then
    wait_http "http://127.0.0.1:7800/healthz" 20 || die "control plane не запустился: journalctl -u nyqorix-control -n 50"
  fi
  if [ ! -f "$ETC/node.token" ]; then
    args=(--id "$SERVER_ID" --name "$SERVER_NAME" --host "$PUBLIC_HOST" --token-out "$ETC/node.token")
    [ -n "$COUNTRY" ] && args+=(--country "$COUNTRY")
    run "$PREFIX/current/bin/nyqctl" --token-file "$ETC/admin.token" server add "${args[@]}"
    secure "$ETC/node.token"
  fi
  run systemctl restart nyqorix-node.service
  run systemctl start nyqorix-backup.timer nyqorix-healthcheck.timer
  if [ "$DRY_RUN" = 0 ]; then
    wait_http "http://127.0.0.1:9810/health" 30 || die "узел не запустился: journalctl -u nyqorix-node -n 50"
  fi
  run touch "$DEST/.ok"
  ok "службы запущены"
  if [ "$DRY_RUN" = 0 ] && [ ! -s "$BACKUPS/LATEST" ]; then
    "$DEPLOY_DIR/backup.sh" --quiet && ok "первая резервная копия: $(cat "$BACKUPS/LATEST")"
  fi
else
  warn "службы не запущены (--no-start). Запуск: systemctl start nyqorix-control nyqorix-node"
fi

# --------------------------------------------------------------- firewall --
if [ $UFW_ACTIVE = 1 ]; then
  step "ufw"
  UFW_CMDS=("ufw allow 51820/udp" "ufw allow 8443/udp" "ufw allow 8443/tcp"
            "ufw route allow in on wg0 out on $EGRESS" "ufw route allow in on nqx0 out on $EGRESS")
  if [ $CONFIGURE_FW = 1 ] && confirm "Добавить правила ufw: ${UFW_CMDS[*]}?"; then
    for c in "${UFW_CMDS[@]}"; do read -r -a argv <<<"$c"; run "${argv[@]}"; done
    ok "правила ufw добавлены"
  else
    warn "ufw не изменён. Выполните вручную (или запустите установщик с --configure-firewall):"
    for c in "${UFW_CMDS[@]}"; do info "      sudo $c"; done
  fi
fi

[ "$DRY_RUN" = 1 ] && { info ""; info "dry-run завершён: система не изменена."; exit 0; }

step "Проверка"
"$DEPLOY_DIR/healthcheck.sh" || warn "проверка нашла проблемы (см. выше)."
cat <<DONE

${C_GRN}Готово.${C_RST} Дальше:
  1. Добавьте устройство и покажите QR-код для приложения:
       sudo nyqctl device add "Мой телефон"
  2. В приложении: «Добавить профиль» → «Сканировать».
  Состояние:  sudo nyqctl status      Журналы: journalctl -u nyqorix-node -u nyqorix-control
  Обновление: sudo $PREFIX/current/deploy/update.sh <релиз.tar.gz>
  Резервная копия: sudo $PREFIX/current/deploy/backup.sh
DONE
