#!/usr/bin/env bash
# Removes Nyqorix VPN services (the portal too), interfaces, the nftables
# table and system files.
#   sudo ./uninstall.sh [--purge] [--yes]
# Without --purge, configuration, keys, the databases and backups are kept
# (/etc/nyqorix, /var/lib/nyqorix, /var/lib/nyqorix-portal, /var/backups/nyqorix).
# Caddy (installed for the portal's domain) stays installed; the Caddyfile the
# installer wrote is replaced by the one it found, and Caddy is stopped if
# there was none.

# shellcheck source-path=SCRIPTDIR
DEPLOY_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
source "$DEPLOY_DIR/lib.sh"

PURGE=0
for a in "$@"; do case "$a" in --purge) PURGE=1 ;; --yes|-y) ASSUME_YES=1 ;; *) die "неизвестный параметр: $a" ;; esac; done
need_root

info "Будут удалены: службы Nyqorix VPN, интерфейсы wg0/nqx0, таблица nftables inet nyqorix,"
info "  $SYSCTL_FILE (пересылка пакетов будет выключена после перезагрузки), $MODULES_FILE, $PREFIX."
if portal_installed || [ -f "$UNIT_DIR/$PORTAL_UNIT" ]; then
  info "  Портал: служба $PORTAL_UNIT$(grep -qs nyqorix-portal /etc/caddy/Caddyfile && echo ", сайт в Caddy (/etc/caddy/Caddyfile)")."
fi
[ $PURGE = 1 ] && warn "--purge: также настройки, КЛЮЧИ, БАЗА УСТРОЙСТВ, база портала (балансы, платежи) и резервные копии. Все выданные профили перестанут работать навсегда."
[ $PURGE = 0 ] && info "  Настройки, ключи, база и резервные копии сохранятся."
confirm "Удалить Nyqorix VPN?" || exit 1

systemctl disable --now "$PORTAL_UNIT" 2>/dev/null || true
systemctl disable --now nyqorix-node nyqorix-control nyqorix-backup.timer nyqorix-healthcheck.timer 2>/dev/null || true
if [ -x "$PREFIX/current/bin/nyqorix-node" ] && [ -f "$ETC/node.toml" ]; then
  "$PREFIX/current/bin/nyqorix-node" --config "$ETC/node.toml" teardown || warn "teardown завершился с ошибкой"
fi
nft delete table inet nyqorix 2>/dev/null || true
for u in "${CORE_UNITS[@]}" "$PORTAL_UNIT"; do
  rm -f "$UNIT_DIR/$u"
done
systemctl daemon-reload
# The portal's site in Caddy: back to the Caddyfile found at install time.
if grep -qs 'nyqorix-portal' /etc/caddy/Caddyfile; then
  if [ -f /etc/caddy/Caddyfile.before-nyqorix ]; then
    mv -f /etc/caddy/Caddyfile.before-nyqorix /etc/caddy/Caddyfile
    systemctl reload-or-restart caddy 2>/dev/null || true
  else
    rm -f /etc/caddy/Caddyfile
    systemctl disable --now caddy 2>/dev/null || true
  fi
  info "  Caddy больше не обслуживает сайт портала (пакет caddy остался: apt remove caddy, если он не нужен)."
fi
rm -f /etc/caddy/nyqorix-portal.caddy
rm -f "$SYSCTL_FILE" "$MODULES_FILE" /etc/udev/rules.d/60-nyqorix-tun.rules
for b in nyqctl nyqorix-node nyqorix-control nyqorix-portal; do
  [ "$(readlink "/usr/local/bin/$b")" = "$PREFIX/current/bin/$b" ] && rm -f "/usr/local/bin/$b"
done
rm -rf "$PREFIX"
if [ $PURGE = 1 ]; then
  rm -rf "$ETC" "$STATE" "$BACKUPS" "$PORTAL_STATE"
  userdel "$SVC_USER" 2>/dev/null || true
  userdel "$PORTAL_USER" 2>/dev/null || true
fi
ok "Nyqorix VPN удалён$([ $PURGE = 0 ] && echo " (данные сохранены в $ETC, $STATE$([ -d "$PORTAL_STATE" ] && echo ", $PORTAL_STATE"), $BACKUPS)")"
info "Пересылка пакетов остаётся включённой до перезагрузки (выключить сейчас: sysctl -w net.ipv4.ip_forward=0 — если она не нужна другим службам)."
