#!/usr/bin/env bash
# Encrypted backup of everything needed to rebuild the server:
# device database (consistent SQLite online backup), configuration, server
# keys and tokens, node state cache.
#   sudo ./backup.sh [--quiet] [--out DIR]
# Encryption (always on): with GPG_RECIPIENT in /etc/aethervpn/backup.conf the
# archive is encrypted to that public key (private key stays off the server);
# otherwise symmetric AES-256 with the passphrase in /etc/aethervpn/backup.pass
# (created on first run — keep a copy somewhere safe, without it the backup
# cannot be restored). Keeps the newest $KEEP archives.

# shellcheck source-path=SCRIPTDIR
DEPLOY_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
source "$DEPLOY_DIR/lib.sh"

QUIET=0 OUT=$BACKUPS KEEP=14 GPG_RECIPIENT=""
while [ $# -gt 0 ]; do
  case "$1" in
    --quiet) QUIET=1; shift ;;
    --out) OUT=$2; shift 2 ;;
    *) die "неизвестный параметр: $1" ;;
  esac
done
need_root
# shellcheck disable=SC1091
[ -f "$ETC/backup.conf" ] && . "$ETC/backup.conf"
say() { [ $QUIET = 1 ] || info "$@"; }

umask 077
install -d -m 0700 "$OUT"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/aethervpn"
chown "$SVC_USER:" "$work" "$work/aethervpn" 2>/dev/null || true

db=$(sed -n 's/^database *= *"\(.*\)"/\1/p' "$ETC/control.toml" 2>/dev/null)
db=${db:-$STATE/control.db}
if [ -f "$db" ]; then
  # Online backup as the service user: consistent with WAL, no lock-out, no
  # root-owned SQLite side files left behind.
  runuser -u "$SVC_USER" -- sqlite3 "$db" ".backup '$work/aethervpn/control.db'"
  runuser -u "$SVC_USER" -- sqlite3 "$work/aethervpn/control.db" "PRAGMA integrity_check;" | grep -qx ok ||
    die "проверка целостности копии базы не прошла"
fi
tar -C / -cf "$work/aethervpn/etc.tar" "${ETC#/}"
tar -C / -cf "$work/aethervpn/state.tar" --exclude='*.db' --exclude='*.db-wal' --exclude='*.db-shm' "${STATE#/}" 2>/dev/null || true
{
  echo "created=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "host=$(hostname -f 2>/dev/null || hostname)"
  echo "version=$(current_version)"
  echo "database=$db"
} >"$work/aethervpn/MANIFEST"

name="aethervpn-$(hostname -s)-$(date -u +%Y%m%d-%H%M%S).tar.gz.gpg"
tar -C "$work" -czf - aethervpn | if [ -n "$GPG_RECIPIENT" ]; then
  gpg --batch --yes --trust-model always --encrypt --recipient "$GPG_RECIPIENT" -o "$OUT/$name.tmp"
else
  if [ ! -f "$ETC/backup.pass" ]; then
    head -c 32 /dev/urandom | base64 >"$ETC/backup.pass"
    chmod 600 "$ETC/backup.pass"
    warn "создан пароль резервных копий $ETC/backup.pass — сохраните его копию вне сервера (sudo cat $ETC/backup.pass), иначе копию нельзя будет восстановить."
  fi
  gpg --batch --yes --pinentry-mode loopback --passphrase-file "$ETC/backup.pass" \
    --symmetric --cipher-algo AES256 -o "$OUT/$name.tmp"
fi
mv "$OUT/$name.tmp" "$OUT/$name"
(cd "$OUT" && sha256sum "$name" >"$name.sha256")

# Retention.
mapfile -t old < <(ls -1t "$OUT"/aethervpn-*.tar.gz.gpg 2>/dev/null | tail -n +$((KEEP + 1)))
for f in "${old[@]}"; do rm -f "$f" "$f.sha256"; done

say "Резервная копия: $OUT/$name ($(du -h "$OUT/$name" | cut -f1))"
say "Скопируйте её на другой компьютер, например: scp root@сервер:$OUT/$name ."
echo "$OUT/$name" >"$OUT/LATEST"
