use crate::app::App;

pub(crate) mod subscription;
use kerframe_core::export::ExportStage;
use kerframe_core::{EditSource, ProjectEvent};
use kerframe_session::control::render::RenderSource;
use kerframe_session::control::{Bridge, Delivery, UiControlError, UiEvent, UiMcpRequest};
use kerframe_session::importing::agent_import_transaction;
use std::sync::Arc;

#[cfg(test)]
mod tests;

impl App {
    pub(super) fn highlight_agent_edit(&mut self, event: &ProjectEvent) {
        let ProjectEvent::TransactionApplied {
            source: EditSource::Agent,
            changed_entities,
            ..
        } = event
        else {
            return;
        };

        // Deleted IDs have no visible geometry. Resolving each ID here would rescan the timeline.
        self.agent_clips
            .extend(changed_entities.clips.iter().cloned());
        if !self.agent_clips.is_empty() {
            self.timeline_label_cache.clear();
        }
    }

    pub(super) fn clear_agent_highlight(&mut self) {
        if !self.agent_clips.is_empty() {
            self.agent_clips.clear();
            self.timeline_label_cache.clear();
        }
    }

    pub(crate) fn attach_mcp(&mut self, bridge: Option<Bridge>) {
        self.mcp_bridge = bridge;
        self.configure_mcp();
    }

    pub(crate) fn configure_mcp(&mut self) {
        if let Some(bridge) = &self.mcp_bridge {
            let generation = self.mcp.generation.saturating_add(1);
            let status = bridge.configure(generation, &self.settings.mcp);
            self.mcp_event(UiEvent::Status { generation, status });
        }
    }

    pub(crate) fn mcp_delivery(&mut self, delivery: &Delivery) {
        if let Some(event) = delivery.take() {
            self.mcp_event(event);
        }
    }

    pub(crate) fn mcp_event(&mut self, event: UiEvent) {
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

        let ready = || {
            if busy {
                Err(UiControlError::BusyInteractiveEdit { revision })
            } else {
                Ok(())
            }
        };

        match request {
            UiMcpRequest::GetRenderSource { reply } => {
                let source = self.gpu_slot.current().map(|gpu| RenderSource {
                    gpu,
                    snapshot: Arc::clone(&self.snapshot),
                    project_dir: self.project_dir.clone(),
                    hardware: self.settings.hardware.clone(),
                    scheduler: self
                        .preview
                        .as_ref()
                        .and_then(|preview| preview.background_scheduler()),
                    export_active: self.last_export_status.as_ref().is_some_and(|s| {
                        matches!(
                            s.stage,
                            ExportStage::Preparing
                                | ExportStage::Rendering
                                | ExportStage::Finalizing
                        )
                    }),
                });
                let _ = reply.send(source);
            }

            UiMcpRequest::GetSnapshot { reply } => {
                let _ = reply.send((Arc::clone(&self.snapshot), self.project_dir.clone()));
            }

            UiMcpRequest::BeginImport { reply } => {
                let _ = reply
                    .send(ready().map(|()| (Arc::clone(&self.snapshot), self.project_dir.clone())));
            }

            UiMcpRequest::Import {
                base,
                prepared,
                track_id,
                reply,
            } => {
                if reply.is_closed() {
                    return;
                }

                let result = ready().and_then(|()| {
                    if base.revision() != revision {
                        return Err(UiControlError::RevisionMismatch {
                            expected: base.revision(),
                            actual: revision,
                        });
                    }
                    if base.identity() != self.snapshot.identity() {
                        return Err(kerframe_core::CoreError::validation(
                            "project changed during import",
                        )
                        .into());
                    }

                    let tx = agent_import_transaction(&self.engine, *prepared, track_id)?;
                    self.apply_gesture_transaction(tx).map_err(Into::into)
                });

                let _ = reply.send(result);
            }

            UiMcpRequest::ApplyTransaction {
                mut tx,
                expected_revision,
                reply,
            } => {
                if reply.is_closed() {
                    return;
                }

                let result = ready().and_then(|()| {
                    if let Some(expected) = expected_revision
                        && expected != revision
                    {
                        return Err(UiControlError::RevisionMismatch {
                            expected,
                            actual: revision,
                        });
                    }

                    tx.source = EditSource::Agent;
                    self.apply_gesture_transaction(tx).map_err(Into::into)
                });

                let _ = reply.send(result);
            }

            UiMcpRequest::Undo { reply } => {
                if reply.is_closed() {
                    return;
                }

                let result = ready().and_then(|()| self.undo().map_err(Into::into));

                let _ = reply.send(result);
            }
        }
    }
}
