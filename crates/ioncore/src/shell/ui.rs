//! Shell chrome layout, hit testing and the CPU vertex stream consumed by the
//! render worker's UI pipelines. Coordinates are logical window pixels; scene
//! vertices are emitted in normalized device coordinates.

use ioncore_render::compositor::UiScreen;
use ioncore_storage::SearchHit;

use super::{
    font::{Atlas, NOMINAL_LOGICAL_PIXELS},
    tabs::Tabs,
};

pub const TAB_STRIP_HEIGHT: f32 = 28.0;
pub const TOOLBAR_HEIGHT: f32 = 36.0;
pub const CHROME_HEIGHT: f32 = TAB_STRIP_HEIGHT + TOOLBAR_HEIGHT;
pub const HINT_HEIGHT: f32 = 26.0;
pub const MAX_HINTS: usize = 6;
const TAB_GAP: f32 = 4.0;
const TAB_MIN_WIDTH: f32 = 90.0;
const TAB_MAX_WIDTH: f32 = 200.0;
const NEW_TAB_WIDTH: f32 = 28.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    fn contains(self, x: f32, y: f32) -> bool {
        x >= self.x && x <= self.x + self.width && y >= self.y && y <= self.y + self.height
    }
}

pub fn tab_width(window_width: f32, count: usize) -> f32 {
    let count = count.max(1) as f32;
    let available = (window_width - TAB_GAP * 2.0 - 8.0 - NEW_TAB_WIDTH - 8.0) / count;
    available.clamp(TAB_MIN_WIDTH, TAB_MAX_WIDTH)
}

pub fn tab_rect(window_width: f32, index: usize, count: usize) -> Rect {
    let width = tab_width(window_width, count);
    Rect {
        x: TAB_GAP + index as f32 * (width + TAB_GAP),
        y: 4.0,
        width,
        height: TAB_STRIP_HEIGHT - 8.0,
    }
}

fn close_rect(tab: Rect) -> Rect {
    Rect {
        x: tab.x + tab.width - 20.0,
        y: tab.y + 2.0,
        width: 18.0,
        height: tab.height - 4.0,
    }
}

fn new_tab_rect(window_width: f32, count: usize) -> Rect {
    let width = tab_width(window_width, count);
    Rect {
        x: TAB_GAP + count as f32 * (width + TAB_GAP),
        y: 4.0,
        width: NEW_TAB_WIDTH,
        height: TAB_STRIP_HEIGHT - 8.0,
    }
}

fn button_rect(index: usize) -> Rect {
    Rect {
        x: 8.0 + index as f32 * 32.0,
        y: TAB_STRIP_HEIGHT + 6.0,
        width: 28.0,
        height: 24.0,
    }
}

