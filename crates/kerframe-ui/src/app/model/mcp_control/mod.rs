use crate::app::App;

pub(crate) mod subscription;
use kerframe_core::EditSource;
use kerframe_session::control::{Bridge, Delivery, UiControlError, UiEvent, UiMcpRequest};
use std::sync::Arc;

#[cfg(test)]
mod tests;

impl App {
    pub(in crate::app) fn attach_mcp(&mut self, bridge: Option<Bridge>) {
        self.mcp_bridge = bridge;
        self.configure_mcp();
    }

    pub(in crate::app) fn configure_mcp(&mut self) {
        if let Some(bridge) = &self.mcp_bridge {
            let generation = self.mcp.generation.saturating_add(1);
            let status = bridge.configure(generation, &self.settings.mcp);
            self.mcp_event(UiEvent::Status { generation, status });
        }
    }

    pub(in crate::app) fn mcp_delivery(&mut self, delivery: &Delivery) {
        if let Some(event) = delivery.take() {
            self.mcp_event(event);
        }
    }

    pub(in crate::app) fn mcp_event(&mut self, event: UiEvent) {
        match event {
            UiEvent::Request(request) => return self.mcp_request(request),

            UiEvent::Status { generation, status } => {
                if generation < self.mcp.generation {
                    return;
                }

                self.mcp.generation = generation;
                self.mcp.status = status;
            }

            UiEvent::Log(line) => {
                if self.mcp.recent.len() >= 50 {
                    self.mcp.recent.pop_back();
                }

                self.mcp.recent.push_front(line);
            }
        }

        if let Some(modal) = &mut self.settings_modal {
            modal.mcp = self.mcp.clone();
        }
    }

    fn mcp_request(&mut self, request: UiMcpRequest) {
        let revision = self.engine.revision();
        let busy = self.recovery_prompt.is_some() || self.active_interactive_edit().is_some();

        match request {
            UiMcpRequest::GetSnapshot { reply } => {
                let _ = reply.send((Arc::clone(&self.snapshot), self.project_dir.clone()));
            }

            UiMcpRequest::ApplyTransaction {
                mut tx,
                expected_revision,
                reply,
            } => {
                if reply.is_closed() {
                    return;
                }

                let result = if busy {
                    Err(UiControlError::BusyInteractiveEdit { revision })
                } else if let Some(expected) = expected_revision
                    && expected != revision
                {
                    Err(UiControlError::RevisionMismatch {
                        expected,
                        actual: revision,
                    })
                } else {
                    tx.source = EditSource::Agent;
                    self.apply_gesture_transaction(tx).map_err(Into::into)
                };

                let _ = reply.send(result);
            }

            UiMcpRequest::Undo { reply } => {
                if reply.is_closed() {
                    return;
                }

                let result = if busy {
                    Err(UiControlError::BusyInteractiveEdit { revision })
                } else {
                    self.undo().map_err(Into::into)
                };

                let _ = reply.send(result);
            }
        }
    }
}
