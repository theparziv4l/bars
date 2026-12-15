# Rustabars

Bars, the pentest orchestration tool, as one native Rust desktop app. No Python, no Docker,
no browser. Single user, local only. Linux only.

The original Python/React Bars is on the `main` branch. Full docs are in
[`rustabars/README.md`](rustabars/README.md).

## Install

### 1. System packages (Debian / Kali / Ubuntu)

```sh
sudo apt update
sudo apt install -y git curl build-essential pkg-config
```

### 2. Rust (1.97 or newer)

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
source "$HOME/.cargo/env"
rustc --version
```

Already have Rust? Run `rustup update`.

### 3. Clone the `rustabars` branch

```sh
git clone -b rustabars --single-branch https://github.com/theparziv4l/bars.git rustabars
cd rustabars
```

Already cloned the repo? Switch branches instead:

```sh
git fetch origin
git switch rustabars
```

### 4. Build and run

```sh
cd rustabars
cargo build --release
./target/release/rustabars
```

Optional: put it on your `PATH`.

```sh
sudo install -m 755 target/release/rustabars /usr/local/bin/
rustabars
```

## Tools it calls

The commands in your checklists (nmap, netexec, smbmap, ...) must be on `PATH`. SMB fetch and
upload also need `smbclient`.

```sh
sudo apt install -y nmap netexec smbmap smbclient
```

## Data

| What | Default | Change with |
|---|---|---|
| Database | `~/.local/share/rustabars` | `RUSTABARS_DATA` |
| Project folders | `~/Pentests` | `PROJECTS_BASE_PATH` |

Coming from the old Python Bars? Import its database once:

```sh
rustabars --old-version-db ~/bars/pentest_toolbox.db
```

## Update

```sh
git pull
cd rustabars && cargo build --release
```

## License

AGPL-3.0. See [LICENSE](LICENSE).
