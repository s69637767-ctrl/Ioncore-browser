//! UI-facing storage service. A dedicated OS thread owns `Profile` and a
//! current-thread Tokio runtime; the UI thread only uses bounded channels.

use std::{
    sync::mpsc::{self, Receiver, SyncSender, TryRecvError},
    thread::{self, JoinHandle},
};

use crate::Profile;
use ioncore_storage::SearchHit;

use super::{embed::embed, hints};

const REQUEST_QUEUE: usize = 64;
const EVENT_QUEUE: usize = 64;

#[derive(Debug)]
pub enum StorageEvent {
    Search {
        seq: u64,
        result: Result<Vec<SearchHit>, String>,
    },
    Recorded {
        tab: u64,
        url: String,
        result: Result<i64, String>,
    },
    Bookmarked {
        tab: u64,
        page_id: i64,
        result: Result<(), String>,
    },
}

enum Request {
    Search {
        seq: u64,
        text: String,
        limit: usize,
    },
    RecordVisit {
        tab: u64,
        url: String,
        title: String,
        at: i64,
    },
    Bookmark {
        tab: u64,
        page_id: i64,
        label: String,
        at: i64,
    },
    Close {
        done: SyncSender<Result<(), String>>,
    },
}

pub struct StorageService {
    requests: Option<SyncSender<Request>>,
    events: Receiver<StorageEvent>,
    thread: Option<JoinHandle<Result<(), String>>>,
    private: bool,
}

fn error_text(error: impl std::fmt::Display) -> String {
    error.to_string()
}

impl StorageService {
    pub fn spawn(profile: Profile) -> Result<Self, String> {
        let private = profile.is_private();
        let (requests, request_rx) = mpsc::sync_channel::<Request>(REQUEST_QUEUE);
        let (events_tx, events) = mpsc::sync_channel::<StorageEvent>(EVENT_QUEUE);
        let thread = thread::Builder::new()
            .name("ioncore-storage-ui".into())
            .spawn(move || run(profile, request_rx, events_tx))
            .map_err(error_text)?;
        Ok(Self {
            requests: Some(requests),
            events,
            thread: Some(thread),
            private,
        })
    }

    pub fn is_private(&self) -> bool {
        self.private
    }

    fn send(&self, request: Request) -> bool {
        self.requests
            .as_ref()
            .is_some_and(|sender| sender.try_send(request).is_ok())
    }

    pub fn request_hints(&self, seq: u64, text: String, limit: usize) -> bool {
        self.send(Request::Search { seq, text, limit })
    }

    pub fn record_visit(&self, tab: u64, url: String, title: String, at: i64) -> bool {
        self.send(Request::RecordVisit {
            tab,
            url,
            title,
            at,
        })
    }

    pub fn bookmark(&self, tab: u64, page_id: i64, label: String, at: i64) -> bool {
        self.send(Request::Bookmark {
            tab,
            page_id,
            label,
            at,
        })
    }

    pub fn poll(&self, limit: usize) -> Vec<StorageEvent> {
        let mut events = Vec::new();
        for _ in 0..limit {
            match self.events.try_recv() {
                Ok(event) => events.push(event),
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }
        events
    }

    pub fn shutdown(&mut self) -> Result<(), String> {
        let mut outcome = Ok(());
        if let Some(sender) = self.requests.take() {
            let (done_tx, done_rx) = mpsc::sync_channel::<Result<(), String>>(1);
            match sender.send(Request::Close { done: done_tx }) {
                Ok(()) => match done_rx.recv() {
                    Ok(result) => outcome = result,
                    Err(error) => outcome = Err(format!("storage close channel: {error}")),
                },
                Err(error) => {
                    outcome = Err(format!("storage queue closed: {error}"));
                    drop(error);
                }
            }
        }
        if let Some(thread) = self.thread.take() {
            match thread.join() {
                Ok(result) => {
                    if outcome.is_ok() {
                        outcome = result;
                    }
                }
                Err(_) => outcome = Err("storage thread panicked".into()),
            }
        }
        outcome
    }
}

fn run(
    profile: Profile,
    requests: Receiver<Request>,
    events: SyncSender<StorageEvent>,
) -> Result<(), String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(error_text)?;
    let mut profile = Some(profile);
    let mut outcome = Ok(());
    while let Ok(request) = requests.recv() {
        match request {
            Request::Search { seq, text, limit } => {
                let result = match profile.as_ref() {
                    Some(profile) => runtime
                        .block_on(hints::search(profile, &text, limit))
                        .map_err(error_text),
                    None => Err("storage is closing".into()),
                };
                let _ = events.try_send(StorageEvent::Search { seq, result });
            }
            Request::RecordVisit {
                tab,
                url,
                title,
                at,
            } => {
                let result = match profile.as_ref() {
                    Some(profile) => {
                        let prompt = format!("{title} {url}");
                        let vector = embed(&prompt);
                        runtime
                            .block_on(profile.record_visit(
                                ioncore_storage::Page {
                                    url: url.clone(),
                                    title: title.clone(),
                                    body: String::new(),
                                },
                                at,
                                Some(vector),
                            ))
                            .map_err(error_text)
                    }
                    None => Err("storage is closing".into()),
                };
                let _ = events.try_send(StorageEvent::Recorded { tab, url, result });
            }
            Request::Bookmark {
                tab,
                page_id,
                label,
                at,
            } => {
                let result = match profile.as_ref() {
                    Some(profile) => runtime
                        .block_on(profile.bookmark(page_id, label, at))
                        .map_err(error_text),
                    None => Err("storage is closing".into()),
                };
                let _ = events.try_send(StorageEvent::Bookmarked {
                    tab,
                    page_id,
                    result,
                });
            }
            Request::Close { done } => {
                let result = match profile.take() {
                    Some(profile) => runtime.block_on(profile.close()).map_err(error_text),
                    None => Ok(()),
                };
                outcome = result.clone();
                let _ = done.send(result);
                break;
            }
        }
    }
    if let Some(profile) = profile.take() {
        let result = runtime.block_on(profile.close()).map_err(error_text);
        if outcome.is_ok() {
            outcome = result;
        }
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn storage_service_routes_hints_and_records() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let profile = Profile::open(Some(root.path().to_path_buf()), false).await?;
        let mut service = StorageService::spawn(profile).map_err(std::io::Error::other)?;
        assert!(service.request_hints(7, "nothing".into(), 4));
        let mut seen = Vec::new();
        for _ in 0..1000 {
            seen.extend(service.poll(8));
            if seen
                .iter()
                .any(|event| matches!(event, StorageEvent::Search { seq: 7, .. }))
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(seen.iter().any(|event| matches!(
            event,
            StorageEvent::Search {
                seq: 7,
                result: Ok(hits)
            } if hits.is_empty()
        )));
        assert!(service.record_visit(1, "https://example.com/".into(), "Example".into(), 10));
        let mut recorded = None;
        for _ in 0..1000 {
            for event in service.poll(8) {
                if let StorageEvent::Recorded { tab: 1, result, .. } = event {
                    recorded = Some(result);
                }
            }
            if recorded.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(matches!(recorded, Some(Ok(_))));
        service.shutdown().map_err(std::io::Error::other)?;
        let profile = Profile::open(Some(root.path().to_path_buf()), false).await?;
        assert_eq!(profile.recent_visits(2).await?.len(), 1);
        profile.close().await?;
        Ok(())
    }
}