pub fn address_rect(window_width: f32) -> Rect {
    Rect {
        x: 108.0,
        y: TAB_STRIP_HEIGHT + 6.0,
        width: (window_width - 108.0 - 8.0).max(40.0),
        height: 24.0,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    None,
    Page,
    Tab(u64),
    CloseTab(u64),
    NewTab,
    Back,
    Forward,
    Reload,
    Address,
    Hint(usize),
}

pub fn hit_test(
    window_width: f32,
    window_height: f32,
    tabs: &Tabs,
    visible_hints: usize,
    x: f32,
    y: f32,
) -> Hit {
    if x < 0.0 || y < 0.0 || x > window_width || y > window_height {
        return Hit::None;
    }
    let address = address_rect(window_width);
    let hint_rows = visible_hints.min(MAX_HINTS);
    if hint_rows > 0 && x >= address.x && x <= address.x + address.width {
        let hints_bottom = CHROME_HEIGHT + hint_rows as f32 * HINT_HEIGHT;
        if y >= CHROME_HEIGHT && y < hints_bottom {
            let index = ((y - CHROME_HEIGHT) / HINT_HEIGHT) as usize;
            if index < hint_rows {
                return Hit::Hint(index);
            }
        }
    }
    if y < TAB_STRIP_HEIGHT {
        let count = tabs.len();
        for (index, tab) in tabs.iter().enumerate() {
            let rect = tab_rect(window_width, index, count);
            if rect.contains(x, y) {
                if close_rect(rect).contains(x, y) {
                    return Hit::CloseTab(tab.id);
                }
                return Hit::Tab(tab.id);
            }
        }
        if new_tab_rect(window_width, count).contains(x, y) {
            return Hit::NewTab;
        }
        return Hit::None;
    }
    if y < CHROME_HEIGHT {
        if button_rect(0).contains(x, y) {
            return Hit::Back;
        }
        if button_rect(1).contains(x, y) {
            return Hit::Forward;
        }
        if button_rect(2).contains(x, y) {
            return Hit::Reload;
        }
        if address.contains(x, y) {
            return Hit::Address;
        }
        return Hit::None;
    }
    Hit::Page
}

pub fn page_logical_size(window_width: f32, window_height: f32) -> (f32, f32) {
    (
        window_width.max(1.0).round(),
        (window_height - CHROME_HEIGHT).max(1.0).round(),
    )
}

#[derive(Debug, Clone)]
pub struct Editor {
    pub text: String,
    pub cursor: usize,
    pub select_all: bool,
}

impl Editor {
    pub fn new(text: &str) -> Self {
        let mut editor = Self {
            text: text.into(),
            cursor: 0,
            select_all: true,
        };
        editor.cursor = editor.text.len();
        editor
    }

    fn bound(&self, index: usize) -> usize {
        let mut index = index.min(self.text.len());
        while index > 0 && !self.text.is_char_boundary(index) {
            index -= 1;
        }
        index
    }

    pub fn insert_char(&mut self, ch: char) {
        if ch.is_control() {
            return;
        }
        if self.select_all {
            self.text.clear();
            self.cursor = 0;
            self.select_all = false;
        }
        self.cursor = self.bound(self.cursor);
        self.text.insert(self.cursor, ch);
        self.cursor += ch.len_utf8();
    }

    pub fn insert_text(&mut self, text: &str) {
        for ch in text.chars() {
            self.insert_char(ch);
        }
    }

    pub fn backspace(&mut self) {
        if self.select_all {
            self.text.clear();
            self.cursor = 0;
            self.select_all = false;
            return;
        }
        self.cursor = self.bound(self.cursor);
        if let Some((index, _)) = self.text[..self.cursor].char_indices().last() {
            self.text.remove(index);
            self.cursor = index;
        }
    }

    pub fn delete(&mut self) {
        if self.select_all {
            self.text.clear();
            self.cursor = 0;
            self.select_all = false;
            return;
        }
        self.cursor = self.bound(self.cursor);
        if self.cursor < self.text.len() {
            self.text.remove(self.cursor);
        }
    }

    pub fn left(&mut self) {
        if self.select_all {
            self.select_all = false;
            self.cursor = 0;
            return;
        }
        self.cursor = self.bound(self.cursor);
        if let Some((index, _)) = self.text[..self.cursor].char_indices().last() {
            self.cursor = index;
        }
    }

    pub fn right(&mut self) {
        if self.select_all {
            self.select_all = false;
            self.cursor = self.text.len();
            return;
        }
        self.cursor = self.bound(self.cursor);
        if let Some(ch) = self.text[self.cursor..].chars().next() {
            self.cursor += ch.len_utf8();
        }
    }

    pub fn home(&mut self) {
        self.select_all = false;
        self.cursor = 0;
    }

    pub fn end(&mut self) {
        self.select_all = false;
        self.cursor = self.text.len();
    }
}

pub struct UiState<'a> {
    pub tabs: &'a Tabs,
    pub editing: Option<(&'a str, usize)>,
    pub hints: &'a [SearchHit],
    pub selected_hint: Option<usize>,
}

struct Painter<'a> {
    width: f32,
    height: f32,
    atlas: &'a Atlas,
    screen: UiScreen,
}

