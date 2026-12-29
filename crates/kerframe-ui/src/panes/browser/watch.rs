use super::Event;
use crate::protocol::Message;
use notify::{EventKind, RecursiveMode, Watcher, event::ModifyKind};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub(crate) fn watch(path: &Path) -> impl iced::futures::Stream<Item = Message> + use<> {
    let path = path.to_owned();
    iced::stream::channel(1, async move |mut output| {
        use iced::futures::SinkExt;
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let dir = path.clone();
        let Ok(Ok(_watcher)) = tokio::task::spawn_blocking(move || {
            let mut watcher =
                notify::recommended_watcher(move |result: notify::Result<notify::Event>| {
                    if let Ok(event) = result
                        && matches!(
                            event.kind,
                            EventKind::Create(_)
                                | EventKind::Remove(_)
                                | EventKind::Modify(ModifyKind::Name(_))
                        )
                    {
                        let _ = tx.try_send(event.paths);
                    }
                })?;
            watcher.watch(&dir, RecursiveMode::NonRecursive)?;
            Ok::<_, notify::Error>(watcher)
        })
        .await
        else {
            return;
        };
        while let Some(first) = rx.recv().await {
            let mut changed: Vec<PathBuf> = first;
            let deadline = Instant::now() + Duration::from_millis(1000);
            while Instant::now() < deadline {
                let remaining = deadline.saturating_duration_since(Instant::now());
                let quiet = Duration::from_millis(200).min(remaining);
                if quiet.is_zero() {
                    break;
                }
                match tokio::time::timeout(quiet, rx.recv()).await {
                    Ok(Some(mut paths)) => {
                        changed.append(&mut paths);
                    }
                    Ok(None) | Err(_) => break,
                }
            }
            changed.sort();
            changed.dedup();
            if output
                .send(Message::Browser(Event::Invalidate(changed)))
                .await
                .is_err()
                || output
                    .send(Message::Browser(Event::Refresh(path.clone())))
                    .await
                    .is_err()
            {
                break;
            }
        }
    })
}
