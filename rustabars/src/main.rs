mod ui;

use eframe::egui;
use rustabars::{db, events, exec};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use ui::shell::{Incoming, Shell};
use ui::{AppCtx, Nav, Screens};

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

fn main() -> anyhow::Result<()> {
    let paths = db::Paths::from_env();
    // Python only logged a failure to create the projects folder; the data dir must exist.
    if let Err(e) = paths.ensure() {
        eprintln!("warning: {e:#}");
    }
    std::fs::create_dir_all(&paths.data)?;
    let conn = db::open(&paths.db_file())?;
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
    let (tx, rx) = mpsc::channel();
    let handle = rt.handle().clone();

    let opts = eframe::NativeOptions::default();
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
            Ok(Box::new(App { cx, screens: Screens::default(), shell: Shell::default(), rx }))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    // A blocking task that is still running must not keep the window process alive.
    drop(guard);
    rt.shutdown_timeout(Duration::from_secs(2));
    Ok(())
}
