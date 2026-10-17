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
#
# Nyqorix portal (Telegram bot, website, personal cabinet, admin panel):
#   --portal                  also install the portal (service nyqorix-portal)
#   --bot-token-file FILE     bot token from @BotFather (required the first time)
#   --owner TG_ID             your Telegram user id: full rights in the admin
#                             panel (required the first time; repeatable)
#   --domain DOMAIN           public site https://DOMAIN: after a separate
#                             confirmation installs Caddy (TLS, ports 80/443),
#                             bot in webhook mode. Without it nothing is exposed:
#                             the site is on 127.0.0.1:8090 only (ssh -L), the
#                             bot uses long polling.
#   --cryptobot-token-file F  also accept payments through CryptoBot
#   --bot-api-url URL         Bot API server (default https://api.telegram.org)

# shellcheck source-path=SCRIPTDIR
DEPLOY_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
source "$DEPLOY_DIR/lib.sh"
RELEASE_DIR="$(cd "$DEPLOY_DIR/.." && pwd)"

PUBLIC_HOST="" SERVER_ID="" SERVER_NAME="" COUNTRY="" EXPERIMENTAL=0 CONFIGURE_FW=0 START=1
PORTAL=0 BOT_TOKEN_FILE="" OWNERS=() DOMAIN="" CRYPTOBOT_TOKEN_FILE="" BOT_API=""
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
    --portal) PORTAL=1; shift ;;
    --bot-token-file) BOT_TOKEN_FILE=$2; shift 2 ;;
    --owner) OWNERS+=("$2"); shift 2 ;;
    --domain) DOMAIN=$2; shift 2 ;;
    --cryptobot-token-file) CRYPTOBOT_TOKEN_FILE=$2; shift 2 ;;
    --bot-api-url) BOT_API=$2; shift 2 ;;
    -h|--help) sed -n '2,37p' "$0"; exit 0 ;;
    *) die "неизвестный параметр: $1 (см. --help)" ;;
  esac
done

need_root "$@"

