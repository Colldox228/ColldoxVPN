#!/usr/bin/env bash
# Updates Nyqorix VPN to a new release with automatic rollback.
#   sudo ./update.sh nyqorix-<version>-<arch>.tar.gz [--yes]
#
# 1. verifies the archive checksum (<archive>.sha256 next to it, if present);
# 2. checks that the new binaries run and accept the current configuration;
# 3. makes a backup (database, keys, configuration);
# 4. switches /opt/nyqorix/current, restarts the services;
# 5. if the services are not healthy within 30 s, switches back.
# Configuration files are never replaced by an update.

# shellcheck source-path=SCRIPTDIR
DEPLOY_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
source "$DEPLOY_DIR/lib.sh"

ARCHIVE=""
for a in "$@"; do case "$a" in --yes|-y) ASSUME_YES=1 ;; *) ARCHIVE=$a ;; esac; done
[ -n "$ARCHIVE" ] && [ -f "$ARCHIVE" ] || die "укажите архив релиза: $0 nyqorix-<версия>-<arch>.tar.gz"
need_root
[ -L "$PREFIX/current" ] || die "Nyqorix VPN не установлен ($PREFIX/current нет) — используйте install.sh"

if [ -f "$ARCHIVE.sha256" ]; then
  (cd "$(dirname "$ARCHIVE")" && sha256sum -c --quiet "$(basename "$ARCHIVE").sha256") || die "контрольная сумма архива не совпадает"
  ok "контрольная сумма совпадает"
else
  warn "нет файла $ARCHIVE.sha256 — целостность архива не проверена"
  confirm "Продолжить без проверки?" || exit 1
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
tar -C "$work" -xzf "$ARCHIVE"
src=$(find "$work" -mindepth 1 -maxdepth 1 -type d | head -1)
[ -f "$src/VERSION" ] || die "в архиве нет VERSION — это не релиз Nyqorix VPN"
NEW=$(cat "$src/VERSION")
OLD=$(current_version)
[ "$NEW" != "$OLD" ] || { ok "версия $NEW уже установлена"; exit 0; }

step "Проверка новой версии $NEW"
"$src/bin/nyqorix-node" --version >/dev/null || die "новые бинарники не запускаются на этой машине"
"$src/bin/nyqorix-node" --config "$ETC/node.toml" check-config || die "новая версия не принимает текущий $ETC/node.toml — обновление отменено, ничего не изменено"
if portal_installed; then
  [ -x "$src/bin/nyqorix-portal" ] || die "в новой версии нет nyqorix-portal, а портал установлен — обновление отменено, ничего не изменено"
  "$src/bin/nyqorix-portal" --config "$PORTAL_CONF" check-config >/dev/null ||
    die "новая версия не принимает текущий $PORTAL_CONF — обновление отменено, ничего не изменено"
fi
ok "конфигурация совместима"

info "  Обновление $OLD → $NEW. Службы перезапустятся (WireGuard-клиенты переподключатся за секунды, NQX — автоматически)."
confirm "Обновить?" || exit 1

step "Резервная копия перед обновлением"
"$DEPLOY_DIR/backup.sh" --quiet
BACKUP=$(cat "$BACKUPS/LATEST")
ok "$BACKUP"

step "Установка"
DEST="$PREFIX/releases/$NEW"
rm -rf "$DEST"
cp -a "$src" "$DEST"
chown -R root:root "$DEST"
echo "$BACKUP" >"$DEST/.pre-update-backup"
echo "$OLD" >"$DEST/.previous"
switch_to() {
  ln -sfn "$PREFIX/releases/$1" "$PREFIX/current.new"
  mv -T "$PREFIX/current.new" "$PREFIX/current"
  install_units "$PREFIX/current"
  systemctl daemon-reload
  # A crashing release trips systemd's restart rate limit; clear it so the
  # (re)started version is not refused.
  systemctl reset-failed nyqorix-control nyqorix-node 2>/dev/null || true
  systemctl restart nyqorix-control
  wait_http http://127.0.0.1:7800/healthz 20 || return 1
  systemctl restart nyqorix-node
  wait_http "http://127.0.0.1:9810/health" 30 || return 1
  restart_portal || return 1
}
if switch_to "$NEW"; then
  touch "$DEST/.ok"
  ok "работает версия $NEW"
else
  warn "новая версия не запустилась — возвращаю $OLD"
  journalctl -u nyqorix-control -u nyqorix-node -u "$PORTAL_UNIT" -n 30 --no-pager || true
  if switch_to "$OLD"; then
    die "обновление отменено, работает прежняя версия $OLD. Причина — в журнале выше."
  fi
  die "прежняя версия тоже не запустилась. Восстановите копию: $PREFIX/current/deploy/restore.sh $BACKUP"
fi

# Keep the three newest releases (and always the current one).
mapfile -t olds < <(ls -1t "$PREFIX/releases" | tail -n +4)
for r in "${olds[@]}"; do [ "$r" = "$NEW" ] || rm -rf "${PREFIX:?}/releases/$r"; done
"$PREFIX/current/deploy/healthcheck.sh" --quiet || true
ok "обновление завершено. Откат: sudo $PREFIX/current/deploy/rollback.sh"
