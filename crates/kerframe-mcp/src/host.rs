use crate::McpError;
use kerframe_core::{ApplyOutcome, ProjectSnapshot, Transaction};
use std::{path::PathBuf, sync::Arc};

pub struct HostProjectSnapshot {
    pub snapshot: Arc<ProjectSnapshot>,
    pub project_dir: Option<PathBuf>,
}

#[async_trait::async_trait]
pub trait McpHost: Send + Sync + 'static {
    async fn project_snapshot(&self) -> Result<HostProjectSnapshot, McpError>;

    async fn apply_transaction(
        &self,
        tx: Transaction,
        expected_revision: Option<u64>,
    ) -> Result<ApplyOutcome, McpError>;

    async fn undo(&self) -> Result<ApplyOutcome, McpError>;
}