impl Painter<'_> {
    fn ndc(&self, x: f32, y: f32) -> [f32; 2] {
        [x / self.width * 2.0 - 1.0, 1.0 - y / self.height * 2.0]
    }

    fn rect(&mut self, rect: Rect, color: [f32; 3], alpha: f32) {
        if rect.width <= 0.0 || rect.height <= 0.0 || alpha <= 0.0 {
            return;
        }
        let x0 = rect.x;
        let y0 = rect.y;
        let x1 = rect.x + rect.width;
        let y1 = rect.y + rect.height;
        let corners = [
            self.ndc(x0, y0),
            self.ndc(x1, y0),
            self.ndc(x0, y1),
            self.ndc(x1, y0),
            self.ndc(x1, y1),
            self.ndc(x0, y1),
        ];
        for corner in corners {
            self.screen
                .solids
                .push([corner[0], corner[1], color[0], color[1], color[2], alpha]);
        }
    }

    fn scale_for(&self, size: f32) -> f32 {
        (size / NOMINAL_LOGICAL_PIXELS) / self.atlas.scale as f32
    }

    fn measure(&self, text: &str, size: f32) -> f32 {
        let scale = self.scale_for(size);
        text.chars()
            .map(|ch| {
                self.atlas
                    .glyph(ch)
                    .map_or(0.0, |glyph| glyph.advance as f32 * scale)
            })
            .sum()
    }

    fn elide(&self, text: &str, size: f32, max_width: f32) -> String {
        if self.measure(text, size) <= max_width {
            return text.to_owned();
        }
        let ellipsis_width = self.measure("…", size);
        let mut result = String::new();
        let mut width = 0.0;
        for ch in text.chars() {
            let advance = self
                .atlas
                .glyph(ch)
                .map_or(0.0, |glyph| glyph.advance as f32 * self.scale_for(size));
            if width + advance + ellipsis_width > max_width {
                break;
            }
            result.push(ch);
            width += advance;
        }
        result.push('…');
        result
    }

    fn text(
        &mut self,
        x: f32,
        row_y: f32,
        row_height: f32,
        text: &str,
        size: f32,
        color: [f32; 3],
    ) -> f32 {
        let scale = self.scale_for(size);
        let line_height = self.atlas.line_height as f32 * scale;
        let top = row_y + (row_height - line_height) * 0.5;
        let mut pen = x;
        for ch in text.chars() {
            let Some(glyph) = self.atlas.glyph(ch) else {
                continue;
            };
            let advance = glyph.advance as f32 * scale;
            if glyph.width > 0 && glyph.height > 0 {
                let gx = pen + glyph.bearing_x as f32 * scale;
                let gy = top + glyph.bearing_y as f32 * scale;
                let gw = glyph.width as f32 * scale;
                let gh = glyph.height as f32 * scale;
                let inv_w = 1.0 / self.atlas.width as f32;
                let inv_h = 1.0 / self.atlas.height as f32;
                let u0 = glyph.x as f32 * inv_w;
                let v0 = glyph.y as f32 * inv_h;
                let u1 = (glyph.x + glyph.width) as f32 * inv_w;
                let v1 = (glyph.y + glyph.height) as f32 * inv_h;
                let corners = [
                    (gx, gy, u0, v0),
                    (gx + gw, gy, u1, v0),
                    (gx, gy + gh, u0, v1),
                    (gx + gw, gy, u1, v0),
                    (gx + gw, gy + gh, u1, v1),
                    (gx, gy + gh, u0, v1),
                ];
                for (px, py, u, v) in corners {
                    let ndc = self.ndc(px, py);
                    self.screen
                        .texts
                        .push([ndc[0], ndc[1], u, v, color[0], color[1], color[2], 1.0]);
                }
            }
            pen += advance;
        }
        pen - x
    }
}

const BG_TAB_STRIP: [f32; 3] = [0.07, 0.08, 0.10];
const BG_TOOLBAR: [f32; 3] = [0.095, 0.105, 0.125];
const BG_TAB_ACTIVE: [f32; 3] = [0.16, 0.18, 0.22];
const BG_TAB_IDLE: [f32; 3] = [0.08, 0.09, 0.11];
const BG_BUTTON: [f32; 3] = [0.13, 0.145, 0.175];
const BG_ADDRESS: [f32; 3] = [0.05, 0.055, 0.07];
const BG_ADDRESS_EDIT: [f32; 3] = [0.08, 0.09, 0.12];
const BG_HINT: [f32; 3] = [0.15, 0.17, 0.21];
const BG_HINT_SELECTED: [f32; 3] = [0.20, 0.28, 0.38];
const ACCENT: [f32; 3] = [0.35, 0.62, 0.95];
const TEXT: [f32; 3] = [0.90, 0.92, 0.95];
const TEXT_DIM: [f32; 3] = [0.48, 0.52, 0.58];

