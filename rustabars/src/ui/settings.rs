//! Settings screen: execution defaults (default timeout) and the read-only reporting MCP server
//! (on/off, port, token, the `claude mcp add` command to paste).

use super::AppCtx;
use eframe::egui;
use rustabars::db::Paths;
use rustabars::mcp::{self, Config, Server};
use rustabars::settings::{self, AppSettings};

#[derive(Default)]
pub struct State {
    app_cfg: Option<AppSettings>,
    timeout_text: String,
    cfg: Option<Config>,
    port_text: String,
    server: Option<Server>,
    error: Option<String>,
    /// Host clients use (LAN address or 127.0.0.1), worked out when the server is (re)started.
    host: String,
}

impl State {
    /// Loads the saved settings and starts the server if it was on. Called once at startup.
    pub fn start_saved(&mut self, paths: &Paths) {
        let app = settings::load(&paths.data);
        self.timeout_text = app.default_timeout.to_string();
        self.app_cfg = Some(app);
        let cfg = mcp::load_config(&paths.data);
        self.port_text = cfg.port.to_string();
        self.cfg = Some(cfg);
        self.apply(paths);
    }

    /// Makes the running server match the settings (stop, then start if enabled).
    fn apply(&mut self, paths: &Paths) {
        let Some(cfg) = &self.cfg else { return };
        self.server = None;
        self.error = None;
        self.host = mcp::client_host(cfg);
        if cfg.enabled {
            match Server::start(paths, cfg.port, &cfg.token, cfg.lan) {
                Ok(s) => self.server = Some(s),
                Err(e) => self.error = Some(format!("{e:#}")),
            }
        }
    }

    fn save_and_apply(&mut self, cx: &mut AppCtx) {
        if let Some(Err(e)) = self.cfg.as_ref().map(|cfg| mcp::save_config(&cx.paths.data, cfg)) {
            cx.toasts.push(format!("Failed to save MCP settings: {e:#}"));
        }
        self.apply(&cx.paths);
    }
}

pub fn show(st: &mut State, cx: &mut AppCtx, ui: &mut egui::Ui) {
    if st.cfg.is_none() {
        st.start_saved(&cx.paths);
    }
    let mut changed = false;
    egui::ScrollArea::vertical().show(ui, |ui| {
        ui.heading("Execution");
        ui.label(
            "Default timeout applied to tasks without a custom timeout (and flow steps without a timeout override).",
        );
        if let Some(app_cfg) = st.app_cfg.as_mut() {
            ui.horizontal(|ui| {
                ui.label("Default timeout (s)");
                let r = ui.add(egui::TextEdit::singleline(&mut st.timeout_text).desired_width(90.0));
                let parsed = st.timeout_text.trim().parse::<i64>().ok().filter(|t| *t >= 1);
                let differs = parsed.is_some_and(|t| t != app_cfg.default_timeout);
                let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if ui.add_enabled(differs, egui::Button::new("Save")).clicked() || (enter && differs) {
                    if let Some(t) = parsed {
                        app_cfg.default_timeout = t;
                        match settings::save(&cx.paths.data, app_cfg) {
                            Ok(()) => cx.info(format!("Default timeout set to {t}s")),
                            Err(e) => cx.toasts.push(format!("Failed to save default timeout: {e:#}")),
                        }
                    }
                }
                if parsed.is_none() {
                    ui.colored_label(ui.visuals().error_fg_color, "Must be at least 1");
                }
            });
        }
        ui.add_space(12.0);
        ui.separator();
        ui.add_space(8.0);

        ui.heading("MCP server (reporting)");
        ui.label(
            "Lets an AI agent (Claude Code and other MCP clients) read this app's data to write reports: \
             projects, scope and variables, hosts and services, run outputs with filtering, search, \
             project files, and terminal screenshots saved as evidence. It cannot run commands and opens \
             the database read-only. Every client needs the token below.",
        );
        let Some(cfg) = st.cfg.as_mut() else { return };
        ui.horizontal(|ui| {
            if ui.checkbox(&mut cfg.enabled, "Enable MCP server").changed() {
                changed = true;
            }
            ui.add_space(16.0);
            ui.label("Port");
            let r = ui.add(egui::TextEdit::singleline(&mut st.port_text).desired_width(70.0));
            let port_ok = st.port_text.trim().parse::<u16>().ok().filter(|p| *p > 0);
            let differs = port_ok.is_some_and(|p| p != cfg.port);
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui.add_enabled(differs, egui::Button::new("Apply port")).clicked() || (enter && differs) {
                cfg.port = port_ok.unwrap_or(cfg.port);
                changed = true;
            }
            if port_ok.is_none() {
                ui.colored_label(ui.visuals().error_fg_color, "1-65535");
            }
        });
        if ui
            .checkbox(&mut cfg.lan, "Allow connections from other machines (LAN)")
            .on_hover_text("Listen on every interface instead of 127.0.0.1 only")
            .changed()
        {
            changed = true;
        }
        if cfg.lan {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                "Plain HTTP: the token and the data (credentials included) cross the network unencrypted. \
                 Use it on a trusted network only, and allow the port in the firewall if one is on.",
            );
            if st.host == "127.0.0.1" {
                ui.colored_label(ui.visuals().error_fg_color, "No LAN address found; the command below uses 127.0.0.1.");
            }
        }
        ui.horizontal(|ui| {
            ui.label("Status:");
            match (&st.server, &st.error) {
                (Some(s), _) => {
                    let ok = if ui.visuals().dark_mode { egui::Color32::LIGHT_GREEN } else { egui::Color32::DARK_GREEN };
                    ui.colored_label(ok, format!("running at {}", mcp::url(&st.host, s.port)));
                }
                (None, Some(e)) => {
                    ui.colored_label(ui.visuals().error_fg_color, format!("failed to start: {e}"));
                }
                (None, None) => {
                    ui.weak("stopped");
                }
            }
        });
        ui.add_space(10.0);
        ui.strong("Add to Claude Code");
        ui.weak(if cfg.lan {
            "Paste this in a terminal on the machine where the agent runs (add -s user to keep it for every project):"
        } else {
            "Paste this in a terminal on this machine (add -s user to keep it for every project):"
        });
        let mut command = mcp::claude_command(cfg, &st.host);
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::multiline(&mut command)
                    .font(egui::TextStyle::Monospace)
                    .desired_rows(2)
                    .desired_width(ui.available_width() - 90.0)
                    .interactive(true),
            );
            if ui.button("\u{1f4cb} Copy").clicked() {
                ui.ctx().copy_text(mcp::claude_command(cfg, &st.host));
                cx.info("Command copied");
            }
        });
        ui.horizontal(|ui| {
            if ui.button("New token").on_hover_text("Clients using the old token stop working").clicked() {
                cfg.token = mcp::new_token();
                changed = true;
            }
            if ui.button("Copy URL").clicked() {
                ui.ctx().copy_text(mcp::url(&st.host, cfg.port));
                cx.info("URL copied");
            }
        });
        ui.add_space(10.0);
        ui.collapsing("Tools", |ui| {
            for t in mcp::tools::list() {
                ui.horizontal_wrapped(|ui| {
                    ui.monospace(t["name"].as_str().unwrap_or(""));
                    ui.weak(t["description"].as_str().unwrap_or(""));
                });
            }
        });
    });
    if changed {
        st.save_and_apply(cx);
    }
}
