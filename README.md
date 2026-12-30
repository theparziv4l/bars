# Rustabars

Bars, the pentest orchestration tool, rebuilt as a single native Rust binary with both a desktop GUI and an embedded Web UI. No Python, no Docker, bundled SQLite. Linux only.

The original Python/React Bars lives on the `main` branch. Deep-dive docs (MCP server, templates, scope exclusion, export/import, development) are in [`rustabars/README.md`](rustabars/README.md).

## Quick Install

Clone the `rustabars` branch and run the helper script:

```sh
git clone -b rustabars --single-branch https://github.com/theparziv4l/bars.git rustabars
cd rustabars
./rustabars.sh install
```

Already cloned the repo? Switch branches first:

```sh
git fetch origin
git switch rustabars
./rustabars.sh install
```

`./rustabars.sh install` handles everything automatically:
1. Installs required system packages on Debian / Kali / Ubuntu (`git`, `curl`, `unzip`, `build-essential`, `pkg-config`).
2. Installs or updates Rust (>= 1.97) via `rustup` and Bun for the web frontend.
3. Builds the embedded Web UI (`rustabars/web`) and the release binary (`rustabars/target/release/rustabars`).

Optional: put the binary on your `PATH`:

```sh
sudo install -m 755 rustabars/target/release/rustabars /usr/local/bin/
```

## Usage

### Desktop GUI

```sh
./rustabars.sh gui
```

### Web UI

```sh
# Listen on all interfaces (default port 8080)
./rustabars.sh web --port 8080

# Localhost only (127.0.0.1)
./rustabars.sh web --port 8080 -l
./rustabars.sh web -p 9000 --localhost
```

- Generates a fresh 256-bit hex token on each startup and prints the access URL + token.
- By default binds `0.0.0.0:<port>` for LAN/VPN access; pass `-l` / `--localhost` to restrict to `127.0.0.1:<port>`.
- Traffic is plain HTTP: use `-l`, a trusted network, VPN, or a TLS reverse proxy.

### Status

Check binary state, running `rustabars` process, listening ports (Web / MCP), and DB size:

```sh
./rustabars.sh status
```

### Purge Database

Clear the SQLite database (WAL/SHM included) to start fresh while keeping project folders intact:

```sh
./rustabars.sh purge        # prompts for confirmation
./rustabars.sh purge -y     # skip prompt
```

## Pentest Tools

Commands in your checklists (`nmap`, `netexec`, `smbmap`, ...) must be on `PATH`. SMB fetch/upload also needs `smbclient`, and project setup uses `ip` (`iproute2`).

```sh
sudo apt install -y nmap netexec smbmap smbclient
```

## Data & Migration

| What | Default | Override |
|---|---|---|
| Database & temp files | `~/.local/share/rustabars` (or `$XDG_DATA_HOME/rustabars`) | `RUSTABARS_DATA` |
| Project folders | `~/Pentests` | `PROJECTS_BASE_PATH` |

Bundled checklist libraries are in `rustabars/library/` and can be imported via **Library > Import**.

Migrating from the old Python Bars? Import its database once against an empty Rustabars DB:

```sh
./rustabars.sh gui --old-version-db ~/bars/pentest_toolbox.db
# or in web mode:
./rustabars.sh web --port 8080 -l --old-version-db ~/bars/pentest_toolbox.db
```

## Update

```sh
git pull
./rustabars.sh install
```

## License

AGPL-3.0. See [LICENSE](LICENSE).