pub fn build(
    window_width: f32,
    window_height: f32,
    atlas: &Atlas,
    state: &UiState<'_>,
) -> UiScreen {
    let width = window_width.max(1.0);
    let height = window_height.max(1.0);
    let mut painter = Painter {
        width,
        height,
        atlas,
        screen: UiScreen::default(),
    };
    let page_top = (1.0 - 2.0 * CHROME_HEIGHT / height).clamp(-1.0, 1.0);
    painter.screen.page = [-1.0, -1.0, 1.0, page_top];

    painter.rect(
        Rect {
            x: 0.0,
            y: 0.0,
            width,
            height: TAB_STRIP_HEIGHT,
        },
        BG_TAB_STRIP,
        1.0,
    );
    painter.rect(
        Rect {
            x: 0.0,
            y: TAB_STRIP_HEIGHT,
            width,
            height: TOOLBAR_HEIGHT,
        },
        BG_TOOLBAR,
        1.0,
    );

    let tab_count = state.tabs.len();
    let active_id = state.tabs.active_id();
    for (index, tab) in state.tabs.iter().enumerate() {
        let rect = tab_rect(width, index, tab_count);
        let active = Some(tab.id) == active_id;
        painter.rect(rect, if active { BG_TAB_ACTIVE } else { BG_TAB_IDLE }, 1.0);
        let close = close_rect(rect);
        let title_max = (close.x - rect.x - 12.0).max(0.0);
        let title = painter.elide(tab.display_title(), 13.0, title_max);
        painter.text(
            rect.x + 8.0,
            rect.y,
            rect.height,
            &title,
            13.0,
            if active { TEXT } else { TEXT_DIM },
        );
        painter.text(close.x + 3.0, close.y, close.height, "×", 13.0, TEXT_DIM);
    }
    let new_tab = new_tab_rect(width, tab_count);
    painter.text(
        new_tab.x + 6.0,
        new_tab.y,
        new_tab.height,
        "+",
        15.0,
        TEXT_DIM,
    );

    let active = state.tabs.active();
    let can_back = active.is_some_and(|tab| tab.can_go_back);
    let can_forward = active.is_some_and(|tab| tab.can_go_forward);
    for index in 0..3 {
        let rect = button_rect(index);
        painter.rect(rect, BG_BUTTON, 1.0);
    }
    painter.text(
        button_rect(0).x + 7.0,
        button_rect(0).y,
        button_rect(0).height,
        "‹",
        17.0,
        if can_back { TEXT } else { TEXT_DIM },
    );
    painter.text(
        button_rect(1).x + 7.0,
        button_rect(1).y,
        button_rect(1).height,
        "›",
        17.0,
        if can_forward { TEXT } else { TEXT_DIM },
    );
    painter.text(
        button_rect(2).x + 2.0,
        button_rect(2).y,
        button_rect(2).height,
        "⟳",
        15.0,
        TEXT,
    );

    let address = address_rect(width);
    painter.rect(
        address,
        if state.editing.is_some() {
            BG_ADDRESS_EDIT
        } else {
            BG_ADDRESS
        },
        1.0,
    );
    let (address_text, cursor) = match state.editing {
        Some((text, cursor)) => (text.to_owned(), Some(cursor)),
        None => (
            active.map_or_else(String::new, |tab| tab.display_url().to_owned()),
            None,
        ),
    };
    let address_inner_x = address.x + 8.0;
    let address_inner_width = (address.width - 16.0).max(0.0);
    if cursor.is_some() {
        let prefix_end = cursor.unwrap_or(0).min(address_text.len());
        let prefix = address_text.get(..prefix_end).unwrap_or("");
        let cursor_x = address_inner_x + painter.measure(prefix, 14.0);
        painter.rect(
            Rect {
                x: cursor_x.min(address.x + address.width - 4.0),
                y: address.y + 4.0,
                width: 1.5,
                height: address.height - 8.0,
            },
            ACCENT,
            1.0,
        );
        let visible = painter.elide(&address_text, 14.0, address_inner_width);
        painter.text(
            address_inner_x,
            address.y,
            address.height,
            &visible,
            14.0,
            TEXT,
        );
    } else {
        let visible = painter.elide(&address_text, 14.0, address_inner_width);
        painter.text(
            address_inner_x,
            address.y,
            address.height,
            &visible,
            14.0,
            if active.is_none() { TEXT_DIM } else { TEXT },
        );
    }

    if active.is_some_and(|tab| tab.loading) {
        painter.rect(
            Rect {
                x: 0.0,
                y: CHROME_HEIGHT - 2.0,
                width: (width * 0.35).max(24.0),
                height: 2.0,
            },
            ACCENT,
            1.0,
        );
    }

    let hint_rows = state.hints.len().min(MAX_HINTS);
    for index in 0..hint_rows {
        let Some(hit) = state.hints.get(index) else {
            break;
        };
        let selected = state.selected_hint == Some(index);
        let rect = Rect {
            x: address.x,
            y: CHROME_HEIGHT + index as f32 * HINT_HEIGHT,
            width: address.width,
            height: HINT_HEIGHT,
        };
        painter.rect(rect, if selected { BG_HINT_SELECTED } else { BG_HINT }, 1.0);
        let label = if hit.title.trim().is_empty() {
            hit.url.clone()
        } else {
            format!("{} — {}", hit.title, hit.url)
        };
        let visible = painter.elide(&label, 13.0, (rect.width - 16.0).max(0.0));
        painter.text(rect.x + 8.0, rect.y, rect.height, &visible, 13.0, TEXT);
    }

    painter.screen
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::font;

    #[test]
    fn editor_edits_on_char_boundaries_and_replaces_selection() {
        let mut editor = Editor::new("пример");
        editor.insert_char('!');
        assert_eq!(editor.text, "!");
        assert!(!editor.select_all);
        editor.insert_char('a');
        editor.backspace();
        assert_eq!(editor.text, "!");
        editor.left();
        editor.right();
        editor.insert_char('x');
        editor.home();
        editor.delete();
        assert_eq!(editor.text, "x");
        editor.insert_text("rust");
        assert_eq!(editor.text, "rustx");
        editor.end();
        editor.backspace();
        assert_eq!(editor.text, "rust");
    }

    #[test]
    fn layout_hit_testing_routes_chrome_and_page() {
        let mut tabs = Tabs::new();
        let first = tabs.open("about:blank");
        let second = tabs.open("https://example.com/");
        let width = 1000.0;
        let height = 700.0;
        let first_rect = tab_rect(width, 0, 2);
        let second_rect = tab_rect(width, 1, 2);
        assert_eq!(
            hit_test(width, height, &tabs, 0, first_rect.x + 10.0, 10.0),
            Hit::Tab(first)
        );
        assert_eq!(
            hit_test(width, height, &tabs, 0, second_rect.x + 10.0, 10.0),
            Hit::Tab(second)
        );
        assert_eq!(
            hit_test(
                width,
                height,
                &tabs,
                0,
                second_rect.x + second_rect.width - 8.0,
                10.0
            ),
            Hit::CloseTab(second)
        );
        assert_eq!(
            hit_test(
                width,
                height,
                &tabs,
                0,
                new_tab_rect(width, 2).x + 4.0,
                10.0
            ),
            Hit::NewTab
        );
        assert_eq!(hit_test(width, height, &tabs, 0, 12.0, 40.0), Hit::Back);
        assert_eq!(hit_test(width, height, &tabs, 0, 44.0, 40.0), Hit::Forward);
        assert_eq!(hit_test(width, height, &tabs, 0, 76.0, 40.0), Hit::Reload);
        assert_eq!(hit_test(width, height, &tabs, 0, 200.0, 40.0), Hit::Address);
        assert_eq!(
            hit_test(width, height, &tabs, 2, 200.0, CHROME_HEIGHT + 10.0),
            Hit::Hint(0)
        );
        assert_eq!(
            hit_test(width, height, &tabs, 2, 50.0, CHROME_HEIGHT + 10.0),
            Hit::Page
        );
        assert_eq!(
            hit_test(width, height, &tabs, 0, 200.0, CHROME_HEIGHT + 10.0),
            Hit::Page
        );
        assert_eq!(hit_test(width, height, &tabs, 0, -1.0, 10.0), Hit::None);
    }

    #[test]
    fn scene_contains_page_rect_solids_and_text_quads() {
        let atlas = font::synthetic();
        let mut tabs = Tabs::new();
        tabs.open("https://example.com/");
        let state = UiState {
            tabs: &tabs,
            editing: Some(("example", 3)),
            hints: &[],
            selected_hint: None,
        };
        let scene = build(1000.0, 700.0, &atlas, &state);
        let expected_top = 1.0 - 2.0 * CHROME_HEIGHT / 700.0;
        assert!((scene.page[3] - expected_top).abs() < 1e-5);
        assert_eq!(scene.page[0], -1.0);
        assert!(!scene.solids.is_empty());
        assert_eq!(scene.solids.len() % 6, 0);
        assert!(!scene.texts.is_empty());
        assert_eq!(scene.texts.len() % 6, 0);
        assert_eq!(page_logical_size(1000.0, 700.0), (1000.0, 636.0));
    }
}
