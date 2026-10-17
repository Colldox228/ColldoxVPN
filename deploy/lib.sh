#!/usr/bin/env bash
# Shared helpers for the Nyqorix VPN deployment scripts. Sourced, not executed.
# shellcheck disable=SC2034  # variables are used by the sourcing scripts

set -euo pipefail

PREFIX="${NYQORIX_PREFIX:-/opt/nyqorix}"
ETC="${NYQORIX_ETC:-/etc/nyqorix}"
STATE="${NYQORIX_STATE:-/var/lib/nyqorix}"
BACKUPS="${NYQORIX_BACKUPS:-/var/backups/nyqorix}"
SVC_USER="${NYQORIX_USER:-nyqorix}"
UNIT_DIR="${NYQORIX_UNIT_DIR:-/etc/systemd/system}"
SYSCTL_FILE="${NYQORIX_SYSCTL_FILE:-/etc/sysctl.d/90-nyqorix.conf}"
MODULES_FILE="${NYQORIX_MODULES_FILE:-/etc/modules-load.d/nyqorix.conf}"
BINARIES=(nyqorix-node nyqorix-control nyqctl nyqorix-client nyqorix-portal)
# Units of the VPN server itself; the portal's unit is added when the portal
# is set up (install.sh --portal), see portal_installed.
CORE_UNITS=(nyqorix-control.service nyqorix-node.service nyqorix-backup.service nyqorix-backup.timer nyqorix-healthcheck.service nyqorix-healthcheck.timer)

# Nyqorix portal (Telegram bot + website), docs/PORTAL_DESIGN.md §11.
PORTAL_USER="${NYQORIX_PORTAL_USER:-nyqorix-portal}"
PORTAL_STATE="${NYQORIX_PORTAL_STATE:-/var/lib/nyqorix-portal}"
PORTAL_CONF="$ETC/portal.toml"
PORTAL_ETC="$ETC/portal"
PORTAL_UNIT=nyqorix-portal.service
# The control plane's «portal» API token. The control plane (user $SVC_USER)
# and the portal (user $PORTAL_USER) both refuse token files that anyone else
# can read, so the same token lives in two 0600 files, one per service user:
#   $ETC/portal.token          (owner $SVC_USER, portal_token_file in control.toml)
#   $PORTAL_ETC/control.token  (owner $PORTAL_USER, control.token_file in portal.toml)
# deploy/portal-token.sh rotates or re-syncs both.
CONTROL_PORTAL_TOKEN="$ETC/portal.token"
PORTAL_CONTROL_TOKEN="$PORTAL_ETC/control.token"

ASSUME_YES=${ASSUME_YES:-0}
DRY_RUN=${DRY_RUN:-0}

if [ -t 1 ]; then
  C_RED=$'\e[31m' C_YEL=$'\e[33m' C_GRN=$'\e[32m' C_BLD=$'\e[1m' C_RST=$'\e[0m'
else
  C_RED='' C_YEL='' C_GRN='' C_BLD='' C_RST=''
fi

info() { printf '%s\n' "$*"; }
step() { printf '\n%s==> %s%s\n' "$C_BLD" "$*" "$C_RST"; }
ok() { printf '%s  ✔ %s%s\n' "$C_GRN" "$*" "$C_RST"; }
warn() { printf '%s  ! %s%s\n' "$C_YEL" "$*" "$C_RST" >&2; }
die() { printf '%sОшибка: %s%s\n' "$C_RED" "$*" "$C_RST" >&2; exit 1; }

need_root() { [ "$(id -u)" = 0 ] || die "запустите от root: sudo $0 $*"; }

# confirm "question" → 0 if yes. --yes answers yes; no terminal answers no.
confirm() {
  if [ "$ASSUME_YES" = 1 ]; then return 0; fi
  if [ ! -t 0 ]; then
    warn "нет терминала для подтверждения: «$1» — считаю ответ «нет» (используйте --yes)"
    return 1
  fi
  local a
  read -r -p "$1 [y/N] " a
  [[ "$a" =~ ^([yY]|[дД]) ]]
}

# run cmd... — executes, or only prints with --dry-run.
run() {
  if [ "$DRY_RUN" = 1 ]; then
    printf '    [dry-run] %s\n' "$*"
  else
    "$@"
  fi
}

# write_file <path> <mode> <owner> <<<content — atomic; prints a diff when
# replacing a file whose content differs.
write_file() {
  local path=$1 mode=$2 owner=$3 tmp
  tmp=$(mktemp)
  cat >"$tmp"
  if [ -f "$path" ] && cmp -s "$tmp" "$path"; then
    rm -f "$tmp"
    return 0
  fi
  if [ "$DRY_RUN" = 1 ]; then
    printf '    [dry-run] write %s (%s %s)\n' "$path" "$mode" "$owner"
    rm -f "$tmp"
    return 0
  fi
  install -D -m "$mode" -o "${owner%%:*}" -g "${owner##*:}" "$tmp" "$path"
  rm -f "$tmp"
}

current_version() {
  if [ -L "$PREFIX/current" ]; then basename "$(readlink -f "$PREFIX/current")"; else echo none; fi
}

has_systemd() { [ -d /run/systemd/system ]; }

# Waits until a local HTTP endpoint answers 200.
wait_http() {
  local url=$1 secs=${2:-20} i
  for ((i = 0; i < secs * 2; i++)); do
    if curl -fsS --max-time 2 "$url" >/dev/null 2>&1; then return 0; fi
    sleep 0.5
  done
  return 1
}

# The portal is set up on this server (install.sh --portal created its
# configuration; uninstall without --purge keeps it, a re-install reuses it).
portal_installed() { [ -f "$PORTAL_CONF" ]; }

# Base URL of the portal's local listener (listen in portal.toml).
portal_local_url() {
  local l
  l=$(sed -n 's/^listen *= *"\(.*\)"/\1/p' "$PORTAL_CONF" 2>/dev/null | head -1 || true)
  l=${l:-127.0.0.1:8090}
  case "$l" in
    0.0.0.0:*) l="127.0.0.1:${l#0.0.0.0:}" ;;
    "[::]:"*) l="[::1]:${l#\[::\]:}" ;;
  esac
  printf 'http://%s' "$l"
}

# (Re)installs the unit files of the services in use from a release
# directory: the server's own units, and the portal's if it is set up.
install_units() {
  local dir=$1 u
  for u in "${CORE_UNITS[@]}"; do install -m 0644 "$dir/deploy/systemd/$u" "$UNIT_DIR/$u"; done
  if portal_installed && [ -f "$dir/deploy/systemd/$PORTAL_UNIT" ]; then
    install -m 0644 "$dir/deploy/systemd/$PORTAL_UNIT" "$UNIT_DIR/$PORTAL_UNIT"
  fi
}

# Restarts the portal (if set up) and waits for /healthz. 1 if it does not
# come up in time.
restart_portal() {
  portal_installed && [ -f "$UNIT_DIR/$PORTAL_UNIT" ] || return 0
  systemctl reset-failed "$PORTAL_UNIT" 2>/dev/null || true
  systemctl restart "$PORTAL_UNIT" || return 1
  wait_http "$(portal_local_url)/healthz" 40
}

# Node health JSON (fields: ok, warnings, ...). Empty on failure.
node_health() { curl -fsS --max-time 3 "http://${NODE_METRICS:-127.0.0.1:9810}/health" 2>/dev/null || true; }
