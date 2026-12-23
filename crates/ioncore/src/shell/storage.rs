//! UI-facing storage service. A dedicated OS thread owns `Profile` and a
//! current-thread Tokio runtime; the UI thread only uses bounded channels.

use std::{
    sync::mpsc::{self, Receiver, SyncSender, TryRecvError},
    thread::{self, JoinHandle},
};

use crate::Profile;
use ioncore_storage::{SearchHit, SessionTab, SiteRule};
use tokio::runtime::Runtime;

use super::{ai, embed::Embedder};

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
    Rule {
        seq: u64,
        tab: u64,
        host: String,
        result: Result<Option<SiteRule>, String>,
    },
    RuleGenerated {
        seq: u64,
        result: Result<SiteRule, String>,
    },
    RuleEnabled {
        seq: u64,
        host: String,
        enabled: bool,
        result: Result<bool, String>,
    },
    RuleDeleted {
        seq: u64,
        host: String,
        result: Result<bool, String>,
    },
    HistoryCleared {
        result: Result<u64, String>,
    },
    Permission {
        seq: u64,
        host: String,
        kind: i64,
        result: Result<Option<bool>, String>,
    },
    PermissionSaved {
        result: Result<(), String>,
    },
    SessionSaved {
        result: Result<(), String>,
    },
    SessionLoaded {
        seq: u64,
        result: Result<Vec<SessionTab>, String>,
    },
    HistoryListed {
        seq: u64,
        result: Result<Vec<SearchHit>, String>,
    },
    BookmarksListed {
        seq: u64,
        result: Result<Vec<SearchHit>, String>,
    },
    Zoom {
        seq: u64,
        host: String,
        level: f64,
    },
    ZoomSaved {
        host: String,
        result: Result<(), String>,
    },
    FilterAllowLoaded {
        result: Result<Vec<String>, String>,
    },
    FilterAllowSaved {
        host: String,
        allowed: bool,
        result: Result<(), String>,
    },
    SessionFlagLoaded {
        was_active: bool,
    },
    SessionFlagSaved,
    BookmarksImported {
        seq: u64,
        result: Result<usize, String>,
    },
    BookmarkDeleted {
        url: String,
        result: Result<bool, String>,
    },
    AiSettingsLoaded {
        result: Result<Vec<(String, String)>, String>,
    },
    AiSettingsSaved {
        result: Result<(), String>,
    },
    PageAiDone {
        seq: u64,
        result: Result<String, String>,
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
    RuleFor {
        seq: u64,
        tab: u64,
        host: String,
    },
    GenerateRule {
        seq: u64,
        domain: String,
        url: String,
        prompt: String,
        at: i64,
    },
    SetRuleEnabled {
        seq: u64,
        host: String,
        enabled: bool,
        at: i64,
    },
    DeleteRule {
        seq: u64,
        host: String,
    },
    ClearHistory,
    LookupPermission {
        seq: u64,
        host: String,
        kind: i64,
    },
    SavePermission {
        host: String,
        kind: i64,
        allowed: bool,
        at: i64,
    },
    SaveSession {
        tabs: Vec<SessionTab>,
    },
    LoadSession {
        seq: u64,
    },
    ListHistory {
        seq: u64,
        limit: usize,
        query: String,
    },
    ListBookmarks {
        seq: u64,
        limit: usize,
    },
    LookupZoom {
        seq: u64,
        host: String,
    },
    SaveZoom {
        host: String,
        level: f64,
    },
    LoadFilterAllow,
    SetFilterAllow {
        host: String,
        allowed: bool,
        at: i64,
    },
    LoadSessionFlag,
    SetSessionFlag {
        active: bool,
    },
    ImportBookmarks {
        seq: u64,
        items: Vec<(String, String)>,
    },
    DeleteBookmark {
        url: String,
    },
    LoadAiSettings,
    SaveAiSetting {
        key: String,
        value: Option<String>,
    },
    PageAi {
        seq: u64,
        mode: u8,
        title: String,
        page_text: String,
        question: String,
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

    pub fn request_rule(&self, seq: u64, tab: u64, host: String) -> bool {
        if self.private {
            return false;
        }
        self.send(Request::RuleFor { seq, tab, host })
    }

    pub fn generate_rule(
        &self,
        seq: u64,
        domain: String,
        url: String,
        prompt: String,
        at: i64,
    ) -> bool {
        if self.private {
            return false;
        }
        self.send(Request::GenerateRule {
            seq,
            domain,
            url,
            prompt,
            at,
        })
    }

    pub fn set_rule_enabled(&self, seq: u64, host: String, enabled: bool, at: i64) -> bool {
        if self.private {
            return false;
        }
        self.send(Request::SetRuleEnabled {
            seq,
            host,
            enabled,
            at,
        })
    }

    pub fn delete_rule(&self, seq: u64, host: String) -> bool {
        if self.private {
            return false;
        }
        self.send(Request::DeleteRule { seq, host })
    }

    pub fn clear_history(&self) -> bool {
        if self.private {
            return false;
        }
        self.send(Request::ClearHistory)
    }

    pub fn lookup_permission(&self, seq: u64, host: String, kind: i64) -> bool {
        if self.private {
            return false;
        }
        self.send(Request::LookupPermission { seq, host, kind })
    }

    pub fn save_permission(&self, host: String, kind: i64, allowed: bool, at: i64) -> bool {
        if self.private {
            return false;
        }
        self.send(Request::SavePermission {
            host,
            kind,
            allowed,
            at,
        })
    }

    pub fn list_history(&self, seq: u64, limit: usize, query: String) -> bool {
        self.send(Request::ListHistory { seq, limit, query })
    }

    pub fn list_bookmarks(&self, seq: u64, limit: usize) -> bool {
        self.send(Request::ListBookmarks { seq, limit })
    }

    pub fn lookup_zoom(&self, seq: u64, host: String) -> bool {
        if self.private {
            return false;
        }
        self.send(Request::LookupZoom { seq, host })
    }

    pub fn load_filter_allow(&self) -> bool {
        if self.private {
            return false;
        }
        self.send(Request::LoadFilterAllow)
    }

    pub fn set_filter_allow(&self, host: String, allowed: bool) -> bool {
        if self.private {
            return false;
        }
        let at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|value| value.as_secs() as i64)
            .unwrap_or(0);
        self.send(Request::SetFilterAllow { host, allowed, at })
    }

    pub fn load_session_flag(&self) -> bool {
        if self.private {
            return false;
        }
        self.send(Request::LoadSessionFlag)
    }

    pub fn set_session_flag(&self, active: bool) -> bool {
        if self.private {
            return false;
        }
        self.send(Request::SetSessionFlag { active })
    }

    pub fn import_bookmarks(&self, seq: u64, items: Vec<(String, String)>) -> bool {
        if self.private {
            return false;
        }
        self.send(Request::ImportBookmarks { seq, items })
    }

    pub fn delete_bookmark(&self, url: String) -> bool {
        if self.private {
            return false;
        }
        self.send(Request::DeleteBookmark { url })
    }

    pub fn load_ai_settings(&self) -> bool {
        if self.private {
            return false;
        }
        self.send(Request::LoadAiSettings)
    }

    pub fn save_ai_setting(&self, key: String, value: Option<String>) -> bool {
        if self.private {
            return false;
        }
        self.send(Request::SaveAiSetting { key, value })
    }

    pub fn page_ai(
        &self,
        seq: u64,
        mode: u8,
        title: String,
        page_text: String,
        question: String,
    ) -> bool {
        self.send(Request::PageAi {
            seq,
            mode,
            title,
            page_text,
            question,
        })
    }

    pub fn save_zoom(&self, host: String, level: f64) -> bool {
        if self.private {
            return false;
        }
        self.send(Request::SaveZoom { host, level })
    }

    pub fn save_session(&self, tabs: Vec<SessionTab>) -> bool {
        if self.private {
            return false;
        }
        self.send(Request::SaveSession { tabs })
    }

    pub fn load_session(&self, seq: u64) -> bool {
        if self.private {
            return false;
        }
        self.send(Request::LoadSession { seq })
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

fn generate_and_store(
    runtime: &Runtime,
    profile: &Profile,
    settings: &ai::AiSettings,
    domain: &str,
    url: &str,
    prompt: &str,
    at: i64,
) -> Result<SiteRule, String> {
    let config = settings.resolve()?;
    let client = profile.https_client().map_err(error_text)?;
    let rule = runtime.block_on(ai::generate_rule(&client, &config, domain, url, prompt, at))?;
    runtime
        .block_on(profile.upsert_site_rule(rule.clone()))
        .map_err(error_text)?;
    Ok(rule)
}

fn model_directory_for(profile: &Profile) -> Option<std::path::PathBuf> {
    profile
        .model_directory()
        .filter(|directory| {
            directory.join("model.safetensors").is_file() && directory.join("vocab.txt").is_file()
        })
        .or_else(|| {
            let _ = profile;
            None
        })
        .or_else(super::embed::fallback_model_directory)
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
    let embedder =
        (!profile.is_private()).then(|| Embedder::spawn_for(model_directory_for(&profile)));
    let mut ai_settings = if !profile.is_private() {
        runtime
            .block_on(profile.ai_settings())
            .map(|rows| ai::settings_from_rows(&rows))
            .unwrap_or_default()
    } else {
        ai::AiSettings::default()
    };
    let mut profile = Some(profile);
    let mut outcome = Ok(());
    while let Ok(request) = requests.recv() {
        match request {
            Request::Search { seq, text, limit } => {
                let result = match profile.as_ref() {
                    Some(profile) if !profile.is_private() => {
                        let trimmed = text.trim();
                        if trimmed.is_empty() {
                            Ok(Vec::new())
                        } else {
                            match embedder.as_ref() {
                                Some(embedder) => match embedder.embed_blocking(trimmed) {
                                    Ok(vector) => runtime
                                        .block_on(profile.search(
                                            trimmed.to_owned(),
                                            Some(vector),
                                            limit,
                                        ))
                                        .map_err(error_text),
                                    Err(error) => Err(error),
                                },
                                None => Err("embedder unavailable".into()),
                            }
                        }
                    }
                    Some(_) => Err("history disabled in private mode".into()),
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
                    Some(profile) if !profile.is_private() => {
                        let prompt = format!("{title} {url}");
                        match embedder.as_ref() {
                            Some(embedder) => match embedder.embed_blocking(&prompt) {
                                Ok(vector) => runtime
                                    .block_on(profile.record_visit(
                                        ioncore_storage::Page {
                                            url: url.clone(),
                                            title: title.clone(),
                                            body: String::new(),
                                        },
                                        at,
                                        Some(vector),
                                    ))
                                    .map_err(error_text),
                                Err(error) => Err(error),
                            },
                            None => Err("embedder unavailable".into()),
                        }
                    }
                    Some(_) => Err("history disabled in private mode".into()),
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
                    Some(profile) if !profile.is_private() => runtime
                        .block_on(profile.bookmark(page_id, label, at))
                        .map_err(error_text),
                    Some(_) => Err("history disabled in private mode".into()),
                    None => Err("storage is closing".into()),
                };
                let _ = events.try_send(StorageEvent::Bookmarked {
                    tab,
                    page_id,
                    result,
                });
            }
            Request::RuleFor { seq, tab, host } => {
                let result = match profile.as_ref() {
                    Some(profile) if !profile.is_private() => runtime
                        .block_on(profile.rule_for_host(host.clone()))
                        .map_err(error_text),
                    Some(_) => Err("site rules disabled in private mode".into()),
                    None => Err("storage is closing".into()),
                };
                let _ = events.try_send(StorageEvent::Rule {
                    seq,
                    tab,
                    host,
                    result,
                });
            }
            Request::GenerateRule {
                seq,
                domain,
                url,
                prompt,
                at,
            } => {
                let result = match profile.as_ref() {
                    Some(profile) if !profile.is_private() => generate_and_store(
                        &runtime,
                        profile,
                        &ai_settings,
                        &domain,
                        &url,
                        &prompt,
                        at,
                    ),
                    Some(_) => Err("AI rules disabled in private mode".into()),
                    None => Err("storage is closing".into()),
                };
                let _ = events.try_send(StorageEvent::RuleGenerated { seq, result });
            }
            Request::SetRuleEnabled {
                seq,
                host,
                enabled,
                at,
            } => {
                let result = match profile.as_ref() {
                    Some(profile) if !profile.is_private() => runtime
                        .block_on(profile.set_rule_enabled(host.clone(), enabled, at))
                        .map_err(error_text),
                    Some(_) => Err("site rules disabled in private mode".into()),
                    None => Err("storage is closing".into()),
                };
                let _ = events.try_send(StorageEvent::RuleEnabled {
                    seq,
                    host,
                    enabled,
                    result,
                });
            }
            Request::DeleteRule { seq, host } => {
                let result = match profile.as_ref() {
                    Some(profile) if !profile.is_private() => runtime
                        .block_on(profile.delete_site_rule(host.clone()))
                        .map_err(error_text),
                    Some(_) => Err("site rules disabled in private mode".into()),
                    None => Err("storage is closing".into()),
                };
                let _ = events.try_send(StorageEvent::RuleDeleted { seq, host, result });
            }
            Request::ClearHistory => {
                let result = match profile.as_ref() {
                    Some(profile) if !profile.is_private() => runtime
                        .block_on(profile.clear_history())
                        .map_err(error_text),
                    Some(_) => Err("history disabled in private mode".into()),
                    None => Err("storage is closing".into()),
                };
                let _ = events.try_send(StorageEvent::HistoryCleared { result });
            }
            Request::LookupPermission { seq, host, kind } => {
                let result = match profile.as_ref() {
                    Some(profile) if !profile.is_private() => runtime
                        .block_on(profile.permission(host.clone(), kind))
                        .map_err(error_text),
                    Some(_) => Err("permissions disabled in private mode".into()),
                    None => Err("storage is closing".into()),
                };
                let _ = events.try_send(StorageEvent::Permission {
                    seq,
                    host,
                    kind,
                    result,
                });
            }
            Request::SavePermission {
                host,
                kind,
                allowed,
                at,
            } => {
                let result = match profile.as_ref() {
                    Some(profile) if !profile.is_private() => runtime
                        .block_on(profile.set_permission(host, kind, allowed, at))
                        .map_err(error_text),
                    Some(_) => Err("permissions disabled in private mode".into()),
                    None => Err("storage is closing".into()),
                };
                let _ = events.try_send(StorageEvent::PermissionSaved { result });
            }
            Request::SaveSession { tabs } => {
                let result = match profile.as_ref() {
                    Some(profile) if !profile.is_private() => runtime
                        .block_on(profile.save_session(tabs))
                        .map_err(error_text),
                    Some(_) => Err("session saving disabled in private mode".into()),
                    None => Err("storage is closing".into()),
                };
                let _ = events.try_send(StorageEvent::SessionSaved { result });
            }
            Request::LoadSession { seq } => {
                let result = match profile.as_ref() {
                    Some(profile) if !profile.is_private() => {
                        runtime.block_on(profile.load_session()).map_err(error_text)
                    }
                    Some(_) => Err("session loading disabled in private mode".into()),
                    None => Err("storage is closing".into()),
                };
                let _ = events.try_send(StorageEvent::SessionLoaded { seq, result });
            }
            Request::ListHistory { seq, limit, query } => {
                let result = match profile.as_ref() {
                    Some(profile) if !profile.is_private() => runtime
                        .block_on(profile.search_history(query, limit))
                        .map_err(error_text),
                    Some(_) => Err("history disabled in private mode".into()),
                    None => Err("storage is closing".into()),
                };
                let _ = events.try_send(StorageEvent::HistoryListed { seq, result });
            }
            Request::ListBookmarks { seq, limit } => {
                let result = match profile.as_ref() {
                    Some(profile) if !profile.is_private() => runtime
                        .block_on(profile.list_bookmarks(limit))
                        .map_err(error_text),
                    Some(_) => Err("bookmarks disabled in private mode".into()),
                    None => Err("storage is closing".into()),
                };
                let _ = events.try_send(StorageEvent::BookmarksListed { seq, result });
            }
            Request::LookupZoom { seq, host } => {
                let result = match profile.as_ref() {
                    Some(profile) if !profile.is_private() => runtime
                        .block_on(profile.zoom(host.clone()))
                        .map_err(error_text),
                    Some(_) => Err("zoom persistence disabled in private mode".into()),
                    None => Err("storage is closing".into()),
                };
                let level = result.unwrap_or(None).unwrap_or(0.0);
                let _ = events.try_send(StorageEvent::Zoom { seq, host, level });
            }
            Request::SaveZoom { host, level } => {
                let result = match profile.as_ref() {
                    Some(profile) if !profile.is_private() => runtime
                        .block_on(profile.set_zoom(host.clone(), level))
                        .map_err(error_text),
                    Some(_) => Err("zoom persistence disabled in private mode".into()),
                    None => Err("storage is closing".into()),
                };
                let _ = events.try_send(StorageEvent::ZoomSaved { host, result });
            }
            Request::LoadFilterAllow => {
                let result = match profile.as_ref() {
                    Some(profile) if !profile.is_private() => runtime
                        .block_on(profile.filter_allow_list())
                        .map_err(error_text),
                    Some(_) => Err("filter exceptions disabled in private mode".into()),
                    None => Err("storage is closing".into()),
                };
                let _ = events.try_send(StorageEvent::FilterAllowLoaded { result });
            }
            Request::SetFilterAllow { host, allowed, at } => {
                let result = match profile.as_ref() {
                    Some(profile) if !profile.is_private() => runtime
                        .block_on(profile.set_filter_allow(host.clone(), allowed, at))
                        .map_err(error_text),
                    Some(_) => Err("filter exceptions disabled in private mode".into()),
                    None => Err("storage is closing".into()),
                };
                let _ = events.try_send(StorageEvent::FilterAllowSaved {
                    host,
                    allowed,
                    result,
                });
            }
            Request::LoadSessionFlag => {
                if let Some(profile) = profile.as_ref() {
                    match runtime.block_on(profile.session_flag()) {
                        Ok(was_active) => {
                            let _ = events.try_send(StorageEvent::SessionFlagLoaded { was_active });
                        }
                        Err(error) => {
                            tracing::warn!(%error, "session flag not read");
                        }
                    }
                }
            }
            Request::SetSessionFlag { active } => {
                if let Some(profile) = profile.as_ref() {
                    if let Err(error) = runtime.block_on(profile.set_session_flag(active)) {
                        tracing::warn!(%error, "session flag not saved");
                    } else {
                        let _ = events.try_send(StorageEvent::SessionFlagSaved);
                    }
                }
            }
            Request::ImportBookmarks { seq, items } => {
                let result = match profile.as_ref() {
                    Some(profile) => {
                        let mut imported = 0usize;
                        let mut failure = None;
                        for (url, label) in items {
                            match runtime.block_on(
                                profile.import_bookmark(
                                    url,
                                    label,
                                    std::time::SystemTime::now()
                                        .duration_since(std::time::UNIX_EPOCH)
                                        .map(|value| value.as_secs() as i64)
                                        .unwrap_or(0),
                                ),
                            ) {
                                Ok(()) => imported += 1,
                                Err(error) => {
                                    failure = Some(error_text(error));
                                    break;
                                }
                            }
                        }
                        match failure {
                            Some(error) => Err(error),
                            None => Ok(imported),
                        }
                    }
                    None => Err("storage is closing".into()),
                };
                let _ = events.try_send(StorageEvent::BookmarksImported { seq, result });
            }
            Request::DeleteBookmark { url } => {
                let result = match profile.as_ref() {
                    Some(profile) if !profile.is_private() => runtime
                        .block_on(profile.remove_bookmark(url.clone()))
                        .map_err(error_text),
                    Some(_) => Err("bookmarks disabled in private mode".into()),
                    None => Err("storage is closing".into()),
                };
                let _ = events.try_send(StorageEvent::BookmarkDeleted { url, result });
            }
            Request::LoadAiSettings => {
                let result = match profile.as_ref() {
                    Some(profile) if !profile.is_private() => {
                        runtime.block_on(profile.ai_settings()).map_err(error_text)
                    }
                    Some(_) => Err("AI settings disabled in private mode".into()),
                    None => Err("storage is closing".into()),
                };
                let _ = events.try_send(StorageEvent::AiSettingsLoaded { result });
            }
            Request::SaveAiSetting { key, value } => {
                let result = match profile.as_ref() {
                    Some(profile) if !profile.is_private() => {
                        let outcome = runtime
                            .block_on(profile.set_ai_setting(key.clone(), value.clone()))
                            .map_err(error_text);
                        if outcome.is_ok() {
                            apply_ai_setting(&mut ai_settings, &key, value);
                        }
                        outcome
                    }
                    Some(_) => Err("AI settings are not saved in private mode".into()),
                    None => Err("storage is closing".into()),
                };
                let _ = events.try_send(StorageEvent::AiSettingsSaved { result });
            }
            Request::PageAi {
                seq,
                mode,
                title,
                page_text,
                question,
            } => {
                let result = match profile.as_ref() {
                    Some(profile) => (|| {
                        let page_mode = ai::PageMode::from_u8(mode)
                            .ok_or_else(|| "invalid page AI mode".to_owned())?;
                        let config = ai_settings.resolve()?;
                        let client = profile.https_client().map_err(error_text)?;
                        runtime.block_on(ai::page_answer(
                            &client, &config, page_mode, &title, &page_text, &question,
                        ))
                    })(),
                    None => Err("storage is closing".into()),
                };
                let _ = events.try_send(StorageEvent::PageAiDone { seq, result });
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
    if let Some(mut embedder) = embedder {
        embedder.shutdown();
    }
    outcome
}

fn apply_ai_setting(settings: &mut ai::AiSettings, key: &str, value: Option<String>) {
    let field = match key {
        "endpoint" => &mut settings.endpoint,
        "model" => &mut settings.model,
        "key" => &mut settings.api_key,
        _ => return,
    };
    *field = value;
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

    #[tokio::test]
    async fn storage_service_routes_rule_and_clear_requests()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let profile = Profile::open(Some(root.path().to_path_buf()), false).await?;
        let mut service = StorageService::spawn(profile).map_err(std::io::Error::other)?;
        assert!(service.request_rule(1, 9, "example.test".into()));
        assert!(service.set_rule_enabled(2, "example.test".into(), true, 10));
        assert!(service.delete_rule(3, "example.test".into()));
        assert!(service.clear_history());
        let mut seen = Vec::new();
        for _ in 0..2000 {
            seen.extend(service.poll(16));
            let done = seen
                .iter()
                .any(|event| matches!(event, StorageEvent::HistoryCleared { .. }))
                && seen
                    .iter()
                    .any(|event| matches!(event, StorageEvent::Rule { seq: 1, .. }))
                && seen
                    .iter()
                    .any(|event| matches!(event, StorageEvent::RuleEnabled { seq: 2, .. }))
                && seen
                    .iter()
                    .any(|event| matches!(event, StorageEvent::RuleDeleted { seq: 3, .. }));
            if done {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(seen.iter().any(|event| matches!(
            event,
            StorageEvent::Rule {
                seq: 1,
                tab: 9,
                result: Ok(None),
                ..
            }
        )));
        assert!(seen.iter().any(|event| matches!(
            event,
            StorageEvent::RuleEnabled {
                seq: 2,
                result: Ok(false),
                ..
            }
        )));
        assert!(seen.iter().any(|event| matches!(
            event,
            StorageEvent::RuleDeleted {
                seq: 3,
                result: Ok(false),
                ..
            }
        )));
        assert!(
            seen.iter()
                .any(|event| matches!(event, StorageEvent::HistoryCleared { result: Ok(0) }))
        );
        service.shutdown().map_err(std::io::Error::other)?;
        Ok(())
    }

    #[tokio::test]
    async fn storage_service_is_private_for_rule_and_clear_requests()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let profile = Profile::open(Some(root.path().to_path_buf()), true).await?;
        let mut service = StorageService::spawn(profile).map_err(std::io::Error::other)?;
        assert!(!service.request_rule(1, 1, "example.test".into()));
        assert!(!service.generate_rule(
            2,
            "example.test".into(),
            "https://example.test/".into(),
            "dark".into(),
            1
        ));
        assert!(!service.set_rule_enabled(3, "example.test".into(), true, 1));
        assert!(!service.delete_rule(4, "example.test".into()));
        assert!(!service.clear_history());
        service.shutdown().map_err(std::io::Error::other)?;
        Ok(())
    }
}
