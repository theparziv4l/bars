// Screens are filled in Phase 5; remove this allow in close-out (Task 40).
#[allow(dead_code)]
mod ui;

use eframe::egui;
use rustabars::{db, events, exec};
use std::sync::mpsc;
use ui::{AppCtx, Nav, Screens};

struct App {
    cx: AppCtx,
    screens: Screens,
    rx: mpsc::Receiver<events::Event>,
}

impl eframe::App for App {
    fn logic(&mut self, _ctx: &egui::Context, _frame: &mut eframe::Frame) {
        for ev in self.rx.try_iter() {
            // Output lines only feed the live buffer; bumping the generation for them
            // would make every screen re-query the DB once per output line.
            if let events::Event::Output { execution_id, line, .. } = &ev {
                let buf = self.cx.live.entry(*execution_id).or_default();
                buf.push_str(line);
                buf.push('\n');
                continue;
            }
            // A finished run is read from the DB from now on; free its live buffer.
            if let events::Event::ExecutionStatus { execution_id, status, .. } = &ev
                && status.is_terminal()
            {
                self.cx.live.remove(execution_id);
            }
            self.cx.generation += 1;
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::Panel::left("nav").resizable(false).show(ui, |ui| {
            ui.heading("Rustabars");
            ui.separator();
            for (label, nav) in [
                ("Dashboard", Nav::Dashboard),
                ("Library", Nav::Library),
                ("Search", Nav::Search),
                ("Reports", Nav::Reports),
            ] {
                if ui.selectable_label(self.cx.nav == nav, label).clicked() {
                    self.cx.nav = nav;
                }
            }
        });
        if !self.cx.toasts.is_empty() {
            egui::Panel::bottom("toasts").show(ui, |ui| {
                let mut dismiss = false;
                for t in &self.cx.toasts {
                    let color = if t.starts_with(ui::INFO_PREFIX) {
                        egui::Color32::LIGHT_GREEN
                    } else {
                        egui::Color32::LIGHT_RED
                    };
                    ui.colored_label(color, t);
                }
                if ui.button("Dismiss").clicked() {
                    dismiss = true;
                }
                if dismiss {
                    self.cx.toasts.clear();
                }
            });
        }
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

    let rt = tokio::runtime::Runtime::new()?;
    // Engine::new picks up this runtime instead of building its own.
    let _guard = rt.enter();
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
                            if tx.send(ev).is_err() {
                                break;
                            }
                            ctx.request_repaint();
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => ctx.request_repaint(),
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
            Ok(Box::new(App { cx, screens: Screens::default(), rx }))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    drop(rt);
    Ok(())
}
