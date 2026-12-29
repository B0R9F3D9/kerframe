//! Iced subscription adapter for the headless MCP control bridge.

use std::sync::Arc;

#[path = "../project_io.rs"]
pub mod project_io;

use iced::{
    Subscription,
    futures::{StreamExt, stream},
};
use kerframe_session::control::{Bridge, Delivery, UiEvent};
use tokio::sync::{Mutex, mpsc};

pub(crate) fn subscription(bridge: &Bridge) -> Subscription<Delivery> {
    Subscription::run_with(bridge.clone(), |bridge| {
        let requests = receive(bridge.request_receiver()).map(UiEvent::Request);
        let events = receive(bridge.event_receiver());
        stream::select(requests, events).map(Delivery::new)
    })
}

fn receive<T: Send + 'static>(
    rx: Arc<Mutex<mpsc::Receiver<T>>>,
) -> impl iced::futures::Stream<Item = T> + Send + 'static {
    stream::unfold(rx, |rx| async move {
        let item = rx.lock().await.recv().await?;
        Some((item, rx))
    })
}
