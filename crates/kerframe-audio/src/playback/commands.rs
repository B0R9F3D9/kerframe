//! Bounded coalescing command queue between transport callers and the playback worker.

use std::collections::VecDeque;
use std::sync::mpsc::{RecvTimeoutError, TryRecvError, TrySendError};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use kerframe_core::TimeUs;

use super::{MAX_QUEUED_COMMANDS, PlaybackCommand, ShuttleRate};

pub(super) struct CommandQueue {
    pub(super) state: Mutex<CommandQueueState>,
    pub(super) ready: Condvar,
}

pub(super) struct CommandQueueState {
    pub(super) pending: VecDeque<QueuedCommand>,
    pub(super) closed: bool,
}

#[derive(Clone, Copy)]
pub(super) enum StartMode {
    Exact,
    Follow(Instant),
}

impl StartMode {
    pub(super) fn position(self, base: TimeUs, now: Instant) -> TimeUs {
        match self {
            Self::Exact => base,
            Self::Follow(origin) => Self::advance(base, now.saturating_duration_since(origin)),
        }
    }

    pub(super) fn advance(base: TimeUs, elapsed: Duration) -> TimeUs {
        let elapsed = elapsed.as_micros();
        base.saturating_add(TimeUs::try_from(elapsed).unwrap_or(TimeUs::MAX))
    }
}

#[derive(Clone)]
pub(super) struct QueuedCommand {
    pub(super) command: PlaybackCommand,
    pub(super) command_id: u64,
    pub(super) start: StartMode,
}

pub(super) struct CommandSender {
    pub(super) queue: Arc<CommandQueue>,
}

pub(super) struct CommandReceiver {
    pub(super) queue: Arc<CommandQueue>,
}

impl CommandQueue {
    pub(super) fn close(&self) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .closed = true;
        self.ready.notify_all();
    }
}

impl Drop for CommandReceiver {
    fn drop(&mut self) {
        self.queue.close();
    }
}

impl Drop for CommandSender {
    fn drop(&mut self) {
        self.queue.close();
    }
}

pub(super) fn coalesce_commands(
    older: &PlaybackCommand,
    newer: PlaybackCommand,
) -> PlaybackCommand {
    match newer {
        PlaybackCommand::Locate { timeline_us, rate } => {
            PlaybackCommand::Locate { timeline_us, rate }
        }
        PlaybackCommand::Pause => match older {
            PlaybackCommand::Locate { timeline_us, .. } => PlaybackCommand::Locate {
                timeline_us: *timeline_us,
                rate: ShuttleRate::PAUSED,
            },
            _ => PlaybackCommand::Pause,
        },
        other => other,
    }
}

fn is_coalescible(command: &PlaybackCommand) -> bool {
    matches!(
        command,
        PlaybackCommand::Locate { .. } | PlaybackCommand::Pause
    )
}

impl CommandSender {
    pub(super) fn close(&self) {
        self.queue.close();
    }

    pub(super) fn try_send(
        &self,
        command: PlaybackCommand,
        command_id: u64,
    ) -> Result<(), TrySendError<PlaybackCommand>> {
        self.enqueue(QueuedCommand {
            command,
            command_id,
            start: StartMode::Exact,
        })
    }

    pub(super) fn enqueue(
        &self,
        incoming: QueuedCommand,
    ) -> Result<(), TrySendError<PlaybackCommand>> {
        let mut state = self
            .queue
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if state.closed {
            return Err(TrySendError::Disconnected(incoming.command));
        }
        if let Some(older) = state.pending.back_mut()
            && is_coalescible(&older.command)
            && is_coalescible(&incoming.command)
        {
            let older_command = std::mem::replace(&mut older.command, PlaybackCommand::Pause);
            older.command = coalesce_commands(&older_command, incoming.command);
            older.command_id = incoming.command_id;
            older.start = incoming.start;
        } else if state.pending.len() < MAX_QUEUED_COMMANDS {
            state.pending.push_back(incoming);
        } else {
            return Err(TrySendError::Full(incoming.command));
        }
        self.queue.ready.notify_one();
        Ok(())
    }
}

impl CommandReceiver {
    pub(super) fn try_recv(&self) -> Result<QueuedCommand, TryRecvError> {
        let mut state = self
            .queue
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(command) = state.pending.pop_front() {
            return Ok(command);
        }
        if state.closed {
            return Err(TryRecvError::Disconnected);
        }
        Err(TryRecvError::Empty)
    }

    pub(super) fn recv_timeout(
        &self,
        timeout: Duration,
    ) -> Result<QueuedCommand, RecvTimeoutError> {
        let deadline = Instant::now().checked_add(timeout);
        let mut state = self
            .queue
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(command) = state.pending.pop_front() {
                return Ok(command);
            }
            if state.closed {
                return Err(RecvTimeoutError::Disconnected);
            }
            let wait = match deadline {
                Some(deadline) => deadline.saturating_duration_since(Instant::now()),
                None => timeout,
            };
            if wait.is_zero() {
                return Err(RecvTimeoutError::Timeout);
            }
            let (next, _) = self
                .queue
                .ready
                .wait_timeout(state, wait)
                .unwrap_or_else(PoisonError::into_inner);
            state = next;
        }
    }
}
