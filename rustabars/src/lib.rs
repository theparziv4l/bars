//! Rustabars: Bars pentest orchestration as one native binary.
//! Everything here is headless (no egui); the GUI lives in `main.rs` and `ui/`.

pub mod ad_domains;
pub mod checklists;
pub mod cldap;
pub mod db;
pub mod discovery;
pub mod dns_resolve;
pub mod events;
pub mod files;
pub mod hosts;
pub mod legacy;
pub mod library;
pub mod mcp;
pub mod model;
pub mod project_io;
pub mod project_setup;
pub mod projects;
pub mod pycompat;
pub mod script_scanner;
pub mod search;
pub mod settings;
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
pub mod web;
