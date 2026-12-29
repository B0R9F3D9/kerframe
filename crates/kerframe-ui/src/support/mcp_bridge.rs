//! Event-driven control channel shared with the GUI composition root.

use iced::{
    Subscription,
    futures::{StreamExt, stream},
};
use kerframe_core::{ApplyOutcome, CoreError, McpSettings, ProjectSnapshot, Transaction};
use serde_json::json;
use std::{collections::VecDeque, hash::Hash, path::PathBuf, sync::Arc};
use tokio::sync::{Mutex, mpsc, oneshot, watch};
use zeroize::Zeroizing;

#[derive(Debug, thiserror::Error)]
pub enum UiControlError {
    #[error("Revision mismatch")]
    RevisionMismatch { expected: u64, actual: u64 },
    #[error("Interactive edit")]
    BusyInteractiveEdit { revision: u64 },
    #[error(transparent)]
    Core(#[from] CoreError),
}

type MutationReply = oneshot::Sender<Result<ApplyOutcome, UiControlError>>;

pub enum UiMcpRequest {
    GetSnapshot {
        reply: oneshot::Sender<(Arc<ProjectSnapshot>, Option<PathBuf>)>,
    },
    ApplyTransaction {
        tx: Transaction,
        expected_revision: Option<u64>,
        reply: MutationReply,
    },
    Undo {
        reply: MutationReply,
    },
}

#[derive(Clone, Default)]
pub enum McpBridgeStatus {
    #[default]
    Disabled,
    Starting,
    Error(String),
    Socket(String),
    Loopback {
        endpoint: String,
        token: Arc<Zeroizing<String>>,
    },
}

impl std::fmt::Debug for McpBridgeStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.description())
    }
}

impl McpBridgeStatus {
    pub(crate) fn description(&self) -> String {
        match self {
            Self::Disabled => "Disabled".into(),
            Self::Starting => "Starting…".into(),
            Self::Error(error) => format!("MCP error · {error}"),
            Self::Socket(path) => format!("IPC · {path}"),
            Self::Loopback { endpoint, .. } => format!("Streamable HTTP · http://{endpoint}/mcp"),
        }
    }

    pub(crate) fn token(&self) -> Option<&str> {
        match self {
            Self::Loopback { token, .. } => Some(token),
            _ => None,
        }
    }

    pub(crate) fn snippet(&self) -> Option<String> {
        let config = match self {
            Self::Socket(path) => {
                let command = std::env::current_exe()
                    .ok()
                    .and_then(|path| path.into_os_string().into_string().ok())
                    .unwrap_or_else(|| "kerframe".to_owned());
                json!({
                    "command": command,
                    "args": ["--mcp-connect", path],
                })
            }

            Self::Loopback { endpoint, token } => {
                json!({
                    "type": "http",
                    "url": format!("http://{endpoint}/mcp"),
                    "headers": { "Authorization": format!("Bearer {}", token.as_str()) },
                })
            }

            _ => return None,
        };

        serde_json::to_string_pretty(&json!({ "mcpServers": { "kerframe": config } })).ok()
    }
}

pub enum UiEvent {
    Request(UiMcpRequest),
    Status {
        generation: u64,
        status: McpBridgeStatus,
    },
    Log(String),
}

#[derive(Clone, Debug, Default)]
pub struct McpView {
    pub(crate) generation: u64,
    pub status: McpBridgeStatus,
    pub recent: VecDeque<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BridgeConfig {
    pub generation: u64,
    pub settings: McpSettings,
}

#[derive(Clone)]
pub struct Bridge {
    settings: watch::Sender<Option<BridgeConfig>>,
    requests: Arc<Mutex<mpsc::Receiver<UiMcpRequest>>>,
    events: Arc<Mutex<mpsc::Receiver<UiEvent>>>,
}

impl Hash for Bridge {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        Arc::as_ptr(&self.events).hash(state);
    }
}

impl Bridge {
    pub fn new(
        settings: watch::Sender<Option<BridgeConfig>>,
        requests: mpsc::Receiver<UiMcpRequest>,
        events: mpsc::Receiver<UiEvent>,
    ) -> Self {
        Self {
            settings,
            requests: Arc::new(Mutex::new(requests)),
            events: Arc::new(Mutex::new(events)),
        }
    }

    pub(crate) fn configure(&self, generation: u64, config: &McpSettings) -> McpBridgeStatus {
        if self.settings.is_closed() {
            return McpBridgeStatus::Error("MCP supervisor unavailable".into());
        }

        self.settings.send_replace(Some(BridgeConfig {
            generation,
            settings: config.clone(),
        }));

        if config.enabled {
            McpBridgeStatus::Starting
        } else {
            McpBridgeStatus::Disabled
        }
    }

    pub(crate) fn subscription(&self) -> Subscription<Delivery> {
        Subscription::run_with(self.clone(), |bridge| {
            let requests = receive(Arc::clone(&bridge.requests)).map(UiEvent::Request);
            let status = receive(Arc::clone(&bridge.events));
            stream::select(requests, status)
                .map(|event| Delivery(Arc::new(std::sync::Mutex::new(Some(event)))))
        })
    }
}

fn receive<T: Send + 'static>(
    rx: Arc<Mutex<mpsc::Receiver<T>>>,
) -> impl iced::futures::Stream<Item = T> + Send + 'static {
    stream::unfold(rx, |rx| async move {
        let item = rx.lock().await.recv().await?;
        Some((item, rx))
    })
}

// Iced messages are cloneable, but a reply channel has exactly one consumer.
#[derive(Clone, Debug)]
pub struct Delivery(Arc<std::sync::Mutex<Option<UiEvent>>>);

impl PartialEq for Delivery {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl std::fmt::Debug for UiEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MCP event")
    }
}

impl Delivery {
    pub(crate) fn take(&self) -> Option<UiEvent> {
        self.0.try_lock().ok()?.take()
    }
}
