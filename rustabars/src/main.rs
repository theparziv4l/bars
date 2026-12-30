mod ui;

use eframe::egui;
use rustabars::{db, events, exec};
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use ui::shell::{Incoming, Shell};
use ui::{AppCtx, Nav, Screens};

const DEFAULT_WEB_PORT: u16 = 8080;

struct App {
    cx: AppCtx,
    screens: Screens,
    shell: Shell,
    rx: mpsc::Receiver<Incoming>,
}

impl eframe::App for App {
    fn logic(&mut self, _ctx: &egui::Context, _frame: &mut eframe::Frame) {
        for msg in self.rx.try_iter() {
            self.shell.apply(&mut self.cx, msg);
        }
        self.shell.expire_toasts(&mut self.cx, Instant::now());
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.shell.sidebar(&mut self.cx, ui);
        self.shell.header(&mut self.cx, ui);
        self.shell.toasts(&mut self.cx, ui);
        egui::CentralPanel::default().show(ui, |ui| ui::show(&mut self.screens, &mut self.cx, ui));
    }

    fn on_exit(&mut self) {
        self.cx.engine.shutdown();
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Cli {
    Desktop { old_db: Option<PathBuf> },
    Web { port: u16, localhost: bool, old_db: Option<PathBuf> },
}

fn parse_port(raw: &str) -> anyhow::Result<u16> {
    let port: u16 = raw.parse().map_err(|_| anyhow::anyhow!("invalid --port value {raw:?} (expected 1..=65535)"))?;
    if port == 0 {
        anyhow::bail!("--port must be in 1..=65535");
    }
    Ok(port)
}

fn parse_cli(args: impl IntoIterator<Item = OsString>) -> anyhow::Result<Cli> {
    let mut it = args.into_iter().peekable();
    let web = it.peek().is_some_and(|a| a == "web");
    if web {
        it.next();
    }
    let mut old_db = None;
    let mut port = DEFAULT_WEB_PORT;
    let mut localhost = false;
    while let Some(a) = it.next() {
        if a == "--old-version-db" {
            let p = it.next().ok_or_else(|| anyhow::anyhow!("--old-version-db needs a path"))?;
            old_db = Some(PathBuf::from(p));
        } else if let Some(p) = a.to_str().and_then(|s| s.strip_prefix("--old-version-db=")) {
            old_db = Some(PathBuf::from(p));
        } else if web && (a == "--port" || a == "-p") {
            let raw = it.next().ok_or_else(|| anyhow::anyhow!("--port needs a value"))?;
            let raw_s = raw.to_str().ok_or_else(|| anyhow::anyhow!("invalid --port value {raw:?}"))?;
            port = parse_port(raw_s)?;
        } else if web
            && let Some(raw) = a.to_str().and_then(|s| s.strip_prefix("--port="))
        {
            port = parse_port(raw)?;
        } else if web && (a == "-l" || a == "--localhost") {
            localhost = true;
        } else {
            anyhow::bail!(
                "unknown argument {a:?}\nusage:\n  rustabars [--old-version-db <old Bars database>]\n  rustabars web [-p|--port <1..=65535>] [-l|--localhost] [--old-version-db <old Bars database>]"
            );
        }
    }
    if web {
        Ok(Cli::Web { port, localhost, old_db })
    } else {
        Ok(Cli::Desktop { old_db })
    }
}

fn main() -> anyhow::Result<()> {
    let cli = parse_cli(std::env::args_os().skip(1))?;
    let old_db = match &cli {
        Cli::Desktop { old_db } | Cli::Web { old_db, .. } => old_db.clone(),
    };
    let paths = db::Paths::from_env();
    // Python only logged a failure to create the projects folder; the data dir must exist.
    if let Err(e) = paths.ensure() {
        eprintln!("warning: {e:#}");
    }
    std::fs::create_dir_all(&paths.data)?;
    let conn = db::open(&paths.db_file())?;
    if let Some(old) = old_db {
        let report = rustabars::legacy::import(&conn, &old)?;
        eprintln!("imported {} into {}", old.display(), paths.db_file().display());
        for r in report.iter().filter(|r| r.copied + r.skipped > 0) {
            eprintln!("  {:<18} {:>7} copied {:>5} skipped", r.table, r.copied, r.skipped);
        }
    }
    exec::run::startup_sweep(&conn)?;
    // A crash can leave an SMB password file behind.
    rustabars::files::sweep_stale_authfiles(&paths.tmp_dir());

    let rt = tokio::runtime::Runtime::new()?;
    // Engine::new picks up this runtime instead of building its own.
    let guard = rt.enter();
    let bus = events::bus();
    let engine = exec::run::Engine::new(paths.clone(), bus.clone());
    // Advances flow runs on execution status events (as Python's flow manager listener).
    let _flow_listener = rustabars::flows::engine::spawn_listener(engine.clone());

    if let Cli::Web { port, localhost, .. } = cli {
        drop(conn);
        let res = rt.block_on(rustabars::web::serve(paths, port, localhost, bus, engine.clone()));
        engine.shutdown();
        drop(guard);
        rt.shutdown_timeout(Duration::from_secs(2));
        return res;
    }

    let (tx, rx) = mpsc::channel();
    let handle = rt.handle().clone();

    let zoom = ui::shell::saved_zoom(&paths.data);
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size(ui::shell::START_WINDOW * zoom)
            .with_min_inner_size(ui::shell::min_window(zoom, None)),
        ..Default::default()
    };
    eframe::run_native(
        "Rustabars",
        opts,
        Box::new(move |cc| {
            // Forward bus events to the UI thread and wake it up.
            let ctx = cc.egui_ctx.clone();
            let mut sub = bus.subscribe();
            handle.spawn(async move {
                loop {
                    match sub.recv().await {
                        Ok(ev) => {
                            if tx.send(Incoming::Event(ev)).is_err() {
                                break;
                            }
                            ctx.request_repaint();
                        }
                        // Events were dropped: a lost terminal status would leave screens stale and
                        // its live buffer behind, so the UI thread reloads everything.
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            if tx.send(Incoming::Resync).is_err() {
                                break;
                            }
                            ctx.request_repaint();
                        }
                        Err(_) => break,
                    }
                }
            });
            let mut shell = Shell::default();
            shell.look_saved = ui::shell::load_look(&cc.egui_ctx, &paths.data);
            let cx = AppCtx {
                conn,
                paths,
                rt: handle,
                bus,
                engine,
                nav: Nav::Dashboard,
                generation: 0,
                open_tab: None,
                live: Default::default(),
                toasts: Vec::new(),
            };
            let mut screens = Screens::default();
            // The reporting MCP server starts with the app when it is switched on.
            screens.settings.start_saved(&cx.paths);
            Ok(Box::new(App { cx, screens, shell, rx }))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    // A blocking task that is still running must not keep the window process alive.
    drop(guard);
    rt.shutdown_timeout(Duration::from_secs(2));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    #[test]
    fn cli_arg_parser_modes() {
        assert_eq!(parse_cli(args(&[])).unwrap(), Cli::Desktop { old_db: None });
        assert_eq!(
            parse_cli(args(&["--old-version-db", "/tmp/old.db"])).unwrap(),
            Cli::Desktop { old_db: Some(PathBuf::from("/tmp/old.db")) }
        );
        assert_eq!(
            parse_cli(args(&["--old-version-db=/tmp/a.db"])).unwrap(),
            Cli::Desktop { old_db: Some(PathBuf::from("/tmp/a.db")) }
        );
        assert_eq!(parse_cli(args(&["web"])).unwrap(), Cli::Web { port: 8080, localhost: false, old_db: None });
        assert_eq!(parse_cli(args(&["web", "--port", "9000"])).unwrap(), Cli::Web { port: 9000, localhost: false, old_db: None });
        assert_eq!(parse_cli(args(&["web", "-p", "9001"])).unwrap(), Cli::Web { port: 9001, localhost: false, old_db: None });
        assert_eq!(parse_cli(args(&["web", "--port=9000"])).unwrap(), Cli::Web { port: 9000, localhost: false, old_db: None });
        assert_eq!(parse_cli(args(&["web", "-l"])).unwrap(), Cli::Web { port: 8080, localhost: true, old_db: None });
        assert_eq!(
            parse_cli(args(&["web", "--localhost", "--port", "9090"])).unwrap(),
            Cli::Web { port: 9090, localhost: true, old_db: None }
        );
        assert_eq!(
            parse_cli(args(&["web", "--port", "9090", "-l", "--old-version-db", "/tmp/old.db"])).unwrap(),
            Cli::Web { port: 9090, localhost: true, old_db: Some(PathBuf::from("/tmp/old.db")) }
        );
        assert!(parse_cli(args(&["web", "--port", "0"])).is_err());
        assert!(parse_cli(args(&["web", "--port=70000"])).is_err());
        assert!(parse_cli(args(&["web", "--unknown"])).is_err());
        assert!(parse_cli(args(&["--port", "8080"])).is_err());
        assert!(parse_cli(args(&["-p", "8080"])).is_err());
        assert!(parse_cli(args(&["-l"])).is_err());
        assert!(parse_cli(args(&["--localhost"])).is_err());
        assert!(parse_cli(args(&["--bogus"])).is_err());
    }
}
