#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
APP_DIR="$ROOT_DIR/rustabars"
WEB_DIR="$APP_DIR/web"
BIN="$APP_DIR/target/release/rustabars"
MIN_RUST_MAJOR=1
MIN_RUST_MINOR=97

usage() {
  cat <<'EOF'
Usage: ./rustabars.sh <command> [options]

Commands:
  install                          Install deps (apt, rustup, bun), build web UI & release binary
  gui [--old-version-db <path>]    Start native desktop GUI
  web [options]                    Start web UI server
      -p, --port <1..=65535>       Port to listen on (default: 8080)
      -l, --localhost              Bind 127.0.0.1 only (default: 0.0.0.0)
      --old-version-db <path>      One-time import from old Python Bars DB
  purge [-y|--yes]                 Delete Rustabars SQLite DB (keeps project folders)
  status                           Show binary, running process, listening ports, and DB info
  help                             Show this help

Environment:
  RUSTABARS_DATA      Data/DB directory (default: ~/.local/share/rustabars)
  PROJECTS_BASE_PATH  Project folders   (default: ~/Pentests)
EOF
}

data_dir() {
  if [[ -n "${RUSTABARS_DATA:-}" ]]; then
    printf '%s\n' "$RUSTABARS_DATA"
  elif [[ -n "${XDG_DATA_HOME:-}" ]]; then
    printf '%s\n' "$XDG_DATA_HOME/rustabars"
  else
    printf '%s\n' "$HOME/.local/share/rustabars"
  fi
}

require_bin() {
  if [[ ! -x "$BIN" ]]; then
    echo "error: binary not found at $BIN" >&2
    echo "run: ./rustabars.sh install" >&2
    exit 1
  fi
}

rust_version_ok() {
  local ver major minor
  ver="$(rustc --version 2>/dev/null | awk '{print $2}')" || return 1
  major="${ver%%.*}"
  minor="${ver#*.}"
  minor="${minor%%.*}"
  [[ "$major" =~ ^[0-9]+$ && "$minor" =~ ^[0-9]+$ ]] || return 1
  (( major > MIN_RUST_MAJOR || (major == MIN_RUST_MAJOR && minor >= MIN_RUST_MINOR) ))
}

