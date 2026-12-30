# Rustabars

Bars, the pentest orchestration tool, as one native Rust binary with both a desktop GUI (`egui`)
and an embedded Web UI (`axum` + SolidJS). It needs no Python and no Docker. Single user, Linux only.

This is a port of the Python/React app, which lives on the `main` branch. `PARITY.md` lists every ported feature
with its test, and every place where behavior intentionally differs (fixes F1-F36 and the design
deviations).

## Build

Linux only. From the repo root, `./rustabars.sh install` installs dependencies (`apt`, `rustup`, `bun`),
builds the web frontend, and compiles the release binary.

To build manually, you need a Rust toolchain (1.97 or newer), Bun (for `web/`), and the usual
system libraries for an egui window (X11 or Wayland, OpenGL):

```sh
cd rustabars/web && bun install --frozen-lockfile && bun run build
cd .. && cargo build --release
./target/release/rustabars
```

SQLite is bundled, so no system SQLite is needed.

## Web mode

Run the same UI in a browser from the single binary (build the frontend first if changing `web/`):

```sh
./rustabars.sh web --port 8080        # all interfaces (0.0.0.0)
./rustabars.sh web --port 8080 -l     # localhost only (127.0.0.1)
# or directly:
./target/release/rustabars web -p 8080 --localhost
```

- Default port is `8080` (`-p <N>`, `--port <N>`, or `--port=<N>`, `1-65535`). `--old-version-db <path>` is also supported.
- Binds `0.0.0.0:<port>` by default; pass `-l` or `--localhost` to bind `127.0.0.1:<port>` only.
- Generates a fresh random 256-bit hex token on every start and prints the token plus the access URL (`http://<ip>:<port>/?token=<token>`).
- All `/api/*` and `/ws` requests require a valid session cookie or `Authorization: Bearer <token>`, and mutating requests / WebSocket upgrades verify `Origin` matches `Host`.
- Traffic is plain HTTP: use `-l` locally, or run on a trusted network / VPN / behind a TLS reverse proxy.

## Runtime requirements

- The commands in your checklists (nmap, netexec, smbmap and so on) must be on `PATH`. Rustabars
  runs them with `sh -c`, in their own process group.
- SMB file fetch and upload need `smbclient` on `PATH`. The password is passed through a temporary
  0600 auth file, never on the command line.
- `ip` (iproute2) is used once, when a project is created, to fill the `attacker-ips` variable.

## Where data lives

| What | Default | Override |
|---|---|---|
| Database and temp files | `~/.local/share/rustabars` (or `$XDG_DATA_HOME/rustabars`) | `RUSTABARS_DATA` |
| Project folders | `~/Pentests` | `PROJECTS_BASE_PATH` |

The database is `rustabars.db`, in SQLite WAL mode. Rustabars starts with a fresh schema. The
bundled files in `library/` import directly through Library > Import.

### Starting from an old Bars database

```
rustabars --old-version-db ~/bars/pentest_toolbox.db
```

copies an old Bars (Python) database into Rustabars, prints what it copied and skipped, then starts
the app. The old file is opened read-only and left as it is. It needs an empty Rustabars database
(no projects, checklists, flows or library variables): run it once, against a fresh
`RUSTABARS_DATA` if you already have data, and start without the flag afterwards.

Projects, AD domains, hosts, services, checklists, flows, flow runs, runs with their outputs,
discovered files, project and library variables come over with their ids. Users, project members,
checklist claims, findings, evidence and the sync tables (`sync_events`, `sync_cursors`,
`sync_peers`) do not. Rows Rustabars cannot hold are skipped: soft-deleted groups, items and
variables, and a second live host with the same IP in a project (its services, runs and variables
move to the first one). Anything still pointing at a skipped row is dropped or cleared, as the
schema does when a row is deleted.

## Project export and import

Dashboard > a project's **Export** writes one `<project>_<date>.rustabars.json` file: the project,
its AD domains and variables, hosts with services, shares and file listings, checklists, flows,
flow runs, and every run with its command, full output and parsed results. Downloaded file
contents are not included, and the project folder and download paths are left out (stored
commands can still name temp files under your data folder). It holds credentials from variables
and command output, so it is written readable only by you; treat it like loot.

