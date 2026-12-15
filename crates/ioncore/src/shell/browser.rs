//! Main-window browser shell: tab/omnibox UI state, CEF browser lifecycle,
//! input routing, render-worker paint commands and history/hints storage.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, mpsc::SyncSender, mpsc::TrySendError},
    time::{SystemTime, UNIX_EPOCH},
};

use ioncore_render::{compositor::UiAssets, worker::Command};
use ioncore_storage::SearchHit;
use winit::{
    event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta},
    keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey},
};

use crate::{
    Profile,
    shell::{
        cef::{self, BridgeEvent},
        font::{self, Atlas},
        hints::HINT_LIMIT,
        omnibox,
        storage::{StorageEvent, StorageService},
        tabs::Tabs,
        ui::{self, Editor, Hit, MAX_HINTS, UiState},
    },
};

const EVENTFLAG_SHIFT_DOWN: u32 = 2;
const EVENTFLAG_CONTROL_DOWN: u32 = 4;
const EVENTFLAG_ALT_DOWN: u32 = 8;

fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

fn history_eligible(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

fn modifier_flags(state: ModifiersState) -> u32 {
    let mut flags = 0;
    if state.shift_key() {
        flags |= EVENTFLAG_SHIFT_DOWN;
    }
    if state.control_key() {
        flags |= EVENTFLAG_CONTROL_DOWN;
    }
    if state.alt_key() {
        flags |= EVENTFLAG_ALT_DOWN;
    }
    flags
}

fn mouse_button_index(button: MouseButton) -> Option<i32> {
    match button {
        MouseButton::Left => Some(0),
        MouseButton::Middle => Some(1),
        MouseButton::Right => Some(2),
        _ => None,
    }
}

fn virtual_key(code: KeyCode) -> i32 {
    match code {
        KeyCode::KeyA => 0x41,
        KeyCode::KeyB => 0x42,
        KeyCode::KeyC => 0x43,
        KeyCode::KeyD => 0x44,
        KeyCode::KeyE => 0x45,
        KeyCode::KeyF => 0x46,
        KeyCode::KeyG => 0x47,
        KeyCode::KeyH => 0x48,
        KeyCode::KeyI => 0x49,
        KeyCode::KeyJ => 0x4A,
        KeyCode::KeyK => 0x4B,
        KeyCode::KeyL => 0x4C,
        KeyCode::KeyM => 0x4D,
        KeyCode::KeyN => 0x4E,
        KeyCode::KeyO => 0x4F,
        KeyCode::KeyP => 0x50,
        KeyCode::KeyQ => 0x51,
        KeyCode::KeyR => 0x52,
        KeyCode::KeyS => 0x53,
        KeyCode::KeyT => 0x54,
        KeyCode::KeyU => 0x55,
        KeyCode::KeyV => 0x56,
        KeyCode::KeyW => 0x57,
        KeyCode::KeyX => 0x58,
        KeyCode::KeyY => 0x59,
        KeyCode::KeyZ => 0x5A,
        KeyCode::Digit0 => 0x30,
        KeyCode::Digit1 => 0x31,
        KeyCode::Digit2 => 0x32,
        KeyCode::Digit3 => 0x33,
        KeyCode::Digit4 => 0x34,
        KeyCode::Digit5 => 0x35,
        KeyCode::Digit6 => 0x36,
        KeyCode::Digit7 => 0x37,
        KeyCode::Digit8 => 0x38,
        KeyCode::Digit9 => 0x39,
        KeyCode::Backquote => 0xC0,
        KeyCode::Backslash => 0xDC,
        KeyCode::BracketLeft => 0xDB,
        KeyCode::BracketRight => 0xDD,
        KeyCode::Comma => 0xBC,
        KeyCode::Equal => 0xBB,
        KeyCode::IntlBackslash => 0xE2,
        KeyCode::IntlRo => 0xE1,
        KeyCode::IntlYen => 0xDC,
        KeyCode::Minus => 0xBD,
        KeyCode::Period => 0xBE,
        KeyCode::Quote => 0xDE,
        KeyCode::Semicolon => 0xBA,
        KeyCode::Slash => 0xBF,
        KeyCode::AltLeft | KeyCode::AltRight => 0x12,
        KeyCode::Backspace => 0x08,
        KeyCode::CapsLock => 0x14,
        KeyCode::ContextMenu => 0x5D,
        KeyCode::ControlLeft | KeyCode::ControlRight => 0x11,
        KeyCode::Enter | KeyCode::NumpadEnter => 0x0D,
        KeyCode::SuperLeft | KeyCode::SuperRight => 0x5B,
        KeyCode::ShiftLeft | KeyCode::ShiftRight => 0x10,
        KeyCode::Space => 0x20,
        KeyCode::Tab => 0x09,
        KeyCode::Delete => 0x2E,
        KeyCode::End => 0x23,
        KeyCode::Home => 0x24,
        KeyCode::Insert => 0x2D,
        KeyCode::PageDown => 0x22,
        KeyCode::PageUp => 0x21,
        KeyCode::ArrowDown => 0x28,
        KeyCode::ArrowLeft => 0x25,
        KeyCode::ArrowRight => 0x27,
        KeyCode::ArrowUp => 0x26,
        KeyCode::NumLock => 0x90,
        KeyCode::Numpad0 => 0x60,
        KeyCode::Numpad1 => 0x61,
        KeyCode::Numpad2 => 0x62,
        KeyCode::Numpad3 => 0x63,
        KeyCode::Numpad4 => 0x64,
        KeyCode::Numpad5 => 0x65,
        KeyCode::Numpad6 => 0x66,
        KeyCode::Numpad7 => 0x67,
        KeyCode::Numpad8 => 0x68,
        KeyCode::Numpad9 => 0x69,
        KeyCode::NumpadAdd => 0x6B,
        KeyCode::NumpadDecimal => 0x6E,
        KeyCode::NumpadDivide => 0x6F,
        KeyCode::NumpadMultiply => 0x6A,
        KeyCode::NumpadSubtract => 0x6D,
        KeyCode::Escape => 0x1B,
        KeyCode::PrintScreen => 0x2C,
        KeyCode::ScrollLock => 0x91,
        KeyCode::Pause => 0x13,
        KeyCode::F1 => 0x70,
        KeyCode::F2 => 0x71,
        KeyCode::F3 => 0x72,
        KeyCode::F4 => 0x73,
        KeyCode::F5 => 0x74,
        KeyCode::F6 => 0x75,
        KeyCode::F7 => 0x76,
        KeyCode::F8 => 0x77,
        KeyCode::F9 => 0x78,
        KeyCode::F10 => 0x79,
        KeyCode::F11 => 0x7A,
        KeyCode::F12 => 0x7B,
        KeyCode::F13 => 0x7C,
        KeyCode::F14 => 0x7D,
        KeyCode::F15 => 0x7E,
        KeyCode::F16 => 0x7F,
        KeyCode::F17 => 0x80,
        KeyCode::F18 => 0x81,
        KeyCode::F19 => 0x82,
        KeyCode::F20 => 0x83,
        KeyCode::F21 => 0x84,
        KeyCode::F22 => 0x85,
        KeyCode::F23 => 0x86,
        KeyCode::F24 => 0x87,
        _ => 0,
    }
}

pub struct Shell {
    storage: StorageService,
    atlas: Atlas,
    tabs: Tabs,
    editor: Option<Editor>,
    hints: Vec<SearchHit>,
    hint_seq: u64,
    selected_hint: Option<usize>,
    width: f32,
    height: f32,
    scale: f32,
    sender: Option<SyncSender<Command>>,
    assets_sent: bool,
    ui_dirty: bool,
    started: bool,
    current_epoch: u64,
    created: HashSet<u64>,
    creating: HashMap<u64, String>,
    closing: HashSet<u64>,
    close_all: bool,
    cursor: (f32, f32),
    modifiers: u32,
    pointer_in_page: bool,
    forwarded_keys: HashSet<i32>,
    page_button: Option<(u64, i32)>,
    smoke_target: Option<String>,
    smoke_loaded: bool,
    smoke_reported: bool,
    paints_accepted: u64,
}

impl Shell {
    pub fn new(profile: Profile, browser_smoke: Option<&str>) -> Result<Self, String> {
        let (initial_url, smoke_target) = match browser_smoke {
            Some(raw) => {
                let Some(target) = omnibox::normalize(raw) else {
                    return Err("browser smoke URL is empty".into());
                };
                let url = target.url().to_owned();
                (url.clone(), Some(url))
            }
            None => ("about:blank".to_owned(), None),
        };
        let atlas = font::bundled().map_err(|error| format!("font atlas: {error}"))?;
        let storage = StorageService::spawn(profile)?;
        let mut tabs = Tabs::new();
        tabs.open(&initial_url);
        Ok(Self {
            storage,
            atlas,
            tabs,
            editor: None,
            hints: Vec::new(),
            hint_seq: 0,
            selected_hint: None,
            width: 1.0,
            height: 1.0,
            scale: 1.0,
            sender: None,
            assets_sent: false,
            ui_dirty: true,
            started: false,
            current_epoch: 0,
            created: HashSet::new(),
            creating: HashMap::new(),
            closing: HashSet::new(),
            close_all: false,
            cursor: (0.0, 0.0),
            modifiers: 0,
            pointer_in_page: false,
            forwarded_keys: HashSet::new(),
            page_button: None,
            smoke_target,
            smoke_loaded: false,
            smoke_reported: false,
            paints_accepted: 0,
        })
    }

    pub fn is_private(&self) -> bool {
        self.storage.is_private()
    }

    pub fn attach(&mut self, sender: SyncSender<Command>, wake: Box<dyn Fn()>) {
        cef::install(sender.clone(), wake);
        self.sender = Some(sender);
        self.assets_sent = false;
        self.ui_dirty = true;
        if let Some(tag) = self.tabs.active_id() {
            cef::set_active(tag);
        }
    }

    pub fn shutdown(&mut self) -> Result<(), String> {
        self.sender = None;
        self.storage.shutdown()
    }

    fn assets(&self) -> UiAssets {
        UiAssets {
            width: self.atlas.width,
            height: self.atlas.height,
            alpha: self.atlas.alpha.clone(),
        }
    }

    fn publish_ui(&mut self) {
        let Some(sender) = self.sender.clone() else {
            return;
        };
        if !self.assets_sent {
            match sender.try_send(Command::UiAssets(Arc::new(self.assets()))) {
                Ok(()) => self.assets_sent = true,
                Err(TrySendError::Full(_)) => return,
                Err(TrySendError::Disconnected(_)) => return,
            }
        }
        if self.ui_dirty {
            let editing = self
                .editor
                .as_ref()
                .map(|editor| (editor.text.as_str(), editor.cursor));
            let state = UiState {
                tabs: &self.tabs,
                editing,
                hints: &self.hints,
                selected_hint: self.selected_hint,
            };
            let scene = Arc::new(ui::build(self.width, self.height, &self.atlas, &state));
            if sender.try_send(Command::Ui(Some(scene))).is_ok() {
                self.ui_dirty = false;
            }
        }
    }

    pub fn sync_size(&mut self, physical_width: u32, physical_height: u32, factor: f64) {
        let scale = if factor.is_finite() && factor > 0.0 {
            factor as f32
        } else {
            1.0
        };
        let width = (physical_width as f32 / scale).max(1.0);
        let height = (physical_height as f32 / scale).max(1.0);
        if (self.width - width).abs() < 0.01
            && (self.height - height).abs() < 0.01
            && (self.scale - scale).abs() < 0.001
        {
            return;
        }
        self.width = width;
        self.height = height;
        self.scale = scale;
        self.ui_dirty = true;
        if self.started {
            let tags = self
                .created
                .iter()
                .copied()
                .filter(|tag| !self.closing.contains(tag))
                .collect::<Vec<_>>();
            for tag in tags {
                self.sync_view(tag);
            }
        }
    }

    fn logical_page_size(&self) -> (i32, i32) {
        let (width, height) = ui::page_logical_size(self.width, self.height);
        (
            (width.round() as i32).max(1),
            (height.round() as i32).max(1),
        )
    }

    fn sync_view(&self, tag: u64) {
        let (width, height) = self.logical_page_size();
        cef::set_view(tag, width, height, self.scale);
    }

    pub fn on_epoch(&mut self, epoch: u64) -> Result<(), String> {
        if self.current_epoch == epoch {
            return Ok(());
        }
        self.current_epoch = epoch;
        cef::set_epoch(epoch);
        if epoch > 0 && !self.started {
            self.started = true;
            if let Some(tag) = self.tabs.active_id() {
                self.show_tab(tag)?;
            }
        } else if epoch == 0 {
            self.started = false;
        }
        Ok(())
    }

    fn active_forward_tag(&self) -> Option<u64> {
        let tag = self.tabs.active_id()?;
        (self.created.contains(&tag) && !self.closing.contains(&tag)).then_some(tag)
    }

    fn create_browser(&mut self, tag: u64, url: &str) -> Result<(), String> {
        if self.close_all
            || self.closing.contains(&tag)
            || self.created.contains(&tag)
            || self.creating.contains_key(&tag)
            || !self.started
            || self.current_epoch == 0
        {
            return Ok(());
        }
        let (width, height) = self.logical_page_size();
        if !cef::create_browser(tag, width, height, self.scale, url) {
            return Err(format!("CEF rejected browser creation for tab {tag}"));
        }
        self.creating.insert(tag, url.to_owned());
        Ok(())
    }

    fn show_tab(&mut self, tag: u64) -> Result<(), String> {
        let Some(tab) = self.tabs.get(tag) else {
            return Ok(());
        };
        let url = tab.url.clone();
        cef::set_active(tag);
        if self.created.contains(&tag) && !self.closing.contains(&tag) {
            cef::set_hidden(tag, false);
            cef::set_focus(tag, true);
            self.sync_view(tag);
        } else if !self.creating.contains_key(&tag) && !self.closing.contains(&tag) {
            self.create_browser(tag, &url)?;
        }
        Ok(())
    }

    fn open_tab(&mut self, url: &str) -> Result<(), String> {
        if let Some(previous) = self.tabs.active_id()
            && self.created.contains(&previous)
            && !self.closing.contains(&previous)
        {
            cef::set_hidden(previous, true);
            cef::set_focus(previous, false);
        }
        let tag = self.tabs.open(url);
        self.clear_editor();
        cef::set_active(tag);
        if self.started && self.current_epoch > 0 {
            self.create_browser(tag, url)?;
        }
        self.ui_dirty = true;
        Ok(())
    }

    fn close_tab(&mut self, tag: u64) -> Result<(), String> {
        if self.tabs.get(tag).is_none() {
            return Ok(());
        }
        let was_active = self.tabs.active_id() == Some(tag);
        if self.created.contains(&tag) {
            if self.closing.insert(tag) {
                cef::close(tag, true);
            }
        } else if self.creating.contains_key(&tag) {
            self.closing.insert(tag);
        }
        let next = self.tabs.close(tag);
        if was_active {
            self.clear_editor();
            self.pointer_in_page = false;
            if let Some(next) = next {
                cef::set_active(next);
                self.show_tab(next)?;
            } else {
                cef::set_active(0);
            }
        }
        self.ui_dirty = true;
        Ok(())
    }

    fn activate_tab(&mut self, tag: u64) -> Result<(), String> {
        if self.tabs.active_id() == Some(tag) {
            cef::set_focus(tag, true);
            return Ok(());
        }
        let previous = self.tabs.active_id();
        if let Some(previous) = previous
            && self.created.contains(&previous)
            && !self.closing.contains(&previous)
        {
            cef::set_hidden(previous, true);
            cef::set_focus(previous, false);
        }
        if !self.tabs.select(tag) {
            return Ok(());
        }
        self.clear_editor();
        self.pointer_in_page = false;
        cef::set_active(tag);
        if self.started && self.current_epoch > 0 {
            self.show_tab(tag)?;
        }
        self.ui_dirty = true;
        Ok(())
    }

    fn clear_hints(&mut self) {
        self.hints.clear();
        self.selected_hint = None;
        self.hint_seq = self.hint_seq.wrapping_add(1);
        self.ui_dirty = true;
    }

    fn clear_editor(&mut self) {
        self.editor = None;
        self.clear_hints();
    }

    fn cancel_editor(&mut self) {
        self.clear_editor();
    }

    fn focus_address(&mut self) {
        if self.tabs.active_id().is_none()
            && let Err(error) = self.open_tab("about:blank")
        {
            tracing::error!(%error, "failed to open tab for address bar");
            return;
        }
        let Some(tab) = self.tabs.active() else {
            return;
        };
        if tab.url.is_empty() || tab.url == "about:blank" {
            self.editor = Some(Editor::new(""));
        } else {
            self.editor = Some(Editor::new(&tab.url));
        }
        self.clear_hints();
        self.ui_dirty = true;
    }

    fn submit_editor(&mut self) -> Result<(), String> {
        let selected = self
            .selected_hint
            .and_then(|index| self.hints.get(index))
            .map(|hit| hit.url.clone());
        let text = self
            .editor
            .take()
            .map(|editor| editor.text)
            .unwrap_or_default();
        self.clear_hints();
        let target =
            selected.or_else(|| omnibox::normalize(&text).map(|target| target.url().to_owned()));
        if let Some(url) = target {
            self.navigate(&url)?;
        }
        Ok(())
    }

    fn navigate(&mut self, url: &str) -> Result<(), String> {
        let Some(tag) = self.tabs.active_id() else {
            return self.open_tab(url);
        };
        if let Some(tab) = self.tabs.get_mut(tag) {
            if tab.url != url {
                tab.url = url.to_owned();
                tab.page_id = None;
                tab.bookmarked = false;
                tab.last_recorded_url = None;
            }
            tab.loading = true;
        }
        self.clear_editor();
        if self.started && self.current_epoch > 0 {
            if self.created.contains(&tag) && !self.closing.contains(&tag) {
                cef::navigate(tag, url);
            } else if !self.creating.contains_key(&tag) && !self.closing.contains(&tag) {
                self.create_browser(tag, url)?;
            }
        }
        self.ui_dirty = true;
        Ok(())
    }

    fn on_editor_changed(&mut self) {
        self.hint_seq = self.hint_seq.wrapping_add(1);
        self.hints.clear();
        self.selected_hint = None;
        self.ui_dirty = true;
        if self.storage.is_private() {
            return;
        }
        let Some(editor) = self.editor.as_ref() else {
            return;
        };
        if editor.text.trim().is_empty() {
            return;
        }
        let seq = self.hint_seq;
        if !self
            .storage
            .request_hints(seq, editor.text.clone(), HINT_LIMIT)
        {
            tracing::warn!("hint request rejected by full storage queue");
        }
    }

    fn select_hint(&mut self, delta: i32) {
        if self.hints.is_empty() {
            self.selected_hint = None;
            return;
        }
        let len = self.hints.len();
        let next = match (self.selected_hint, delta >= 0) {
            (None, true) => 0,
            (None, false) => len - 1,
            (Some(index), true) => (index + 1) % len,
            (Some(index), false) => (index + len - 1) % len,
        };
        self.selected_hint = Some(next);
        self.ui_dirty = true;
    }

    fn reload_active(&self) {
        if let Some(tag) = self.active_forward_tag() {
            cef::reload(tag);
        }
    }

    fn stop_active(&self) {
        if let Some(tag) = self.active_forward_tag() {
            cef::stop(tag);
        }
    }

    fn back_active(&self) {
        if let Some(tag) = self.active_forward_tag() {
            cef::back(tag);
        }
    }

    fn forward_active(&self) {
        if let Some(tag) = self.active_forward_tag() {
            cef::forward(tag);
        }
    }

    fn bookmark_active(&mut self) {
        if self.storage.is_private() {
            return;
        }
        let Some(tab) = self.tabs.active() else {
            return;
        };
        let Some(page_id) = tab.page_id else {
            tracing::warn!("bookmark skipped: page has no recorded history entry");
            return;
        };
        let label = if tab.title.trim().is_empty() {
            tab.url.clone()
        } else {
            tab.title.clone()
        };
        let at = now_epoch();
        if !self.storage.bookmark(tab.id, page_id, label, at) {
            tracing::warn!("bookmark request rejected by full storage queue");
        }
    }

    fn editor_key(
        &mut self,
        event: &KeyEvent,
        named: Option<NamedKey>,
        ctrl: bool,
        alt: bool,
    ) -> Result<(), String> {
        if event.state != ElementState::Pressed {
            return Ok(());
        }
        match named {
            Some(NamedKey::Enter) => return self.submit_editor(),
            Some(NamedKey::ArrowDown) => {
                self.select_hint(1);
                return Ok(());
            }
            Some(NamedKey::ArrowUp) => {
                self.select_hint(-1);
                return Ok(());
            }
            Some(NamedKey::Tab) => {
                if !self.hints.is_empty() {
                    self.select_hint(1);
                }
                return Ok(());
            }
            _ => {}
        }
        let mut edited = false;
        let mut moved = false;
        if let Some(editor) = self.editor.as_mut() {
            match named {
                Some(NamedKey::Backspace) => {
                    editor.backspace();
                    edited = true;
                }
                Some(NamedKey::Delete) => {
                    editor.delete();
                    edited = true;
                }
                Some(NamedKey::ArrowLeft) => {
                    editor.left();
                    moved = true;
                }
                Some(NamedKey::ArrowRight) => {
                    editor.right();
                    moved = true;
                }
                Some(NamedKey::Home) => {
                    editor.home();
                    moved = true;
                }
                Some(NamedKey::End) => {
                    editor.end();
                    moved = true;
                }
                _ => {
                    if !ctrl
                        && !alt
                        && let Some(text) = event.text.as_ref()
                    {
                        let printable = text.chars().any(|ch| !ch.is_control());
                        editor.insert_text(text.as_str());
                        if printable {
                            edited = true;
                        }
                    }
                }
            }
        }
        if edited {
            self.on_editor_changed();
        } else if moved {
            self.ui_dirty = true;
        }
        Ok(())
    }

    pub fn keyboard_input(&mut self, event: &KeyEvent) -> Result<(), String> {
        let pressed = event.state == ElementState::Pressed;
        let code = match event.physical_key {
            PhysicalKey::Code(code) => Some(code),
            PhysicalKey::Unidentified(_) => None,
        };
        let named = match &event.logical_key {
            Key::Named(named) => Some(*named),
            _ => None,
        };
        let ctrl = self.modifiers & EVENTFLAG_CONTROL_DOWN != 0;
        let alt = self.modifiers & EVENTFLAG_ALT_DOWN != 0;
        if pressed {
            if ctrl && let Some(code) = code {
                match code {
                    KeyCode::KeyL => {
                        self.focus_address();
                        return Ok(());
                    }
                    KeyCode::KeyT => {
                        return self.open_tab("about:blank");
                    }
                    KeyCode::KeyW => {
                        if let Some(tag) = self.tabs.active_id() {
                            return self.close_tab(tag);
                        }
                        return Ok(());
                    }
                    KeyCode::KeyD => {
                        self.bookmark_active();
                        return Ok(());
                    }
                    KeyCode::KeyR => {
                        self.reload_active();
                        return Ok(());
                    }
                    _ => {}
                }
            }
            if code == Some(KeyCode::F5) {
                self.reload_active();
                return Ok(());
            }
            if named == Some(NamedKey::Escape) {
                if self.editor.is_some() {
                    self.cancel_editor();
                } else if !self.hints.is_empty() {
                    self.clear_hints();
                } else {
                    self.stop_active();
                }
                return Ok(());
            }
        }
        if self.editor.is_some() {
            return self.editor_key(event, named, ctrl, alt);
        }
        let tag = self.active_forward_tag();
        if pressed {
            if let Some(tag) = tag {
                let vk = code.map_or(0, virtual_key);
                cef::key(tag, cef::KEY_RAWKEYDOWN, self.modifiers, vk, 0, 0);
                if vk != 0 {
                    self.forwarded_keys.insert(vk);
                }
                if !ctrl
                    && !alt
                    && let Some(text) = event.text.as_ref()
                {
                    let bytes = text.as_bytes();
                    if bytes.len() == 1 && bytes[0] >= 0x20 && bytes[0] != 0x7F {
                        let character = u16::from(bytes[0]);
                        cef::key(tag, cef::KEY_CHAR, self.modifiers, vk, character, character);
                    }
                }
            }
        } else if let Some(code) = code {
            let vk = virtual_key(code);
            if vk != 0
                && self.forwarded_keys.remove(&vk)
                && let Some(tag) = tag
            {
                cef::key(tag, cef::KEY_KEYUP, self.modifiers, vk, 0, 0);
            }
        }
        Ok(())
    }

    pub fn modifiers_changed(&mut self, state: ModifiersState) {
        self.modifiers = modifier_flags(state);
    }

    fn hit_at(&self, x: f32, y: f32) -> Hit {
        ui::hit_test(
            self.width,
            self.height,
            &self.tabs,
            self.hints.len().min(MAX_HINTS),
            x,
            y,
        )
    }

    fn page_point(&self, x: f32, y: f32) -> (i32, i32) {
        (
            x.round() as i32,
            ((y - ui::CHROME_HEIGHT).max(0.0)).round() as i32,
        )
    }

    pub fn cursor_moved(&mut self, x: f32, y: f32) {
        self.cursor = (x, y);
        let hit = self.hit_at(x, y);
        if hit == Hit::Page {
            if let Some(tag) = self.active_forward_tag() {
                let (px, py) = self.page_point(x, y);
                cef::mouse_move(tag, px, py, self.modifiers, false);
                self.pointer_in_page = true;
            }
        } else if self.pointer_in_page {
            if let Some(tag) = self.active_forward_tag() {
                let (px, py) = self.page_point(x, y);
                cef::mouse_move(tag, px, py, self.modifiers, true);
            }
            self.pointer_in_page = false;
        }
    }

    pub fn cursor_left(&mut self) {
        if self.pointer_in_page {
            if let Some(tag) = self.active_forward_tag() {
                let (px, py) = self.page_point(self.cursor.0, self.cursor.1);
                cef::mouse_move(tag, px, py, self.modifiers, true);
            }
            self.pointer_in_page = false;
        }
    }

    pub fn mouse_input(&mut self, button: MouseButton, state: ElementState) -> Result<(), String> {
        let (x, y) = self.cursor;
        let hit = self.hit_at(x, y);
        if state == ElementState::Pressed {
            if button == MouseButton::Left {
                match hit {
                    Hit::Tab(tag) => return self.activate_tab(tag),
                    Hit::CloseTab(tag) => return self.close_tab(tag),
                    Hit::NewTab => return self.open_tab("about:blank"),
                    Hit::Back => {
                        self.back_active();
                        return Ok(());
                    }
                    Hit::Forward => {
                        self.forward_active();
                        return Ok(());
                    }
                    Hit::Reload => {
                        self.reload_active();
                        return Ok(());
                    }
                    Hit::Address => {
                        self.focus_address();
                        return Ok(());
                    }
                    Hit::Hint(index) => {
                        if let Some(url) = self.hints.get(index).map(|hit| hit.url.clone()) {
                            self.clear_editor();
                            return self.navigate(&url);
                        }
                        return Ok(());
                    }
                    Hit::Page | Hit::None => {}
                }
            }
            if hit == Hit::Page
                && let Some(button_index) = mouse_button_index(button)
            {
                if button == MouseButton::Left && self.editor.is_some() {
                    self.cancel_editor();
                }
                if let Some(tag) = self.active_forward_tag() {
                    if button == MouseButton::Left {
                        cef::set_focus(tag, true);
                    }
                    let (px, py) = self.page_point(x, y);
                    cef::mouse_click(tag, px, py, button_index, false, 1, self.modifiers);
                    self.page_button = Some((tag, button_index));
                }
            }
        } else if let Some((tag, button_index)) = self.page_button.take()
            && self.created.contains(&tag)
            && !self.closing.contains(&tag)
        {
            let (px, py) = self.page_point(x, y);
            cef::mouse_click(tag, px, py, button_index, true, 1, self.modifiers);
        }
        Ok(())
    }

    pub fn wheel(&mut self, delta: MouseScrollDelta) {
        let (x, y) = self.cursor;
        if self.hit_at(x, y) != Hit::Page {
            return;
        }
        let Some(tag) = self.active_forward_tag() else {
            return;
        };
        let (dx, dy) = match delta {
            MouseScrollDelta::LineDelta(dx, dy) => {
                ((dx * 40.0).round() as i32, (dy * 40.0).round() as i32)
            }
            MouseScrollDelta::PixelDelta(delta) => (delta.x.round() as i32, delta.y.round() as i32),
        };
        let (px, py) = self.page_point(x, y);
        cef::mouse_wheel(tag, px, py, dx, dy, self.modifiers);
    }

    pub fn focus_changed(&mut self, focused: bool) {
        if let Some(tag) = self.active_forward_tag() {
            cef::set_focus(tag, focused);
        }
    }

    pub fn poll_storage(&mut self) {
        let events = self.storage.poll(16);
        for event in events {
            match event {
                StorageEvent::Search { seq, result } => {
                    if seq != self.hint_seq || self.editor.is_none() {
                        continue;
                    }
                    match result {
                        Ok(hits) => {
                            self.hints = hits;
                            self.hints.truncate(MAX_HINTS);
                            self.selected_hint = None;
                            self.ui_dirty = true;
                        }
                        Err(error) => {
                            tracing::warn!(%error, "history hint search failed");
                            self.hints.clear();
                            self.selected_hint = None;
                            self.ui_dirty = true;
                        }
                    }
                }
                StorageEvent::Recorded { tab, url, result } => match result {
                    Ok(id) => {
                        if let Some(tab) = self.tabs.get_mut(tab)
                            && tab.url == url
                        {
                            tab.page_id = Some(id);
                        }
                    }
                    Err(error) => tracing::warn!(%error, "history record failed"),
                },
                StorageEvent::Bookmarked {
                    tab,
                    page_id,
                    result,
                } => match result {
                    Ok(()) => {
                        if let Some(tab) = self.tabs.get_mut(tab)
                            && tab.page_id == Some(page_id)
                        {
                            tab.bookmarked = true;
                            self.ui_dirty = true;
                        }
                    }
                    Err(error) => tracing::warn!(%error, "bookmark failed"),
                },
            }
        }
    }

    fn on_created(&mut self, tag: u64) -> Result<(), String> {
        let initial_url = self.creating.remove(&tag);
        self.created.insert(tag);
        if self.close_all || self.closing.contains(&tag) || self.tabs.get(tag).is_none() {
            if self.closing.insert(tag) {
                cef::close(tag, true);
            }
            return Ok(());
        }
        if self.tabs.active_id() == Some(tag) {
            cef::set_active(tag);
            cef::set_hidden(tag, false);
            self.sync_view(tag);
            cef::set_focus(tag, true);
        } else {
            cef::set_hidden(tag, true);
            self.sync_view(tag);
            if let Some(active) = self.tabs.active_id() {
                cef::set_active(active);
            }
        }
        if let Some(initial_url) = initial_url
            && let Some(tab) = self.tabs.get(tag)
            && tab.url != initial_url
        {
            cef::navigate(tag, &tab.url);
        }
        self.ui_dirty = true;
        Ok(())
    }

    fn on_closed(&mut self, tag: u64) {
        self.created.remove(&tag);
        self.creating.remove(&tag);
        self.closing.remove(&tag);
        self.forwarded_keys.clear();
        if self
            .page_button
            .is_some_and(|(button_tag, _)| button_tag == tag)
        {
            self.page_button = None;
        }
        self.ui_dirty = true;
    }

    fn on_address(&mut self, tag: u64, url: String) {
        if let Some(tab) = self.tabs.get_mut(tag)
            && tab.url != url
        {
            tab.url = url;
            tab.page_id = None;
            tab.bookmarked = false;
            tab.last_recorded_url = None;
            self.ui_dirty = true;
        }
    }

    fn on_title(&mut self, tag: u64, title: String) {
        if let Some(tab) = self.tabs.get_mut(tag)
            && tab.title != title
        {
            tab.title = title;
            if self.tabs.active_id() == Some(tag) {
                self.ui_dirty = true;
            }
        }
    }

    fn on_loading(&mut self, tag: u64, loading: bool, can_go_back: bool, can_go_forward: bool) {
        let active = self.tabs.active_id() == Some(tag);
        let private = self.storage.is_private();
        let smoke_requested = active && self.smoke_target.is_some();
        let mut record = None;
        let mut smoke_loaded = false;
        if let Some(tab) = self.tabs.get_mut(tag) {
            tab.loading = loading;
            tab.can_go_back = can_go_back;
            tab.can_go_forward = can_go_forward;
            if !loading && history_eligible(&tab.url) {
                let url = tab.url.clone();
                let title = tab.title.clone();
                if !private {
                    tab.page_id = None;
                    record = Some((url, title));
                }
                if smoke_requested {
                    smoke_loaded = true;
                }
            }
        } else {
            return;
        }
        if !active {
            return;
        }
        if smoke_loaded {
            self.smoke_loaded = true;
        }
        if let Some((url, title)) = record {
            let at = now_epoch();
            if !self.storage.record_visit(tag, url, title, at) {
                tracing::warn!("history request rejected by full storage queue");
            }
        }
        self.ui_dirty = true;
    }

    pub fn handle_bridge_events(&mut self) -> Result<(), String> {
        let mut failure = None;
        for event in cef::take_events() {
            match event {
                BridgeEvent::Created { tag, .. } => {
                    if let Err(error) = self.on_created(tag)
                        && failure.is_none()
                    {
                        failure = Some(error);
                    }
                }
                BridgeEvent::Closed { tag } => self.on_closed(tag),
                BridgeEvent::Address { tag, url } => self.on_address(tag, url),
                BridgeEvent::Title { tag, title } => self.on_title(tag, title),
                BridgeEvent::Loading {
                    tag,
                    loading,
                    can_go_back,
                    can_go_forward,
                } => self.on_loading(tag, loading, can_go_back, can_go_forward),
                BridgeEvent::PaintAccepted { tag } => {
                    if self.tabs.active_id() == Some(tag) {
                        self.paints_accepted = self.paints_accepted.saturating_add(1);
                    }
                }
                BridgeEvent::Failed { tag, message } => {
                    if failure.is_none() {
                        failure = Some(format!("CEF tag {tag}: {message}"));
                    }
                }
            }
        }
        match failure {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    pub fn after_cef_work(&mut self) {
        cef::poll();
        self.publish_ui();
    }

    pub fn request_close(&mut self) {
        self.close_all = true;
        let created = self.created.iter().copied().collect::<Vec<_>>();
        for tag in created {
            if self.closing.insert(tag) {
                cef::close(tag, true);
            }
        }
        let creating = self.creating.keys().copied().collect::<Vec<_>>();
        for tag in creating {
            self.closing.insert(tag);
        }
    }

    pub fn has_browsers(&self) -> bool {
        !self.created.is_empty() || !self.creating.is_empty()
    }

    pub fn smoke_complete(&mut self) -> Option<String> {
        let target = self.smoke_target.clone()?;
        if self.smoke_reported || !self.smoke_loaded || self.paints_accepted == 0 {
            return None;
        }
        let (completed, unused, quarantined) = cef::counts();
        if completed == 0 {
            return None;
        }
        self.smoke_reported = true;
        Some(format!(
            "Browser smoke passed: {target} loaded, paints {}, leases completed {completed}, unused {unused}, quarantined {quarantined}.",
            self.paints_accepted
        ))
    }
}