install_system_packages() {
  local pkgs=(git curl unzip build-essential pkg-config)
  if command -v apt-get >/dev/null 2>&1; then
    local missing=()
    local p
    for p in "${pkgs[@]}"; do
      dpkg -s "$p" >/dev/null 2>&1 || missing+=("$p")
    done
    if (( ${#missing[@]} > 0 )); then
      echo "==> Installing system packages: ${missing[*]}"
      local sudo_cmd=()
      (( EUID != 0 )) && sudo_cmd=(sudo)
      "${sudo_cmd[@]}" apt-get update
      "${sudo_cmd[@]}" apt-get install -y "${missing[@]}"
    fi
  else
    local cmds=(git curl unzip cc pkg-config)
    local missing=()
    local c
    for c in "${cmds[@]}"; do
      command -v "$c" >/dev/null 2>&1 || missing+=("$c")
    done
    if (( ${#missing[@]} > 0 )); then
      echo "error: non-apt system missing required tools: ${missing[*]}" >&2
      echo "install them with your package manager and re-run ./rustabars.sh install" >&2
      exit 1
    fi
  fi
}

install_rust() {
  [[ -f "$HOME/.cargo/env" ]] && source "$HOME/.cargo/env"
  if ! command -v cargo >/dev/null 2>&1 || ! command -v rustc >/dev/null 2>&1; then
    echo "==> Installing Rust via rustup"
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
    source "$HOME/.cargo/env"
  fi
  if ! rust_version_ok; then
    if command -v rustup >/dev/null 2>&1; then
      echo "==> Updating Rust toolchain (need >= ${MIN_RUST_MAJOR}.${MIN_RUST_MINOR})"
      rustup update stable
    fi
    if ! rust_version_ok; then
      echo "error: rustc >= ${MIN_RUST_MAJOR}.${MIN_RUST_MINOR} required (found: $(rustc --version 2>/dev/null || echo none))" >&2
      exit 1
    fi
  fi
}

install_bun() {
  [[ -d "$HOME/.bun/bin" ]] && export PATH="$HOME/.bun/bin:$PATH"
  if ! command -v bun >/dev/null 2>&1; then
    echo "==> Installing Bun"
    curl -fsSL https://bun.sh/install | bash
    export PATH="$HOME/.bun/bin:$PATH"
  fi
  command -v bun >/dev/null 2>&1 || { echo "error: bun not found after install" >&2; exit 1; }
}

cmd_install() {
  (( $# == 0 )) || { echo "error: install takes no arguments" >&2; usage >&2; exit 1; }
  install_system_packages
  install_rust
  install_bun

  echo "==> Building Web UI"
  (cd "$WEB_DIR" && bun install --frozen-lockfile && bun run build)

  echo "==> Building Rustabars (release)"
  (cd "$APP_DIR" && cargo build --release)

  echo ""
  echo "Done. Binary: $BIN"
  echo "  GUI: ./rustabars.sh gui"
  echo "  Web: ./rustabars.sh web --port 8080 -l"
}

cmd_gui() {
  require_bin
  exec "$BIN" "$@"
}

cmd_web() {
  require_bin
  exec "$BIN" web "$@"
}

cmd_purge() {
  local yes=0
  while (( $# > 0 )); do
    case "$1" in
      -y|--yes) yes=1 ;;
      *) echo "error: unknown purge option: $1" >&2; exit 1 ;;
    esac
    shift
  done

  local dir
  dir="$(data_dir)"
  local files=("$dir/rustabars.db" "$dir/rustabars.db-wal" "$dir/rustabars.db-shm")
  local existing=()
  local f
  for f in "${files[@]}"; do
    [[ -e "$f" ]] && existing+=("$f")
  done

  if (( ${#existing[@]} == 0 )); then
    echo "No database found in $dir"
    return 0
  fi

  if command -v fuser >/dev/null 2>&1; then
    if fuser "$dir/rustabars.db" >/dev/null 2>&1; then
      echo "error: database in $dir is in use; stop rustabars before purging" >&2
      exit 1
    fi
  elif pgrep -x rustabars >/dev/null 2>&1; then
    echo "error: rustabars is currently running; stop it before purging the database" >&2
    exit 1
  fi

  if (( ! yes )); then
    echo "This will permanently delete the Rustabars database in $dir"
    echo "(Project folders under ${PROJECTS_BASE_PATH:-$HOME/Pentests} are not touched.)"
    read -r -p "Continue? [y/N] " reply
    case "$reply" in
      y|Y|yes|YES) ;;
      *) echo "Aborted."; return 1 ;;
    esac
  fi

  rm -f "${existing[@]}"
  echo "Purged database in $dir"
}

cmd_status() {
  (( $# == 0 )) || { echo "error: status takes no arguments" >&2; exit 1; }
  local dir db proj procs ports size
  dir="$(data_dir)"
  db="$dir/rustabars.db"
  proj="${PROJECTS_BASE_PATH:-$HOME/Pentests}"

  if [[ -x "$BIN" ]]; then
    echo "Binary:    $BIN (ready)"
  else
    echo "Binary:    $BIN (missing — run ./rustabars.sh install)"
  fi

  procs="$(pgrep -a -x rustabars 2>/dev/null || true)"
  if [[ -n "$procs" ]]; then
    echo "Running:"
    while IFS= read -r line; do
      echo "  PID $line"
    done <<< "$procs"
    if command -v ss >/dev/null 2>&1; then
      ports="$(ss -tlnp 2>/dev/null | awk '/"rustabars"/{out = out (out ? ", " : "") $4} END{print out}' || true)"
      [[ -n "$ports" ]] && echo "Listening: $ports"
    fi
  else
    echo "Running:   no"
  fi

  if [[ -f "$db" ]]; then
    size="$(du -ch "$db" "$dir/rustabars.db-wal" "$dir/rustabars.db-shm" 2>/dev/null | awk 'END{print $1}')"
    echo "Database:  $db ($size)"
  else
    echo "Database:  $db (not created)"
  fi
  echo "Projects:  $proj"
}

cmd="${1:-help}"
shift || true

case "$cmd" in
  install)          cmd_install "$@" ;;
  gui)              cmd_gui "$@" ;;
  web)              cmd_web "$@" ;;
  purge)            cmd_purge "$@" ;;
  status)           cmd_status "$@" ;;
  help|-h|--help)   usage ;;
  *)
    echo "error: unknown command: $cmd" >&2
    usage >&2
    exit 1
    ;;
esac
