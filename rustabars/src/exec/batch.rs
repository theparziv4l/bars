//! Batch fan-out, bulk execute, cancel-batch. Owned by Task 25.

use crate::exec::run::{Engine, ExecRequest};
use serde_json::{Map, Value};
use std::sync::Arc;

/// Runs one child per target under the pre-created parent row `parent_id`. `variables` are the
/// filtered caller variables and `targets` the split `target` list (more than one entry).
/// Stub until Task 25: refuses, which marks the parent failed.
pub(crate) async fn fan_out(
    _engine: &Arc<Engine>,
    _parent_id: i64,
    _req: &ExecRequest,
    _variables: Map<String, Value>,
    _targets: Vec<Value>,
) -> anyhow::Result<()> {
    anyhow::bail!("batch execution is not implemented yet")
}