**Import Project** on the Dashboard is refused while commands are running, and always creates a new project (a taken name gets
" (imported)"). Ids are renumbered, runs that were still in flight come back cancelled, and nothing
is executed. A file in an unknown format or version, or one whose required references are broken, is
refused and leaves nothing behind; optional references that cannot be resolved are cleared. Flow steps that use library checklist items
are linked to the same-named library items on the importing machine; if that library lacks them,
those steps and their runs are skipped and the import says so.

Findings, reports and alerts were removed (user decision, 2026-12-09). A database from an earlier
build is upgraded in place on first start (older builds cannot open it afterwards); old `storage/evidence` and `reports` folders in the data
directory are no longer used and can be deleted.

## MCP server for reporting

**Settings > MCP server** turns on a read-only [MCP](https://modelcontextprotocol.io) server (Streamable
HTTP, `http://127.0.0.1:<port>/mcp`, default port 18765) so an agent can gather evidence and write the
report. The port, on/off state and a bearer token are kept in `mcp.txt` in the data folder (mode 0600);
the screen shows a ready `claude mcp add --transport http rustabars ... --header "Authorization: Bearer ..."`
line with a Copy button.

Tools: `list_projects`, `get_project`, `list_variables`, `list_hosts`, `get_host`, `list_services`,
`list_checklists`, `list_executions`, `get_execution` (output with grep / regex / invert / context / line
range), `search`, `list_files`, `list_project_files`, `read_project_file`, `screenshot_output` (terminal-style
PNG of a run or project file, with highlighted lines, saved to `<project>/evidence/`), `get_file_link`.

It cannot run commands: the database is opened read-only, and the only thing it writes is the evidence
PNGs. By default it listens on 127.0.0.1 only and checks the token, the Host header and any Origin header.

**Allow connections from other machines (LAN)** makes it listen on every interface; the command shown
then uses this machine's LAN address, to paste on the agent's machine. It is plain HTTP, so the token and
the data cross the network unencrypted: use it on a trusted network only.

An agent on another machine gets files (screenshots, tool outputs) through the tools: `screenshot_output`
and `get_file_link` return a `download_url` (`GET /files/<random key>/<name>`, valid for one hour, no
token needed) that it saves with `curl -fsSL -o <name> <download_url>`.

## Templates

Commands use the same `{placeholder}` syntax as Bars, with these differences:

- `{{` and `}}` produce literal braces.
- `${...}` is left alone, so shell parameter expansion and awk `{print $1}` work.
- `{N.key}` inside a flow refers to stage N's output (F7).
- The `{item_id.key}` form is not supported.

Caveats:

- Because `}}` means a literal `}`, shell or JSON that really needs two closing braces in a row,
  such as `${x:-{}}`, `'{"a":{"b":1}}'` or awk's `}}`, loses one. Write such braces as `}}}}`, or
  move that part into a script file.
- Shell quoting of a value follows the quote state around its placeholder (bare, '…' or "…"),
  the same way Bars does. The tracker does not understand nesting, so a placeholder inside
  `"$(cmd '{x}')"`, or any placeholder after a `'` inside a `# comment`, can be quoted for the
  wrong context. Keep placeholders out of command substitutions.
- Braces inside "extra args" fields go through the same engine.

## Scope exclusion

Excluded hosts (Assets tab) are enforced before every run: on the run's variables, on the variables
the command template references, and on the fully rendered command. Matching is case-insensitive
and boundary-aware, so `//10.0.0.9/share`, `user@10.0.0.9` or `10.0.0.9:445` are refused while
`10.0.0.90` is not. Three consequences:

- A run is refused when any variable the template uses contains an excluded address, for example a
  stored list of live hosts. Remove the host from that list or re-include it.
- Very short excluded hostnames (for example `dc`) can refuse commands that use the same word.
- A CIDR range that contains an excluded host (for example `nmap 10.0.0.0/24`) is not caught, the
  same as in Bars.

## Development

```sh
cd rustabars
cargo test
cargo clippy --all-targets -- -D warnings
```

`src/lib.rs` and everything it declares are headless and fully testable without a window.
`src/main.rs` and `src/ui/` are the egui front end. The golden fixtures under `tests/fixtures/`
were produced by running the unmodified Python functions of the app on the `main` branch. The
generator scripts were removed with the Python code; they are in this branch's git history under
`rustabars/tests/fixtures/gen/`.

Do not run `cargo fmt` over the whole crate: the code uses a wider line width than rustfmt's
default, and a whole-crate format rewrites every file.
