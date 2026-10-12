#!/usr/bin/env bash
# Shared helpers for the AetherVPN deployment scripts. Sourced, not executed.
# shellcheck disable=SC2034  # variables are used by the sourcing scripts

set -euo pipefail

PREFIX="${AETHER_PREFIX:-/opt/aethervpn}"
ETC="${AETHER_ETC:-/etc/aethervpn}"
STATE="${AETHER_STATE:-/var/lib/aethervpn}"
BACKUPS="${AETHER_BACKUPS:-/var/backups/aethervpn}"
SVC_USER="${AETHER_USER:-aethervpn}"
UNIT_DIR="${AETHER_UNIT_DIR:-/etc/systemd/system}"
SYSCTL_FILE="${AETHER_SYSCTL_FILE:-/etc/sysctl.d/90-aethervpn.conf}"
MODULES_FILE="${AETHER_MODULES_FILE:-/etc/modules-load.d/aethervpn.conf}"
BINARIES=(aether-node aether-control aetherctl aether-client)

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

# Node health JSON (fields: ok, warnings, ...). Empty on failure.
node_health() { curl -fsS --max-time 3 "http://${NODE_METRICS:-127.0.0.1:9810}/health" 2>/dev/null || true; }
