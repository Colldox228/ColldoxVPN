#!/usr/bin/env bash
# Removes Nyqorix VPN services, interfaces, the nftables table and system files.
#   sudo ./uninstall.sh [--purge] [--yes]
# Without --purge, configuration, keys, the database and backups are kept
# (/etc/nyqorix, /var/lib/nyqorix, /var/backups/nyqorix).

# shellcheck source-path=SCRIPTDIR
DEPLOY_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
source "$DEPLOY_DIR/lib.sh"

PURGE=0
for a in "$@"; do case "$a" in --purge) PURGE=1 ;; --yes|-y) ASSUME_YES=1 ;; *) die "неизвестный параметр: $a" ;; esac; done
need_root

info "Будут удалены: службы Nyqorix VPN, интерфейсы wg0/nqx0, таблица nftables inet nyqorix,"
info "  $SYSCTL_FILE (пересылка пакетов будет выключена после перезагрузки), $MODULES_FILE, $PREFIX."
[ $PURGE = 1 ] && warn "--purge: также настройки, КЛЮЧИ, БАЗА УСТРОЙСТВ и резервные копии. Все выданные профили перестанут работать навсегда."
[ $PURGE = 0 ] && info "  Настройки, ключи, база и резервные копии сохранятся."
confirm "Удалить Nyqorix VPN?" || exit 1

systemctl disable --now nyqorix-node nyqorix-control nyqorix-backup.timer nyqorix-healthcheck.timer 2>/dev/null || true
if [ -x "$PREFIX/current/bin/nyqorix-node" ] && [ -f "$ETC/node.toml" ]; then
  "$PREFIX/current/bin/nyqorix-node" --config "$ETC/node.toml" teardown || warn "teardown завершился с ошибкой"
fi
nft delete table inet nyqorix 2>/dev/null || true
for u in nyqorix-control.service nyqorix-node.service nyqorix-backup.service nyqorix-backup.timer nyqorix-healthcheck.service nyqorix-healthcheck.timer; do
  rm -f "$UNIT_DIR/$u"
done
systemctl daemon-reload
rm -f "$SYSCTL_FILE" "$MODULES_FILE" /etc/udev/rules.d/60-nyqorix-tun.rules
for b in nyqctl nyqorix-node nyqorix-control; do
  [ "$(readlink "/usr/local/bin/$b")" = "$PREFIX/current/bin/$b" ] && rm -f "/usr/local/bin/$b"
done
rm -rf "$PREFIX"
if [ $PURGE = 1 ]; then
  rm -rf "$ETC" "$STATE" "$BACKUPS"
  userdel "$SVC_USER" 2>/dev/null || true
fi
ok "Nyqorix VPN удалён$([ $PURGE = 0 ] && echo " (данные сохранены в $ETC, $STATE, $BACKUPS)")"
info "Пересылка пакетов остаётся включённой до перезагрузки (выключить сейчас: sysctl -w net.ipv4.ip_forward=0 — если она не нужна другим службам)."
