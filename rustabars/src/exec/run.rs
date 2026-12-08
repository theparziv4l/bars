//! Single-run execution lifecycle. Owned by Task 24 (stub from Task 1).

use crate::db::Paths;
use crate::events::Bus;
use std::sync::Arc;

pub struct Engine {
    pub paths: Paths,
    pub bus: Bus,
}

impl Engine {
    pub fn new(paths: Paths, bus: Bus) -> Arc<Engine> {
        Arc::new(Engine { paths, bus })
    }

    /// Cancels every running process (window close). Filled by Task 24.
    pub fn shutdown(&self) {}
}

/// Marks executions and flow runs left pending/running by a previous process as cancelled. Filled by Task 24.
pub fn startup_sweep(_c: &rusqlite::Connection) -> anyhow::Result<()> {
    Ok(())
}
