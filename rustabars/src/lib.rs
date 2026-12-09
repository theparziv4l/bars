//! Rustabars: Bars pentest orchestration as one native binary.
//! Everything here is headless (no egui); the GUI lives in `main.rs` and `ui/`.

pub mod ad_domains;
pub mod checklists;
pub mod db;
pub mod discovery;
pub mod events;
pub mod evidence;
pub mod files;
pub mod findings;
pub mod hosts;
pub mod library;
pub mod model;
pub mod project_io;
pub mod project_setup;
pub mod projects;
pub mod pycompat;
pub mod report;
pub mod script_scanner;
pub mod search;
pub mod templating;
pub mod variables;

pub mod parse {
    pub mod output;
    pub mod service;
    pub mod share;
}

pub mod exec {
    pub mod batch;
    pub mod run;
    pub mod spawn;
}

pub mod flows;
