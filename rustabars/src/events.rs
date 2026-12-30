//! In-process event bus replacing the Python websocket. Owned by the orchestrator.
//! Send an event only after the commit it describes.

use crate::model::ExecStatus;

#[derive(Clone, Debug, serde::Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    ExecutionStatus { execution_id: i64, item_id: i64, project_id: Option<i64>, status: ExecStatus },
    /// A batch child ended. `completed` counts skipped children too; `execution_id` is the parent.
    BatchProgress { execution_id: i64, completed: usize, success: usize, total: usize, current_target: String },
    Output { execution_id: i64, stderr: bool, line: String },
    HostCreated { project_id: i64, host_id: i64 },
    HostUpdated { project_id: i64, host_id: i64 },
    ItemUpdated { item_id: i64 },
    VariableUpdated { project_id: i64, key: String },
    SharesDiscovered { project_id: i64, host_id: i64, count: usize },
    FlowCompleted { flow_execution_id: String },
    FlowFailed { flow_execution_id: String, error: String },
}

pub type Bus = tokio::sync::broadcast::Sender<Event>;

pub fn bus() -> Bus {
    tokio::sync::broadcast::channel(4096).0
}
