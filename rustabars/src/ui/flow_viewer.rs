//! Flow run screen. Owned by Task 37.

use super::AppCtx;
use eframe::egui;

#[derive(Default)]
pub struct State {}

pub fn show(_st: &mut State, _cx: &mut AppCtx, ui: &mut egui::Ui) {
    ui.heading("Flow run");
}
