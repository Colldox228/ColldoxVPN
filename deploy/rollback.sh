#!/usr/bin/env bash
# Switches back to the previous (or a given) installed release.
#   sudo ./rollback.sh [version] [--yes]
# If the database was migrated by the newer version, the older binary refuses
# to start (it never downgrades a schema); then restore the backup taken
# right before the update (offered below).

# shellcheck source-path=SCRIPTDIR
DEPLOY_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
source "$DEPLOY_DIR/lib.sh"

TARGET=""
for a in "$@"; do case "$a" in --yes|-y) ASSUME_YES=1 ;; *) TARGET=$a ;; esac; done
need_root
CUR=$(current_version)
CUR_DIR="$PREFIX/releases/$CUR"
if [ -z "$TARGET" ]; then
  TARGET=$(cat "$CUR_DIR/.previous" 2>/dev/null || true)
  # Otherwise the newest other release that has run successfully (.ok);
  # a release whose update failed is never chosen automatically.
  if [ -z "$TARGET" ]; then
    while IFS= read -r d; do
      [ "$d" != "$CUR" ] && [ -f "$PREFIX/releases/$d/.ok" ] && { TARGET=$d; break; }
    done < <(ls -1t "$PREFIX/releases")
  fi
fi
[ -n "$TARGET" ] && [ -d "$PREFIX/releases/$TARGET" ] || {
  info "Установленные версии:"; ls -1t "$PREFIX/releases" | sed 's/^/    /'
  die "нет версии для отката"
}
info "  Откат: $CUR → $TARGET"
confirm "Откатить?" || exit 1

ln -sfn "$PREFIX/releases/$TARGET" "$PREFIX/current.new"
mv -T "$PREFIX/current.new" "$PREFIX/current"
install_units "$PREFIX/current"
systemctl daemon-reload
systemctl reset-failed nyqorix-control nyqorix-node 2>/dev/null || true
systemctl restart nyqorix-control
if ! wait_http http://127.0.0.1:7800/healthz 20; then
  if journalctl -u nyqorix-control -n 20 --no-pager | grep -q "refusing to downgrade"; then
    BK=$(cat "$CUR_DIR/.pre-update-backup" 2>/dev/null || true)
    warn "база уже обновлена новой версией, старая версия не может её открыть."
    [ -n "$BK" ] && info "  Восстановите копию, сделанную перед обновлением: sudo $PREFIX/current/deploy/restore.sh $BK"
    info "  (изменения устройств после обновления будут потеряны) — или вернитесь на $CUR: sudo $0 $CUR"
    exit 1
  fi
  die "control plane не запустился: journalctl -u nyqorix-control -n 50"
fi
systemctl restart nyqorix-node
wait_http "http://127.0.0.1:9810/health" 30 || die "узел не запустился: journalctl -u nyqorix-node -n 50"
if portal_installed; then
  if [ ! -x "$PREFIX/current/bin/nyqorix-portal" ]; then
    systemctl stop "$PORTAL_UNIT" 2>/dev/null || true
    warn "в версии $TARGET нет портала — служба $PORTAL_UNIT остановлена (вернуть: sudo $0 $CUR)"
  elif ! restart_portal; then
    jl=$(journalctl -u "$PORTAL_UNIT" -n 20 --no-pager 2>/dev/null || true)
    if grep -q "newer than this" <<<"$jl"; then
      warn "база портала уже обновлена новой версией, старая версия не может её открыть."
      BK=$(cat "$CUR_DIR/.pre-update-backup" 2>/dev/null || true)
      [ -n "$BK" ] && info "  Восстановите копию, сделанную перед обновлением: sudo $PREFIX/current/deploy/restore.sh $BK"
    fi
    die "портал не запустился: journalctl -u $PORTAL_UNIT -n 50"
  fi
fi
ok "работает версия $TARGET"
