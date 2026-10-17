#!/usr/bin/env bash
# The control plane's «portal» API token, kept in two files with the same
# content because each service only accepts a token file it alone can read:
#   /etc/nyqorix/portal.token          owner nyqorix, 0600 (control.toml: portal_token_file)
#   /etc/nyqorix/portal/control.token  owner nyqorix-portal, 0600 (portal.toml: control.token_file)
#
#   sudo ./portal-token.sh check     both files exist, match and are private
#   sudo ./portal-token.sh sync      copy the control plane's token to the portal
#                                    (after a restore or a manual edit), restart the portal
#   sudo ./portal-token.sh rotate [--yes]
#                                    new random token (256 bits) in both files,
#                                    restart nyqorix-control and nyqorix-portal
#
# The old token stops working at once. The portal is stopped while the files
# change, so it never presents the old token to the restarted control plane
# (failed attempts count towards the control plane's brute-force lock-out).

# shellcheck source-path=SCRIPTDIR
DEPLOY_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
source "$DEPLOY_DIR/lib.sh"

CMD=""
for a in "$@"; do case "$a" in --yes|-y) ASSUME_YES=1 ;; *) [ -z "$CMD" ] && CMD=$a || die "лишний параметр: $a" ;; esac; done
case "$CMD" in
  check|sync|rotate) ;;
  -h|--help) sed -n '2,17p' "$0"; exit 0 ;;
  "") sed -n '2,17p' "$0"; exit 1 ;;
  *) die "неизвестная команда: $CMD (check | sync | rotate)" ;;
esac
need_root "$@"
portal_installed || die "портал не установлен ($PORTAL_CONF нет): sudo ./install.sh --portal …"
grep -q '^portal_token_file *= *"'"$CONTROL_PORTAL_TOKEN"'"' "$ETC/control.toml" 2>/dev/null ||
  die "в $ETC/control.toml не задан portal_token_file = \"$CONTROL_PORTAL_TOKEN\" — запустите install.sh --portal ещё раз"

private_to() { # private_to <file> <user> → 0 if owned by <user> with no group/other bits
  [ -f "$1" ] && [ "$(stat -c %U "$1")" = "$2" ] && [ "$(stat -c %a "$1" | cut -c2-)" = 00 ]
}

# write_token <file> <owner> — the token from stdin, atomically, mode 0600.
write_token() {
  local tmp
  tmp=$(mktemp "$(dirname "$1")/.token.XXXXXX")
  cat >"$tmp"
  chown "$2:$2" "$tmp"
  chmod 0600 "$tmp"
  mv -f "$tmp" "$1"
}

check() {
  local bad=0
  private_to "$CONTROL_PORTAL_TOKEN" "$SVC_USER" || { warn "$CONTROL_PORTAL_TOKEN: нет файла, или владелец не $SVC_USER, или права шире 0600"; bad=1; }
  private_to "$PORTAL_CONTROL_TOKEN" "$PORTAL_USER" || { warn "$PORTAL_CONTROL_TOKEN: нет файла, или владелец не $PORTAL_USER, или права шире 0600"; bad=1; }
  if [ $bad = 0 ] && ! cmp -s "$CONTROL_PORTAL_TOKEN" "$PORTAL_CONTROL_TOKEN"; then
    warn "токены в $CONTROL_PORTAL_TOKEN и $PORTAL_CONTROL_TOKEN различаются: sudo $0 sync"
    bad=1
  fi
  return $bad
}

case "$CMD" in
  check)
    check && ok "токен портала: оба файла на месте, совпадают, права 0600"
    ;;
  sync)
    [ -s "$CONTROL_PORTAL_TOKEN" ] || die "нет $CONTROL_PORTAL_TOKEN: sudo nyqorix-control --config $ETC/control.toml init"
    write_token "$PORTAL_CONTROL_TOKEN" "$PORTAL_USER" <"$CONTROL_PORTAL_TOKEN"
    chown "$SVC_USER:$SVC_USER" "$CONTROL_PORTAL_TOKEN" && chmod 0600 "$CONTROL_PORTAL_TOKEN"
    check || die "после синхронизации файлы не совпадают"
    if systemctl is-active --quiet "$PORTAL_UNIT"; then
      restart_portal || die "портал не запустился: journalctl -u $PORTAL_UNIT -n 50"
    fi
    ok "токен портала синхронизирован"
    ;;
  rotate)
    info "  Новый токен портала для control plane. Портал и control plane перезапустятся (несколько секунд)."
    confirm "Сменить токен?" || exit 1
    token=$(head -c 32 /dev/urandom | od -An -v -tx1 | tr -d ' \n')
    [ ${#token} = 64 ] || die "не удалось получить случайные данные"
    portal_was_active=0
    if systemctl is-active --quiet "$PORTAL_UNIT"; then portal_was_active=1; systemctl stop "$PORTAL_UNIT"; fi
    printf '%s\n' "$token" | write_token "$CONTROL_PORTAL_TOKEN" "$SVC_USER"
    printf '%s\n' "$token" | write_token "$PORTAL_CONTROL_TOKEN" "$PORTAL_USER"
    unset token
    check || die "файлы токена не совпадают после записи"
    if systemctl is-active --quiet nyqorix-control; then
      systemctl restart nyqorix-control
      wait_http http://127.0.0.1:7800/healthz 20 || die "control plane не запустился: journalctl -u nyqorix-control -n 50"
    fi
    if [ $portal_was_active = 1 ]; then
      restart_portal || die "портал не запустился: journalctl -u $PORTAL_UNIT -n 50"
    fi
    ok "токен портала заменён в обоих файлах; старый больше не действует"
    ;;
esac
