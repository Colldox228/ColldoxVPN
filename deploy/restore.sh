#!/usr/bin/env bash
# Restores a backup made by backup.sh (database, configuration, keys, state;
# the portal's database and configuration if the backup has them).
#   sudo ./restore.sh <nyqorix-*.tar.gz.gpg> [--yes]
# The current files are kept in /etc/nyqorix.before-restore-<time> and
# /var/lib/nyqorix.before-restore-<time>, so a restore can be undone.

# shellcheck source-path=SCRIPTDIR
DEPLOY_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
source "$DEPLOY_DIR/lib.sh"

FILE=""
for a in "$@"; do case "$a" in --yes|-y) ASSUME_YES=1 ;; *) FILE=$a ;; esac; done
[ -n "$FILE" ] && [ -f "$FILE" ] || die "укажите файл резервной копии: $0 /var/backups/nyqorix/nyqorix-….tar.gz.gpg"
need_root

if [ -f "$FILE.sha256" ]; then
  (cd "$(dirname "$FILE")" && sha256sum -c --quiet "$(basename "$FILE").sha256") || die "контрольная сумма не совпадает — файл повреждён"
  ok "контрольная сумма совпадает"
fi

umask 077
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
step "Расшифровка"
if [ -f "$ETC/backup.pass" ] && gpg --batch --quiet --pinentry-mode loopback --passphrase-file "$ETC/backup.pass" -d "$FILE" >"$work/b.tgz" 2>/dev/null; then
  ok "пароль из $ETC/backup.pass"
elif [ -n "${BACKUP_PASSFILE:-}" ]; then
  gpg --batch --quiet --pinentry-mode loopback --passphrase-file "$BACKUP_PASSFILE" -d "$FILE" >"$work/b.tgz" || die "не удалось расшифровать"
else
  # Public-key backups, or an interactive passphrase.
  gpg -d "$FILE" >"$work/b.tgz" || die "не удалось расшифровать (нужен пароль или закрытый ключ gpg; BACKUP_PASSFILE=файл)"
fi
tar -C "$work" -xzf "$work/b.tgz" || die "архив повреждён"
[ -f "$work/nyqorix/MANIFEST" ] || die "это не резервная копия Nyqorix VPN"
sed 's/^/    /' "$work/nyqorix/MANIFEST"

warn "Службы будут остановлены, текущие настройки, ключи и база заменены содержимым копии."
confirm "Восстановить?" || { info "Отменено."; exit 1; }

ts=$(date +%Y%m%d-%H%M%S)
step "Восстановление"
systemctl stop "$PORTAL_UNIT" nyqorix-node nyqorix-control 2>/dev/null || true
[ -d "$ETC" ] && cp -a "$ETC" "$ETC.before-restore-$ts"
[ -d "$STATE" ] && cp -a "$STATE" "$STATE.before-restore-$ts"
ok "текущие файлы сохранены: $ETC.before-restore-$ts, $STATE.before-restore-$ts"
if portal_installed; then
  # The portal's current database (the service is stopped, so the file and
  # its WAL are consistent); uploaded APKs are left where they are.
  cur_pdb=$(sed -n 's/^database *= *"\(.*\)"/\1/p' "$PORTAL_CONF" 2>/dev/null | head -1)
  cur_pdb=${cur_pdb:-$PORTAL_STATE/portal.db}
  for f in "$cur_pdb" "$cur_pdb-wal"; do
    if [ -f "$f" ]; then cp -a "$f" "$f.before-restore-$ts"; fi
  done
  [ -f "$cur_pdb" ] && ok "база портала сохранена: $cur_pdb.before-restore-$ts"
fi

tar -C / -xf "$work/nyqorix/etc.tar"
[ -f "$work/nyqorix/state.tar" ] && tar -C / -xf "$work/nyqorix/state.tar"
db=$(sed -n 's/^database=//p' "$work/nyqorix/MANIFEST")
db=${db:-$STATE/control.db}
if [ -f "$work/nyqorix/control.db" ]; then
  rm -f "$db-wal" "$db-shm"
  install -m 0600 -o "$SVC_USER" -g "$SVC_USER" "$work/nyqorix/control.db" "$db"
fi
chown -R "$SVC_USER:$SVC_USER" "$STATE" "$ETC/keys"
for f in admin.token node.token portal.token; do [ -f "$ETC/$f" ] && chown "$SVC_USER:$SVC_USER" "$ETC/$f" && chmod 600 "$ETC/$f"; done
chown root:"$SVC_USER" "$ETC" "$ETC"/*.toml 2>/dev/null || true

# The portal: database and its own files back to its user.
PORTAL_HERE=0
if portal_installed; then
  if id -u "$PORTAL_USER" >/dev/null 2>&1; then PORTAL_HERE=1; fi
  powner=$([ $PORTAL_HERE = 1 ] && echo "$PORTAL_USER" || echo root)
  pdb=$(sed -n 's/^portal_database=//p' "$work/nyqorix/MANIFEST")
  pdb=${pdb:-$PORTAL_STATE/portal.db}
  if [ -f "$work/nyqorix/portal.db" ]; then
    install -d -m 0700 -o "$powner" -g "$powner" "$(dirname "$pdb")"
    rm -f "$pdb-wal" "$pdb-shm"
    install -m 0600 -o "$powner" -g "$powner" "$work/nyqorix/portal.db" "$pdb"
  fi
  chown root:"$powner" "$PORTAL_CONF" && chmod 0640 "$PORTAL_CONF"
  if [ -d "$PORTAL_ETC" ]; then
    chown "$powner:$powner" "$PORTAL_ETC" && chmod 0700 "$PORTAL_ETC"
    for f in "$PORTAL_ETC"/*; do if [ -f "$f" ]; then chown "$powner:$powner" "$f"; chmod 0600 "$f"; fi; done
  fi
  [ $PORTAL_HERE = 1 ] && [ -d "$PORTAL_STATE" ] && chown -R "$PORTAL_USER:$PORTAL_USER" "$PORTAL_STATE"
fi

systemctl start nyqorix-control
wait_http http://127.0.0.1:7800/healthz 20 || die "control plane не запустился после восстановления: journalctl -u nyqorix-control -n 50"
systemctl start nyqorix-node
wait_http "http://127.0.0.1:9810/health" 30 || warn "узел не ответил за 30 с: journalctl -u nyqorix-node -n 50"
if portal_installed; then
  if [ $PORTAL_HERE = 1 ] && [ -f "$UNIT_DIR/$PORTAL_UNIT" ]; then
    restart_portal || warn "портал не ответил за 40 с: journalctl -u $PORTAL_UNIT -n 50"
  else
    warn "в копии есть портал, но он не установлен на этом сервере: его настройки и база восстановлены — установите его: sudo $PREFIX/current/deploy/install.sh --portal"
  fi
fi
"$DEPLOY_DIR/healthcheck.sh" || true
ok "восстановлено из $(basename "$FILE")"