# ------------------------------------------------------------ portal options --
if [ $PORTAL = 0 ]; then
  if [ -n "$BOT_TOKEN_FILE$DOMAIN$CRYPTOBOT_TOKEN_FILE$BOT_API" ] || [ ${#OWNERS[@]} -gt 0 ]; then
    die "--bot-token-file, --owner, --domain, --cryptobot-token-file и --bot-api-url работают только вместе с --portal"
  fi
fi
# The portal is set up now (--portal) or was before (its configuration is
# kept and reused by every later run).
PORTAL_ON=0
if [ $PORTAL = 1 ] || portal_installed; then PORTAL_ON=1; fi
# A bot token is digits, a colon and 20+ URL-safe characters (never printed).
valid_bot_token() { [[ "$1" =~ ^[0-9]{1,20}:[A-Za-z0-9_-]{20,128}$ ]]; }
BOT_TOKEN=""
if [ $PORTAL = 1 ]; then
  if [ -n "$BOT_TOKEN_FILE" ]; then
    [ -r "$BOT_TOKEN_FILE" ] || die "нет файла $BOT_TOKEN_FILE (--bot-token-file): сохраните в него токен бота от @BotFather"
    BOT_TOKEN=$(tr -d '[:space:]' <"$BOT_TOKEN_FILE")
    valid_bot_token "$BOT_TOKEN" || die "в $BOT_TOKEN_FILE не токен бота (ожидается вид 123456789:AA… — его выдаёт @BotFather командой /newbot)"
  elif [ ! -s "$PORTAL_ETC/bot.token" ]; then
    die "для портала нужен токен бота: --bot-token-file <файл> (создайте бота в @BotFather командой /newbot)"
  fi
  for o in "${OWNERS[@]}"; do
    [[ "$o" =~ ^[1-9][0-9]{0,19}$ ]] || die "--owner $o: нужен числовой Telegram id (узнать свой: @userinfobot)"
  done
  if [ ${#OWNERS[@]} = 0 ] && ! portal_installed; then
    die "укажите владельца: --owner <ваш Telegram id> (узнать: напишите @userinfobot) — он получит доступ к админке"
  fi
  if [ -n "$DOMAIN" ]; then
    DOMAIN=$(printf '%s' "$DOMAIN" | tr 'A-Z' 'a-z')
    DOMAIN=${DOMAIN#https://}; DOMAIN=${DOMAIN%/}
    domain_re='^([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z][a-z0-9-]{0,61}[a-z0-9]$'
    [[ "$DOMAIN" =~ $domain_re ]] ||
      die "--domain $DOMAIN: нужно доменное имя, например vpn.example.com (без https:// и пути)"
  fi
  if [ -n "$CRYPTOBOT_TOKEN_FILE" ]; then
    [ -r "$CRYPTOBOT_TOKEN_FILE" ] || die "нет файла $CRYPTOBOT_TOKEN_FILE (--cryptobot-token-file)"
    [[ "$(tr -d '[:space:]' <"$CRYPTOBOT_TOKEN_FILE")" =~ ^[0-9]+:[A-Za-z0-9_-]{10,}$ ]] ||
      die "в $CRYPTOBOT_TOKEN_FILE не токен Crypto Pay (вид 12345:AA…, @CryptoBot → Crypto Pay → My Apps)"
  fi
  if [ -n "$BOT_API" ]; then
    BOT_API=${BOT_API%/}
    url_re='^https?://[][A-Za-z0-9.:_-]+(/[A-Za-z0-9._~/-]*)?$'
    [[ "$BOT_API" =~ $url_re ]] || die "--bot-api-url $BOT_API: нужен адрес вида https://api.telegram.org"
  fi
fi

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
if [ $PORTAL_ON = 1 ] && [ ! -x "$RELEASE_DIR/bin/nyqorix-portal" ]; then
  die "в релизе нет bin/nyqorix-portal — для портала нужен релиз с ним"
fi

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
if [ $PORTAL_ON = 1 ] && ! systemctl is-active --quiet nyqorix-portal 2>/dev/null; then
  port_busy -t 8090 && conflicts+=("TCP 127.0.0.1:8090 (портал)")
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

# Public site: Caddy needs ports 80 and 443 for itself, and the domain must
# point here, or no certificate can be issued.
CADDY_BLOCKED=""
if [ -n "$DOMAIN" ]; then
  if ! systemctl is-active --quiet caddy 2>/dev/null; then
    for p in 80 443; do port_busy -t "$p" && CADDY_BLOCKED+="${CADDY_BLOCKED:+, }$p/tcp"; done
  fi
  DOMAIN_IPS=$(getent ahosts "$DOMAIN" 2>/dev/null | awk '{print $1}' | sort -u | tr '\n' ' ' || true)
  case " $DOMAIN_IPS " in
    *" ${IP4:-none} "*|*" ${IP6:-none} "*|*" $PUBLIC_HOST "*) ok "домен $DOMAIN указывает на этот сервер" ;;
    "  ") warn "домен $DOMAIN пока не находится в DNS — создайте запись A (и AAAA) на ${PUBLIC_HOST}, иначе Caddy не получит сертификат" ;;
    *) warn "домен $DOMAIN указывает на ${DOMAIN_IPS% }, а не на этот сервер ($PUBLIC_HOST) — пока это так, Caddy не получит сертификат" ;;
  esac
fi

# toml_set <section|""> <key> <TOML value>: stdin → stdout with <key> set in
# [section] (top level for ""), everything else (comments too) kept. A
# missing key is added at the end of its section.
toml_set() {
  awk -v sec="$1" -v key="$2" -v val="$3" -v insec="$([ -z "$1" ] && echo 1 || echo 0)" '
    function put() { if (insec && !done) { print key " = " val; done = 1 } }
    /^[[:space:]]*\[/ {
      h = $0; sub(/^[[:space:]]*\[+[[:space:]]*/, "", h); sub(/[[:space:]]*\].*$/, "", h)
      put(); insec = (h == sec); print; next
    }
    insec && !done && $0 ~ ("^[[:space:]]*" key "[[:space:]]*=") { print key " = " val; done = 1; next }
    { print }
    END { if (!done) { if (!insec) print "\n[" sec "]"; print key " = " val } }
  '
}
# toml_get <section|""> <key>: the raw value of <key> in [section] of stdin.
toml_get() {
  awk -v sec="$1" -v key="$2" -v insec="$([ -z "$1" ] && echo 1 || echo 0)" '
    /^[[:space:]]*\[/ { h = $0; sub(/^[[:space:]]*\[+[[:space:]]*/, "", h); sub(/[[:space:]]*\].*$/, "", h); insec = (h == sec); next }
    insec && $0 ~ ("^[[:space:]]*" key "[[:space:]]*=") { v = $0; sub(/^[^=]*=[[:space:]]*/, "", v); sub(/[[:space:]]+#.*$/, "", v); print v; exit }
  '
}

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
if [ $PORTAL_ON = 1 ]; then
  if portal_installed; then p_state="уже установлен — настройки сохраняются"; else p_state="будет установлен"; fi
  p_owners=$(IFS=', '; echo "${OWNERS[*]}")
  p_pay="Telegram Stars"
  { [ -n "$CRYPTOBOT_TOKEN_FILE" ] || grep -qs '^enabled = true' <(sed -n '/^\[payments.cryptobot\]/,/^\[/p' "$PORTAL_CONF"); } && p_pay+=", CryptoBot"
  cat <<PLAN

  Портал Nyqorix (Telegram-бот, сайт, личный кабинет, админка): $p_state
    Служебный пользователь: $PORTAL_USER (без root и без capabilities)
    Настройки и секреты:    $PORTAL_CONF, $PORTAL_ETC/ (секреты 0600)
    Данные:                 $PORTAL_STATE (portal.db, загруженный APK)
    Владельцы (админка):    ${p_owners:-из $PORTAL_CONF}
    Оплата:                 $p_pay
    Токен для control plane: $CONTROL_PORTAL_TOKEN и $PORTAL_CONTROL_TOKEN
                            (один и тот же токен в двух файлах 0600 — по одному на службу)
PLAN
  if [ -n "$DOMAIN" ]; then
    cat <<PLAN
    Сайт:                   https://$DOMAIN — Caddy (TLS, HSTS) → 127.0.0.1:8090
                            (Caddy и порты 80/443 — после отдельного подтверждения)
    Бот:                    webhook https://$DOMAIN/tg/webhook
PLAN
    [ -n "$CADDY_BLOCKED" ] && warn "порты $CADDY_BLOCKED заняты другой программой — Caddy поставить не получится; нужен свой reverse proxy на 127.0.0.1:8090."
  elif ! portal_installed || ! grep -qs '^public_url *= *"https://' "$PORTAL_CONF"; then
    cat <<PLAN
    Сайт:                   только 127.0.0.1:8090 — в интернет ничего не открывается
                            (админка: ssh -L 8090:127.0.0.1:8090 <пользователь>@<сервер>)
    Бот:                    long polling (входящие соединения не нужны)
PLAN
  else
    echo "    Сайт:                   $(toml_get "" public_url <"$PORTAL_CONF" | tr -d '"') (как в $PORTAL_CONF)"
  fi
fi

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
if [ $PORTAL_ON = 1 ]; then
  if ! id -u "$PORTAL_USER" >/dev/null 2>&1; then
    run useradd --system --home-dir "$PORTAL_STATE" --no-create-home --shell /usr/sbin/nologin "$PORTAL_USER"
  fi
  # Only the portal reads its secrets; root:portal for portal.toml (0640).
  run install -d -m 0700 -o "$PORTAL_USER" -g "$PORTAL_USER" "$PORTAL_ETC" "$PORTAL_STATE" "$PORTAL_STATE/downloads"
  ok "портал: $PORTAL_ETC, $PORTAL_STATE (пользователь $PORTAL_USER)"
fi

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
[ $PORTAL_ON = 1 ] && run ln -sfn "$PREFIX/current/bin/nyqorix-portal" /usr/local/bin/nyqorix-portal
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

if [ $PORTAL_ON = 1 ]; then
  # The control plane accepts the portal's token (its own copy, owner $SVC_USER).
  cur=""
  if [ -f "$ETC/control.toml" ]; then cur=$(toml_get "" portal_token_file <"$ETC/control.toml"); fi
  if [ "$cur" != "\"$CONTROL_PORTAL_TOKEN\"" ] && [ -f "$ETC/control.toml" ]; then
    [ -n "$cur" ] && warn "в $ETC/control.toml portal_token_file = $cur — меняю на \"$CONTROL_PORTAL_TOKEN\" (так ожидают портал и deploy/portal-token.sh)"
    { if grep -q '^# *portal_token_file *=' "$ETC/control.toml" && [ -z "$cur" ]; then
        sed "s|^# *portal_token_file *=.*|portal_token_file = \"$CONTROL_PORTAL_TOKEN\"|" "$ETC/control.toml"
      else
        toml_set "" portal_token_file "\"$CONTROL_PORTAL_TOKEN\"" <"$ETC/control.toml"
      fi; } | write_file "$ETC/control.toml" 0640 "root:$SVC_USER"
    ok "$ETC/control.toml: portal_token_file = \"$CONTROL_PORTAL_TOKEN\""
  fi
  if [ ! -f "$PORTAL_CONF" ]; then
    owners=$(IFS=,; echo "${OWNERS[*]}" | sed 's/,/, /g')
    sed -e "s|@PUBLIC_URL@|${DOMAIN:+https://$DOMAIN}|" -e "s|@BOT_MODE@|$([ -n "$DOMAIN" ] && echo webhook || echo polling)|" \
        -e "s|@BOT_API@|${BOT_API:-https://api.telegram.org}|" -e "s|@OWNERS@|$owners|" \
        "$DEPLOY_DIR/config/portal.example.toml" |
      if [ -n "$CRYPTOBOT_TOKEN_FILE" ]; then toml_set payments.cryptobot enabled true; else cat; fi |
      write_file "$PORTAL_CONF" 0640 "root:$PORTAL_USER"
    ok "создан $PORTAL_CONF"
  else
    # Explicit options change only their own keys; the rest stays as edited.
    new=$(cat "$PORTAL_CONF")
    if [ -n "$DOMAIN" ]; then
      new=$(printf '%s\n' "$new" | toml_set "" public_url "\"https://$DOMAIN\"" | toml_set telegram mode '"webhook"')
    fi
    [ -n "$BOT_API" ] && new=$(printf '%s\n' "$new" | toml_set telegram api_base "\"$BOT_API\"")
    [ -n "$CRYPTOBOT_TOKEN_FILE" ] && new=$(printf '%s\n' "$new" | toml_set payments.cryptobot enabled true)
    if [ "$new" != "$(cat "$PORTAL_CONF")" ]; then
      printf '%s\n' "$new" | write_file "$PORTAL_CONF" 0640 "root:$PORTAL_USER"
      ok "обновлён $PORTAL_CONF (только ключи из параметров)"
    else
      ok "оставлен существующий $PORTAL_CONF"
    fi
  fi
fi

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

if [ $PORTAL_ON = 1 ]; then
  step "Портал: секреты и база данных"
  # nyqorix-control init (above) created the control plane's copy of the
  # portal token; the portal gets the same token in its own 0600 file.
  secure "$CONTROL_PORTAL_TOKEN"
  if [ "$DRY_RUN" = 1 ]; then
    info "    [dry-run] $CONTROL_PORTAL_TOKEN → $PORTAL_CONTROL_TOKEN (0600, $PORTAL_USER)"
  elif [ -s "$CONTROL_PORTAL_TOKEN" ]; then
    if [ -f "$PORTAL_CONTROL_TOKEN" ] && ! cmp -s "$CONTROL_PORTAL_TOKEN" "$PORTAL_CONTROL_TOKEN"; then
      warn "$PORTAL_CONTROL_TOKEN отличался от токена control plane — заменён (источник: $CONTROL_PORTAL_TOKEN)"
    fi
    write_file "$PORTAL_CONTROL_TOKEN" 0600 "$PORTAL_USER:$PORTAL_USER" <"$CONTROL_PORTAL_TOKEN"
  else
    die "control plane не создал $CONTROL_PORTAL_TOKEN (portal_token_file в $ETC/control.toml)"
  fi
  if [ -n "$BOT_TOKEN" ]; then
    if [ -s "$PORTAL_ETC/bot.token" ] && [ "$(tr -d '[:space:]' <"$PORTAL_ETC/bot.token")" != "$BOT_TOKEN" ]; then
      warn "токен бота заменён на новый из $BOT_TOKEN_FILE"
    fi
    printf '%s\n' "$BOT_TOKEN" | write_file "$PORTAL_ETC/bot.token" 0600 "$PORTAL_USER:$PORTAL_USER"
    BOT_TOKEN=""
  fi
  if [ -n "$CRYPTOBOT_TOKEN_FILE" ]; then
    { tr -d '[:space:]' <"$CRYPTOBOT_TOKEN_FILE"; echo; } | write_file "$PORTAL_ETC/cryptobot.token" 0600 "$PORTAL_USER:$PORTAL_USER"
  fi
  # Webhook secret (Telegram sends it back in a header): created once.
  if [ -n "$DOMAIN" ] || grep -qs '^mode *= *"webhook"' "$PORTAL_CONF"; then
    if [ ! -s "$PORTAL_ETC/webhook.secret" ]; then
      head -c 32 /dev/urandom | base64 | tr '+/' '-_' | tr -d '=\n' | write_file "$PORTAL_ETC/webhook.secret" 0600 "$PORTAL_USER:$PORTAL_USER"
    fi
  fi
  init_args=()
  for o in "${OWNERS[@]}"; do init_args+=(--owner "$o"); done
  run "$PREFIX/current/bin/nyqorix-portal" --config "$PORTAL_CONF" init "${init_args[@]}"
  run chown -R "$PORTAL_USER:$PORTAL_USER" "$PORTAL_STATE"
  for f in "$PORTAL_ETC"/*; do
    if [ -f "$f" ]; then run chown "$PORTAL_USER:$PORTAL_USER" "$f"; run chmod 0600 "$f"; fi
  done
  run "$PREFIX/current/bin/nyqorix-portal" --config "$PORTAL_CONF" check-config
  ok "секреты портала: $PORTAL_ETC (0600, владелец $PORTAL_USER)"
  if [ -n "$BOT_TOKEN_FILE" ]; then info "  Файл $BOT_TOKEN_FILE больше не нужен — удалите его: shred -u $BOT_TOKEN_FILE"; fi
fi

step "Службы systemd"
units=("${CORE_UNITS[@]}")
[ $PORTAL_ON = 1 ] && units+=("$PORTAL_UNIT")
for u in "${units[@]}"; do
  write_file "$UNIT_DIR/$u" 0644 root:root <"$DEPLOY_DIR/systemd/$u"
done
run systemctl daemon-reload
run systemctl enable --quiet nyqorix-control.service nyqorix-node.service nyqorix-backup.timer nyqorix-healthcheck.timer
[ $PORTAL_ON = 1 ] && run systemctl enable --quiet "$PORTAL_UNIT"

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
  if [ $PORTAL_ON = 1 ]; then
    if [ "$DRY_RUN" = 1 ]; then
      run systemctl restart "$PORTAL_UNIT"
    else
      restart_portal || die "портал не запустился: journalctl -u $PORTAL_UNIT -n 50 (частая причина — нет связи с api.telegram.org или неверный токен бота)"
    fi
  fi
  run touch "$DEST/.ok"
  ok "службы запущены"
  if [ "$DRY_RUN" = 0 ] && [ ! -s "$BACKUPS/LATEST" ]; then
    "$DEPLOY_DIR/backup.sh" --quiet && ok "первая резервная копия: $(cat "$BACKUPS/LATEST")"
  fi
else
  warn "службы не запущены (--no-start). Запуск: systemctl start nyqorix-control nyqorix-node$([ $PORTAL_ON = 1 ] && echo " $PORTAL_UNIT")"
fi

# ------------------------------------------------------- public site (Caddy) --
CADDY_OK=0
if [ -n "$DOMAIN" ]; then
  step "Сайт https://$DOMAIN"
  site_hint="портал слушает только $(portal_local_url): направьте на него свой reverse proxy с TLS для https://$DOMAIN (заголовок X-Forwarded-For)"
  if [ -n "$CADDY_BLOCKED" ]; then
    warn "порты $CADDY_BLOCKED заняты другой программой — Caddy не устанавливается; $site_hint"
  elif ! confirm "Установить Caddy (TLS-сертификат Let's Encrypt, HSTS) и открыть сайт https://$DOMAIN в интернет — порты 80 и 443?"; then
    warn "Caddy не установлен: $site_hint"
  else
    if ! command -v caddy >/dev/null; then
      log=/var/log/nyqorix-install.log
      if [ "$DRY_RUN" = 1 ]; then
        info "    [dry-run] apt-get install caddy"
      else
        apt-get update -qq >>"$log" 2>&1 || warn "apt-get update не удался (см. $log)"
        # (Read fully, not `| grep -q`: with pipefail an early exit of grep
        # makes apt-cache fail with SIGPIPE.)
        cand=$(apt-cache policy caddy 2>/dev/null | sed -n 's/^ *Candidate: *//p')
        if [ -n "$cand" ] && [ "$cand" != "(none)" ]; then
          env DEBIAN_FRONTEND=noninteractive apt-get install -y -qq caddy >>"$log" 2>&1 || die "не удалось установить caddy (см. $log)"
          ok "Caddy установлен ($(caddy version 2>/dev/null | cut -d' ' -f1))"
        else
          warn "в репозиториях этой системы нет пакета caddy (так в Ubuntu 22.04): установите Caddy по инструкции https://caddyserver.com/docs/install#debian-ubuntu-raspbian и запустите install.sh ещё раз с теми же параметрами."
        fi
      fi
    fi
    if command -v caddy >/dev/null || [ "$DRY_RUN" = 1 ]; then
      caddyfile=$(sed "s/@DOMAIN@/$DOMAIN/g" "$DEPLOY_DIR/config/Caddyfile.portal")
      if [ -f /etc/caddy/Caddyfile ] && ! grep -q 'nyqorix-portal' /etc/caddy/Caddyfile && ! grep -q '/usr/share/caddy' /etc/caddy/Caddyfile; then
        # Somebody's own Caddy configuration: never replaced.
        printf '%s\n' "$caddyfile" | write_file /etc/caddy/nyqorix-portal.caddy 0644 root:root
        warn "в /etc/caddy/Caddyfile ваша собственная конфигурация — она не изменена. Добавьте в неё строку «import /etc/caddy/nyqorix-portal.caddy» и выполните: systemctl reload caddy"
      else
        if [ -f /etc/caddy/Caddyfile ] && ! grep -q 'nyqorix-portal' /etc/caddy/Caddyfile && [ ! -e /etc/caddy/Caddyfile.before-nyqorix ]; then
          run cp -a /etc/caddy/Caddyfile /etc/caddy/Caddyfile.before-nyqorix
        fi
        printf '%s\n' "$caddyfile" | write_file /etc/caddy/Caddyfile 0644 root:root
        run caddy validate --config /etc/caddy/Caddyfile --adapter caddyfile >/dev/null 2>&1 || die "caddy validate отклонил /etc/caddy/Caddyfile"
        run systemctl enable --quiet caddy
        run systemctl reload-or-restart caddy
        CADDY_OK=1
        ok "Caddy: https://$DOMAIN → $(portal_local_url) (сертификат Caddy получит сам за минуту-две)"
      fi
    fi
  fi
fi

# --------------------------------------------------------------- firewall --
if [ $UFW_ACTIVE = 1 ]; then
  step "ufw"
  UFW_CMDS=("ufw allow 51820/udp" "ufw allow 8443/udp" "ufw allow 8443/tcp"
            "ufw route allow in on wg0 out on $EGRESS" "ufw route allow in on nqx0 out on $EGRESS")
  [ $CADDY_OK = 1 ] && UFW_CMDS+=("ufw allow 80/tcp" "ufw allow 443/tcp")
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
if [ $PORTAL_ON = 1 ]; then
  first_owner=${OWNERS[0]:-<ваш Telegram id>}
  cat <<DONE

${C_BLD}Портал (бот и сайт):${C_RST}
  • Напишите вашему боту /start — должно прийти меню. Владелец получает вход в админку командой /admin.
  • Ссылка входа в админку из консоли (одноразовая, 10 минут):
       sudo nyqorix-portal login-link --admin $first_owner
  Журнал: journalctl -u $PORTAL_UNIT     Проверка: sudo nyqorix-portal check-config
  Смена токена портала для control plane: sudo $PREFIX/current/deploy/portal-token.sh rotate
DONE
  if grep -qs '^public_url *= *"https://' "$PORTAL_CONF"; then
    url=$(toml_get "" public_url <"$PORTAL_CONF" | tr -d '"')
    cat <<DONE
  • Сайт: $url (вход в админку: $url/login?scope=admin).
  • В @BotFather: /setdomain → ваш бот → ${url#https://} — без этого не работает кнопка входа через Telegram на сайте.
  • CryptoBot (если включён): адрес webhook в @CryptoBot → Crypto Pay → My Apps: $url/pay/cryptobot
DONE
  else
    cat <<DONE
  • Сайт открыт только на сервере (127.0.0.1:8090). С компьютера: ssh -L 8090:127.0.0.1:8090 root@$PUBLIC_HOST
    и откройте ссылку входа в браузере. Публичный сайт: install.sh --portal --domain vpn.example.com
DONE
  fi
fi
