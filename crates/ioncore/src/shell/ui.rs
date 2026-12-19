//! Shell chrome layout, hit testing and the CPU vertex stream consumed by the
//! render worker's UI pipelines. Coordinates are logical window pixels; scene
//! vertices are emitted in normalized device coordinates.

use ioncore_render::compositor::UiScreen;
use ioncore_storage::{SearchHit, SiteRule};

use super::{
    font::{Atlas, NOMINAL_LOGICAL_PIXELS},
    tabs::Tabs,
};

pub const TAB_STRIP_HEIGHT: f32 = 28.0;
pub const TOOLBAR_HEIGHT: f32 = 36.0;
pub const CHROME_HEIGHT: f32 = TAB_STRIP_HEIGHT + TOOLBAR_HEIGHT;
pub const HINT_HEIGHT: f32 = 26.0;
pub const MAX_HINTS: usize = 6;
pub const TAB_GAP: f32 = 4.0;
const TAB_MIN_WIDTH: f32 = 90.0;
const TAB_MAX_WIDTH: f32 = 200.0;
const NEW_TAB_WIDTH: f32 = 28.0;
const ACTION_BUTTON_WIDTH: f32 = 30.0;
const ACTION_BUTTON_STEP: f32 = 34.0;
const ACTION_BUTTON_COUNT: usize = 4;
pub const PANEL_WIDTH: f32 = 520.0;
pub const PANEL_ROW_HEIGHT: f32 = 24.0;
pub const DOWNLOAD_PANEL_HEIGHT: f32 = 144.0;
pub const AI_PANEL_HEIGHT: f32 = 176.0;
pub const LIST_PANEL_HEIGHT: f32 = 336.0;
pub const FIND_BAR_HEIGHT: f32 = 32.0;
pub const CONTEXT_MENU_WIDTH: f32 = 248.0;
pub const CONTEXT_ITEM_HEIGHT: f32 = 22.0;
pub const BLOCKED_CHIP_WIDTH: f32 = 76.0;
const PANEL_HEADER_HEIGHT: f32 = 26.0;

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

pub fn audio_icon_rect(tab: Rect) -> Rect {
    Rect {
        x: tab.x + tab.width - 38.0,
        y: tab.y + 2.0,
        width: 16.0,
        height: tab.height - 4.0,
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

fn action_button_rect(window_width: f32, index: usize) -> Rect {
    let start = window_width - 8.0 - ACTION_BUTTON_COUNT as f32 * ACTION_BUTTON_STEP;
    Rect {
        x: start + index as f32 * ACTION_BUTTON_STEP + 2.0,
        y: TAB_STRIP_HEIGHT + 6.0,
        width: ACTION_BUTTON_WIDTH,
        height: 24.0,
    }
}

pub fn address_rect(window_width: f32) -> Rect {
    let right_start = window_width - 8.0 - ACTION_BUTTON_COUNT as f32 * ACTION_BUTTON_STEP;
    Rect {
        x: 108.0,
        y: TAB_STRIP_HEIGHT + 6.0,
        width: (right_start - 8.0 - 108.0).max(40.0),
        height: 24.0,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Panel {
    None,
    Downloads,
    Ai,
    PageAi,
    Settings,
    History,
    Bookmarks,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadStatus {
    pub id: u64,
    pub path: String,
    pub state: u8,
    pub total: u64,
    pub received: u64,
}

/// View data for a site permission banner rendered over the page area.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionBanner {
    pub kind: i32,
    pub origin: String,
    pub permissions: u32,
}

/// View data for a JavaScript dialog banner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialogBanner {
    pub kind: i32,
    pub origin: String,
    pub message: String,
    pub text: String,
}

/// Fixed-width chip right of the address bar showing the blocked-request
/// counter (and filter state) for the active tab.
pub fn blocked_chip_rect(window_width: f32) -> Rect {
    let address = address_rect(window_width);
    Rect {
        x: address.x + address.width + 4.0,
        y: TAB_STRIP_HEIGHT + 10.0,
        width: BLOCKED_CHIP_WIDTH,
        height: 16.0,
    }
}

/// Chip right of the tracker chip to clear cookies and cache of the site.
pub fn clear_site_chip_rect(window_width: f32) -> Rect {
    let chip = blocked_chip_rect(window_width);
    Rect {
        x: chip.x + chip.width + 4.0,
        y: chip.y,
        width: 70.0,
        height: chip.height,
    }
}

pub fn context_menu_rect(
    window_width: f32,
    window_height: f32,
    x: f32,
    y: f32,
    count: usize,
) -> Rect {
    let height = (count as f32 * CONTEXT_ITEM_HEIGHT + 8.0).max(CONTEXT_ITEM_HEIGHT);
    let width = CONTEXT_MENU_WIDTH;
    let x = x.clamp(4.0, (window_width - width - 4.0).max(4.0));
    let y = y.clamp(4.0, (window_height - height - 4.0).max(4.0));
    Rect {
        x,
        y,
        width,
        height,
    }
}

pub fn find_bar_rect(window_width: f32) -> Rect {
    let width = 420.0f32.min((window_width - 24.0).max(240.0));
    Rect {
        x: window_width - width - 12.0,
        y: CHROME_HEIGHT,
        width,
        height: FIND_BAR_HEIGHT,
    }
}

fn find_close_rect(bar: Rect) -> Rect {
    Rect {
        x: bar.x + bar.width - 22.0,
        y: bar.y + 4.0,
        width: 18.0,
        height: bar.height - 8.0,
    }
}

pub const BANNER_HEIGHT: f32 = 44.0;
pub const BANNER_BUTTON_WIDTH: f32 = 64.0;
pub const BANNER_BUTTON_HEIGHT: f32 = 24.0;

fn banner_button_rects(banner: Rect) -> (Rect, Rect) {
    let y = banner.y + (banner.height - BANNER_BUTTON_HEIGHT) / 2.0;
    let accept = Rect {
        x: banner.x + banner.width - BANNER_BUTTON_WIDTH - 8.0,
        y,
        width: BANNER_BUTTON_WIDTH,
        height: BANNER_BUTTON_HEIGHT,
    };
    let deny = Rect {
        x: accept.x - BANNER_BUTTON_WIDTH - 8.0,
        y,
        width: BANNER_BUTTON_WIDTH,
        height: BANNER_BUTTON_HEIGHT,
    };
    (accept, deny)
}

pub(crate) fn permission_label(permissions: u32) -> String {
    const NAMES: &[(u32, &str)] = &[
        (1 << 2, "camera"),
        (1 << 12, "microphone"),
        (1 << 8, "location"),
        (1 << 15, "notifications"),
        (1 << 4, "clipboard"),
        (1 << 17, "pointer lock"),
        (1 << 16, "keyboard lock"),
    ];
    let mut names = Vec::new();
    for (bit, name) in NAMES {
        if permissions & bit != 0 {
            names.push(*name);
        }
    }
    if names.is_empty() {
        format!("access ({permissions:#x})")
    } else {
        names.join(", ")
    }
}

fn permission_rect(window_width: f32) -> Rect {
    Rect {
        x: 12.0,
        y: CHROME_HEIGHT + 8.0,
        width: (window_width - 24.0).min(520.0),
        height: BANNER_HEIGHT,
    }
}

pub fn dialog_rect(window_width: f32, window_height: f32) -> Rect {
    let height = 132.0;
    Rect {
        x: ((window_width - 440.0) / 2.0).max(12.0),
        y: CHROME_HEIGHT + ((window_height - CHROME_HEIGHT - height) / 2.0).max(12.0),
        width: (440.0f32).min((window_width - 24.0).max(240.0)),
        height,
    }
}

/// Hit-tests the permission banner and dialog overlays. Checked before the
/// chrome hit test so buttons take precedence over the page underneath.
/// Overlay surfaces stacked above the page in z-order.
#[derive(Debug, Clone, Copy, Default)]
pub struct Overlays {
    pub permission: bool,
    pub dialog: bool,
    pub find: bool,
    pub context: Option<(f32, f32, usize)>,
    pub crash_banner: bool,
}

/// Crash recovery banner geometry.
fn crash_banner_rect(window_width: f32) -> Rect {
    let width = 420.0f32.min((window_width - 32.0).max(280.0));
    Rect {
        x: (window_width - width) / 2.0,
        y: CHROME_HEIGHT + 8.0,
        width,
        height: 44.0,
    }
}

fn crash_yes_rect(banner: Rect) -> Rect {
    Rect {
        x: banner.x + banner.width - 168.0,
        y: banner.y + 10.0,
        width: 76.0,
        height: 24.0,
    }
}

fn crash_no_rect(banner: Rect) -> Rect {
    Rect {
        x: banner.x + banner.width - 86.0,
        y: banner.y + 10.0,
        width: 76.0,
        height: 24.0,
    }
}

/// Live engine diagnostics shown by the Ctrl+Shift+M overlay.
#[derive(Debug, Clone, Copy)]
pub struct DiagView {
    pub fps: f64,
    pub frame_ms: f64,
    pub cpu_paint: bool,
    pub completed: u64,
    pub unused: u64,
    pub quarantined: u64,
    pub doh_queries: u64,
    pub doh_answers: u64,
    pub doh_failures: u64,
    pub blocked: u32,
}

impl DiagView {
    fn lines(&self) -> [String; 6] {
        [
            format!(
                "fps {:.1}  frame {:.1} ms{}",
                self.fps,
                self.frame_ms,
                if self.cpu_paint { "  CPU paint" } else { "" }
            ),
            format!(
                "leases ok {} unused {} quarantine {}",
                self.completed, self.unused, self.quarantined
            ),
            format!(
                "DoH queries {} ok {} fail {}",
                self.doh_queries, self.doh_answers, self.doh_failures
            ),
            format!("tracker requests blocked {}", self.blocked),
            String::new(),
            String::new(),
        ]
    }
}

/// Settings panel geometry and hit-test.
fn settings_rect(window_width: f32) -> Rect {
    let width = 320.0f32.min((window_width - 16.0).max(240.0));
    Rect {
        x: 8.0,
        y: CHROME_HEIGHT + 4.0,
        width,
        height: 236.0,
    }
}

fn settings_row_rect(panel: Rect, index: usize) -> Rect {
    Rect {
        x: panel.x + 8.0,
        y: panel.y + PANEL_HEADER_HEIGHT + 6.0 + index as f32 * 26.0,
        width: panel.width - 16.0,
        height: 22.0,
    }
}

/// Hit-test for the settings panel rows.
pub fn settings_hit_test(window_width: f32, x: f32, y: f32) -> Option<Hit> {
    let panel = settings_rect(window_width);
    if !panel.contains(x, y) {
        return None;
    }
    if panel_close_rect(panel).contains(x, y) {
        return Some(Hit::PanelClose);
    }
    for index in 0..7usize {
        if settings_row_rect(panel, index).contains(x, y) {
            return Some(match index {
                0 => Hit::SettingsSearch,
                1 => Hit::SettingsAi(0),
                2 => Hit::SettingsAi(1),
                3 => Hit::SettingsAi(2),
                4 => Hit::SettingsBookmarks,
                5 => Hit::SettingsDownloads,
                _ => Hit::SettingsDiag,
            });
        }
    }
    Some(Hit::None)
}

/// Hit-test for the crash recovery banner.
fn crash_hit_test(window_width: f32, x: f32, y: f32) -> Option<Hit> {
    let banner = crash_banner_rect(window_width);
    if !banner.contains(x, y) {
        return None;
    }
    if crash_yes_rect(banner).contains(x, y) {
        return Some(Hit::RestoreSession);
    }
    if crash_no_rect(banner).contains(x, y) {
        return Some(Hit::DismissRestore);
    }
    Some(Hit::None)
}

pub fn overlay_hit_test(
    window_width: f32,
    window_height: f32,
    overlays: Overlays,
    x: f32,
    y: f32,
) -> Option<Hit> {
    let Overlays {
        permission: has_permission,
        dialog: has_dialog,
        find: has_find,
        context: has_context,
        crash_banner: has_crash,
    } = overlays;
    if has_crash && let Some(hit) = crash_hit_test(window_width, x, y) {
        return Some(hit);
    }
    if let Some((menu_x, menu_y, count)) = has_context {
        let menu = context_menu_rect(window_width, window_height, menu_x, menu_y, count);
        if menu.contains(x, y) {
            let index = ((y - menu.y - 4.0) / CONTEXT_ITEM_HEIGHT).max(0.0) as usize;
            if index < count {
                return Some(Hit::ContextItem(index));
            }
            return Some(Hit::None);
        }
        // Any click outside the menu dismisses it; the caller still receives
        // the underlying chrome hit.
    }
    if has_find {
        let bar = find_bar_rect(window_width);
        if bar.contains(x, y) {
            if find_close_rect(bar).contains(x, y) {
                return Some(Hit::FindClose);
            }
            return Some(Hit::None);
        }
    }
    if has_dialog {
        let dialog = dialog_rect(window_width, window_height);
        let (accept, cancel) = banner_button_rects(dialog);
        if accept.contains(x, y) {
            return Some(Hit::DialogAccept);
        }
        if cancel.contains(x, y) {
            return Some(Hit::DialogCancel);
        }
    }
    if has_permission {
        let permission = permission_rect(window_width);
        let (accept, deny) = banner_button_rects(permission);
        if accept.contains(x, y) {
            return Some(Hit::PermissionAccept);
        }
        if deny.contains(x, y) {
            return Some(Hit::PermissionDeny);
        }
    }
    None
}

/// Width of the right-docked page AI panel.
pub const PAGE_AI_WIDTH: f32 = 380.0;

/// Right-docked side panel for page-context AI requests.
fn page_ai_rect(window_width: f32, window_height: f32) -> Rect {
    let height = (window_height - CHROME_HEIGHT - 12.0).max(160.0);
    let width = PAGE_AI_WIDTH.min((window_width - 16.0).max(240.0));
    Rect {
        x: window_width - width - 8.0,
        y: CHROME_HEIGHT + 4.0,
        width,
        height,
    }
}

fn page_ai_mode_rect(panel: Rect, index: usize) -> Rect {
    Rect {
        x: panel.x + 8.0 + index as f32 * 96.0,
        y: panel.y + PANEL_HEADER_HEIGHT + 4.0,
        width: 88.0,
        height: 20.0,
    }
}

fn page_ai_input_rect(panel: Rect) -> Rect {
    Rect {
        x: panel.x + 8.0,
        y: panel.y + panel.height - 60.0,
        width: panel.width - 16.0,
        height: 24.0,
    }
}

fn page_ai_submit_rect(panel: Rect) -> Rect {
    Rect {
        x: panel.x + 8.0,
        y: panel.y + panel.height - 30.0,
        width: 110.0,
        height: 22.0,
    }
}

/// Hit-test for the right-docked page AI panel.
pub fn page_ai_hit_test(window_width: f32, window_height: f32, x: f32, y: f32) -> Option<Hit> {
    let panel = page_ai_rect(window_width, window_height);
    if !panel.contains(x, y) {
        return None;
    }
    if panel_close_rect(panel).contains(x, y) {
        return Some(Hit::PanelClose);
    }
    for index in 0..3u8 {
        if page_ai_mode_rect(panel, index as usize).contains(x, y) {
            return Some(Hit::PageAiMode(index));
        }
    }
    if page_ai_input_rect(panel).contains(x, y) {
        return Some(Hit::PageAiPrompt);
    }
    if page_ai_submit_rect(panel).contains(x, y) {
        return Some(Hit::PageAiSubmit);
    }
    Some(Hit::None)
}

fn panel_rect(window_width: f32, panel: Panel) -> Option<Rect> {
    let (height, width) = match panel {
        Panel::None => return None,
        Panel::Downloads => (DOWNLOAD_PANEL_HEIGHT, PANEL_WIDTH),
        Panel::Ai => (AI_PANEL_HEIGHT, PANEL_WIDTH),
        Panel::PageAi | Panel::Settings => return None,
        Panel::History | Panel::Bookmarks => (LIST_PANEL_HEIGHT, PANEL_WIDTH.max(560.0)),
    };
    let width = width.min((window_width - 16.0).max(240.0));
    Some(Rect {
        x: 8.0,
        y: CHROME_HEIGHT + 4.0,
        width,
        height,
    })
}

fn panel_close_rect(panel: Rect) -> Rect {
    Rect {
        x: panel.x + panel.width - 24.0,
        y: panel.y + 2.0,
        width: 20.0,
        height: PANEL_HEADER_HEIGHT - 4.0,
    }
}

pub fn ai_input_rect(window_width: f32) -> Rect {
    let Some(panel) = panel_rect(window_width, Panel::Ai) else {
        return Rect {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
        };
    };
    Rect {
        x: panel.x + 8.0,
        y: panel.y + 76.0,
        width: panel.width - 16.0,
        height: 24.0,
    }
}

fn ai_button_rect(window_width: f32, index: usize) -> Rect {
    let Some(panel) = panel_rect(window_width, Panel::Ai) else {
        return Rect {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
        };
    };
    let widths = [90.0, 90.0, 78.0];
    let mut x = panel.x + 8.0;
    for (position, width) in widths.iter().enumerate() {
        if position == index {
            return Rect {
                x,
                y: panel.y + 108.0,
                width: *width,
                height: 26.0,
            };
        }
        x += width + 8.0;
    }
    Rect {
        x: 0.0,
        y: 0.0,
        width: 0.0,
        height: 0.0,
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
    Downloads,
    AiPanel,
    ClearData,
    PanelClose,
    AiPrompt,
    AiGenerate,
    PageAiPrompt,
    PageAiMode(u8),
    PageAiSubmit,
    ClearSite,
    RuleToggle,
    RuleDelete,
    PermissionAccept,
    PermissionDeny,
    DialogAccept,
    DialogCancel,
    FindClose,
    MuteTab(u64),
    ToggleFilter,
    ContextItem(usize),
    HistoryRow(usize),
    BookmarkRow(usize),
    BookmarkExport,
    BookmarkImport,
    RestoreSession,
    DismissRestore,
    SettingsOpen,
    SettingsSearch,
    SettingsAi(u8),
    SettingsBookmarks,
    SettingsDownloads,
    SettingsDiag,
    SettingsClearData,
    SettingsFullscreen,
    DownloadOpen(usize),
}

pub fn hit_test(
    window_width: f32,
    window_height: f32,
    tabs: &Tabs,
    visible_hints: usize,
    fullscreen: bool,
    x: f32,
    y: f32,
) -> Hit {
    if x < 0.0 || y < 0.0 || x > window_width || y > window_height {
        return Hit::None;
    }
    if fullscreen {
        return Hit::Page;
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
                if (tab.audio || tab.muted) && audio_icon_rect(rect).contains(x, y) {
                    return Hit::MuteTab(tab.id);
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
        for index in 0..ACTION_BUTTON_COUNT {
            if action_button_rect(window_width, index).contains(x, y) {
                return match index {
                    0 => Hit::Downloads,
                    1 => Hit::AiPanel,
                    2 => Hit::ClearData,
                    _ => Hit::SettingsOpen,
                };
            }
        }
        if address.contains(x, y) {
            return Hit::Address;
        }
        if blocked_chip_rect(window_width).contains(x, y) {
            return Hit::ToggleFilter;
        }
        if clear_site_chip_rect(window_width).contains(x, y) {
            return Hit::ClearSite;
        }
        return Hit::None;
    }
    Hit::Page
}

pub fn panel_hit_test(window_width: f32, panel: Panel, x: f32, y: f32) -> Option<Hit> {
    let rect = panel_rect(window_width, panel)?;
    if !rect.contains(x, y) {
        return None;
    }
    if panel_close_rect(rect).contains(x, y) {
        return Some(Hit::PanelClose);
    }
    if panel == Panel::Bookmarks && y < rect.y + PANEL_HEADER_HEIGHT {
        for (index, width) in [(0usize, 74.0f32), (1, 74.0)] {
            let button = Rect {
                x: rect.x + rect.width - 130.0 + index as f32 * 78.0,
                y: rect.y + 2.0,
                width,
                height: PANEL_HEADER_HEIGHT - 4.0,
            };
            if button.contains(x, y) {
                return Some(if index == 0 {
                    Hit::BookmarkExport
                } else {
                    Hit::BookmarkImport
                });
            }
        }
    }
    let header_bottom = rect.y + PANEL_HEADER_HEIGHT;
    let rows = match panel {
        Panel::Downloads => 4,
        Panel::History | Panel::Bookmarks => {
            ((LIST_PANEL_HEIGHT - PANEL_HEADER_HEIGHT - 8.0) / PANEL_ROW_HEIGHT) as usize
        }
        Panel::Ai | Panel::PageAi | Panel::Settings | Panel::None => 0,
    };
    if y >= header_bottom && y < header_bottom + rows as f32 * PANEL_ROW_HEIGHT {
        let index = ((y - header_bottom) / PANEL_ROW_HEIGHT) as usize;
        return match panel {
            Panel::Downloads => Some(Hit::DownloadOpen(index)),
            Panel::History => Some(Hit::HistoryRow(index)),
            Panel::Bookmarks => Some(Hit::BookmarkRow(index)),
            _ => Some(Hit::None),
        };
    }
    match panel {
        Panel::None
        | Panel::Downloads
        | Panel::History
        | Panel::Bookmarks
        | Panel::PageAi
        | Panel::Settings => Some(Hit::None),
        Panel::Ai => {
            if ai_input_rect(window_width).contains(x, y) {
                return Some(Hit::AiPrompt);
            }
            if ai_button_rect(window_width, 0).contains(x, y) {
                return Some(Hit::AiGenerate);
            }
            if ai_button_rect(window_width, 1).contains(x, y) {
                return Some(Hit::RuleToggle);
            }
            if ai_button_rect(window_width, 2).contains(x, y) {
                return Some(Hit::RuleDelete);
            }
            Some(Hit::None)
        }
    }
}

pub fn page_logical_size(window_width: f32, window_height: f32, fullscreen: bool) -> (f32, f32) {
    let height = if fullscreen {
        window_height
    } else {
        window_height - CHROME_HEIGHT
    };
    (window_width.max(1.0).round(), height.max(1.0).round())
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

    pub fn copy(&self) -> Option<String> {
        self.select_all.then(|| self.text.clone())
    }

    pub fn cut(&mut self) -> Option<String> {
        if !self.select_all {
            return None;
        }
        self.select_all = false;
        self.cursor = 0;
        Some(std::mem::take(&mut self.text))
    }

    pub fn select_all(&mut self) {
        self.select_all = true;
        self.cursor = self.text.len();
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
    pub panel: Panel,
    pub downloads: &'a [DownloadStatus],
    pub active_rule: Option<&'a SiteRule>,
    pub host: Option<&'a str>,
    pub ai_editing: Option<(&'a str, usize)>,
    pub ai_pending: bool,
    pub private: bool,
    pub status: Option<&'a str>,
    pub permission: Option<(String, PermissionBanner)>,
    pub dialog: Option<(u64, DialogBanner)>,
    pub find: Option<(&'a str, u32, u32)>,
    pub zoom_percent: Option<u32>,
    pub history: &'a [SearchHit],
    pub bookmarks: &'a [SearchHit],
    pub blocked: Option<(u32, bool)>,
    pub context: Option<Vec<String>>,
    pub context_pos: (f32, f32),
    pub fullscreen: bool,
    pub page_ai: Option<PageAiView<'a>>,
    pub hover_url: Option<&'a str>,
    pub crash_banner: bool,
    pub diag: Option<DiagView>,
    pub search_engine: &'a str,
    pub ai_status: &'a [Option<String>; 3],
    pub settings_editing: Option<(&'a str, &'a str, usize)>,
}

/// View model for the right-docked page AI panel.
pub struct PageAiView<'a> {
    pub mode: u8,
    pub editing: Option<(&'a str, usize)>,
    pub pending: bool,
    pub answer: &'a str,
    pub has_text: bool,
    pub private: bool,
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
    let page_top = if state.fullscreen {
        1.0
    } else {
        (1.0 - 2.0 * CHROME_HEIGHT / height).clamp(-1.0, 1.0)
    };
    painter.screen.page = [-1.0, -1.0, 1.0, page_top];

    if !state.fullscreen {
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
            if tab.audio || tab.muted {
                let icon = audio_icon_rect(rect);
                painter.text(
                    icon.x + 3.0,
                    icon.y,
                    icon.height,
                    if tab.muted { "x" } else { "a" },
                    12.0,
                    if tab.muted { TEXT_DIM } else { TEXT },
                );
            }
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
        } else if address_text.is_empty() {
            painter.text(
                address_inner_x,
                address.y,
                address.height,
                "Search or enter address",
                14.0,
                TEXT_DIM,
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

        for (index, label) in ["Files", "AI", "Data", "Menu"].iter().enumerate() {
            let rect = action_button_rect(width, index);
            let active_panel = matches!(
                (index, state.panel),
                (0, Panel::Downloads) | (1, Panel::Ai) | (3, Panel::Settings)
            );
            painter.rect(
                rect,
                if active_panel {
                    BG_HINT_SELECTED
                } else {
                    BG_BUTTON
                },
                1.0,
            );
            let size = 11.0;
            let label_width = painter.measure(label, size);
            let text_x = rect.x + ((rect.width - label_width) * 0.5).max(2.0);
            painter.text(text_x, rect.y, rect.height, label, size, TEXT);
        }
        if let Some(percent) = state.zoom_percent {
            let label = format!("{percent}%");
            let label_width = painter.measure(&label, 11.0);
            let rect = Rect {
                x: address.x + address.width + 4.0,
                y: TAB_STRIP_HEIGHT + 10.0,
                width: label_width + 8.0,
                height: 16.0,
            };
            painter.rect(rect, BG_ADDRESS, 1.0);
            painter.text(rect.x + 4.0, rect.y, rect.height, &label, 11.0, TEXT_DIM);
        }

        if let Some(status) = state.status {
            let max_width = (width - 220.0).clamp(80.0, 280.0);
            let visible = painter.elide(status, 12.0, max_width);
            let text_width = painter.measure(&visible, 12.0);
            let x = (width - 8.0 - text_width).max(8.0);
            painter.text(x, 0.0, TAB_STRIP_HEIGHT, &visible, 12.0, TEXT_DIM);
        }

        if let Some((count, allowed)) = state.blocked {
            let chip = blocked_chip_rect(width);
            painter.rect(chip, BG_ADDRESS, 1.0);
            let label = if allowed {
                String::from("off")
            } else if count == 0 {
                String::from("blocked 0")
            } else {
                format!("blocked {count}")
            };
            painter.text(chip.x + 6.0, chip.y, chip.height, &label, 11.0, TEXT_DIM);
            let clear = clear_site_chip_rect(width);
            painter.rect(clear, BG_ADDRESS, 1.0);
            painter.text(
                clear.x + 6.0,
                clear.y,
                clear.height,
                "clear",
                11.0,
                TEXT_DIM,
            );
        }
        if state.panel == Panel::Settings {
            let panel = settings_rect(width);
            painter.rect(panel, BG_HINT_SELECTED, 0.94);
            painter.text(
                panel.x + 8.0,
                panel.y,
                PANEL_HEADER_HEIGHT,
                "Settings",
                13.0,
                TEXT,
            );
            let close = panel_close_rect(panel);
            painter.text(
                close.x + 4.0,
                close.y,
                close.height,
                "\u{00d7}",
                13.0,
                TEXT_DIM,
            );
            let rows = [
                format!("Search engine: {}", state.search_engine),
                format!(
                    "AI endpoint: {}",
                    state.ai_status[0].as_deref().unwrap_or("not set")
                ),
                format!(
                    "AI model: {}",
                    state.ai_status[1].as_deref().unwrap_or("not set")
                ),
                format!(
                    "AI key: {}",
                    if state.ai_status[2].is_some() {
                        "set"
                    } else {
                        "not set"
                    }
                ),
                String::from("Open bookmarks (Ctrl+Shift+O)"),
                String::from("Open downloads (Ctrl+J)"),
                String::from("Engine diagnostics (Ctrl+Shift+M)"),
            ];
            for (index, label) in rows.iter().enumerate() {
                let rect = settings_row_rect(panel, index);
                painter.rect(rect, BG_ADDRESS, 1.0);
                let visible = painter.elide(label, 12.0, (rect.width - 12.0).max(0.0));
                painter.text(rect.x + 6.0, rect.y, rect.height, &visible, 12.0, TEXT);
            }
            if let Some((field, text, cursor)) = state.settings_editing {
                let input = Rect {
                    x: panel.x + 8.0,
                    y: panel.y + panel.height - 30.0,
                    width: panel.width - 16.0,
                    height: 22.0,
                };
                painter.rect(input, BG_ADDRESS_EDIT, 1.0);
                painter.text(input.x + 6.0, input.y - 16.0, 14.0, field, 11.0, TEXT_DIM);
                let prefix = text.get(..cursor.min(text.len())).unwrap_or("");
                let cursor_x = input.x + 6.0 + painter.measure(prefix, 12.0);
                painter.rect(
                    Rect {
                        x: cursor_x.min(input.x + input.width - 4.0),
                        y: input.y + 3.0,
                        width: 1.5,
                        height: input.height - 6.0,
                    },
                    ACCENT,
                    1.0,
                );
                let visible = painter.elide(text, 12.0, (input.width - 12.0).max(0.0));
                painter.text(input.x + 6.0, input.y, input.height, &visible, 12.0, TEXT);
            }
        }
        if state.crash_banner {
            let banner = crash_banner_rect(width);
            painter.rect(banner, BG_HINT_SELECTED, 0.96);
            painter.text(
                banner.x + 10.0,
                banner.y,
                20.0,
                "Previous session was not closed",
                12.0,
                TEXT,
            );
            painter.text(
                banner.x + 10.0,
                banner.y + 20.0,
                20.0,
                "Restore last session?",
                12.0,
                TEXT_DIM,
            );
            for (rect, label, hit_value) in [
                (crash_yes_rect(banner), "Restore", ACCENT),
                (crash_no_rect(banner), "Dismiss", BG_ADDRESS),
            ] {
                painter.rect(rect, hit_value, 1.0);
                painter.text(rect.x + 8.0, rect.y, rect.height, label, 12.0, TEXT);
            }
        }
        if let Some(url) = state.hover_url
            && !url.is_empty()
        {
            let plaque_width = (painter.measure(url, 12.0) + 16.0).min(width - 16.0);
            let plaque = Rect {
                x: 8.0,
                y: height - 28.0,
                width: plaque_width,
                height: 22.0,
            };
            painter.rect(plaque, BG_ADDRESS, 0.9);
            let visible = painter.elide(url, 12.0, (plaque.width - 12.0).max(0.0));
            painter.text(
                plaque.x + 6.0,
                plaque.y,
                plaque.height,
                &visible,
                12.0,
                TEXT_DIM,
            );
        }
        if let Some(diag) = state.diag {
            let panel = Rect {
                x: width - 300.0,
                y: height - 120.0,
                width: 292.0,
                height: 112.0,
            };
            painter.rect(panel, BG_HINT_SELECTED, 0.94);
            painter.text(
                panel.x + 8.0,
                panel.y,
                18.0,
                "Engine diagnostics",
                12.0,
                TEXT,
            );
            for (index, line) in diag.lines().iter().take(4).enumerate() {
                painter.text(
                    panel.x + 8.0,
                    panel.y + 20.0 + index as f32 * 20.0,
                    18.0,
                    line,
                    11.0,
                    TEXT_DIM,
                );
            }
        }
        if state.panel == Panel::PageAi
            && let Some(view) = state.page_ai.as_ref()
        {
            let panel = page_ai_rect(width, height);
            painter.rect(panel, BG_HINT_SELECTED, 0.92);
            painter.text(
                panel.x + 8.0,
                panel.y,
                PANEL_HEADER_HEIGHT,
                "AI page",
                13.0,
                TEXT,
            );
            let close = panel_close_rect(panel);
            painter.text(
                close.x + 4.0,
                close.y,
                close.height,
                "\u{00d7}",
                13.0,
                TEXT_DIM,
            );
            for (index, label) in ["Summarize", "Translate", "Ask"].iter().enumerate() {
                let rect = page_ai_mode_rect(panel, index);
                painter.rect(
                    rect,
                    if view.mode == index as u8 {
                        ACCENT
                    } else {
                        BG_ADDRESS
                    },
                    1.0,
                );
                painter.text(rect.x + 6.0, rect.y, rect.height, label, 11.0, TEXT);
            }
            let state_line = if view.private {
                "AI settings are not saved in private mode".to_owned()
            } else if view.pending {
                "Thinking...".to_owned()
            } else if !view.has_text {
                "Loading page text...".to_owned()
            } else {
                String::new()
            };
            if !state_line.is_empty() {
                painter.text(
                    panel.x + 8.0,
                    panel.y + PANEL_HEADER_HEIGHT + 28.0,
                    20.0,
                    &painter.elide(&state_line, 12.0, panel.width - 16.0),
                    12.0,
                    TEXT_DIM,
                );
            }
            let answer_bottom = panel.y + panel.height - 68.0;
            let mut line_y = panel.y + PANEL_HEADER_HEIGHT + 52.0;
            for word in view.answer.split_whitespace() {
                if line_y >= answer_bottom {
                    break;
                }
                let line = painter.elide(word, 12.0, panel.width - 16.0);
                painter.text(panel.x + 8.0, line_y, 16.0, &line, 12.0, TEXT);
                line_y += 16.0;
            }
            let input = page_ai_input_rect(panel);
            painter.rect(input, BG_ADDRESS_EDIT, 1.0);
            let (question, cursor) = match view.editing {
                Some((text, cursor)) => (text.to_owned(), Some(cursor)),
                None => (String::new(), None),
            };
            if let Some(cursor) = cursor {
                let prefix = question.get(..cursor.min(question.len())).unwrap_or("");
                let cursor_x = input.x + 8.0 + painter.measure(prefix, 13.0);
                painter.rect(
                    Rect {
                        x: cursor_x.min(input.x + input.width - 4.0),
                        y: input.y + 4.0,
                        width: 1.5,
                        height: input.height - 8.0,
                    },
                    ACCENT,
                    1.0,
                );
            }
            let visible = painter.elide(&question, 13.0, (input.width - 16.0).max(0.0));
            painter.text(input.x + 8.0, input.y, input.height, &visible, 13.0, TEXT);
            let submit = page_ai_submit_rect(panel);
            painter.rect(submit, BG_ADDRESS, 1.0);
            painter.text(submit.x + 6.0, submit.y, submit.height, "Run", 12.0, TEXT);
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

        if let Some(panel) = panel_rect(width, state.panel) {
            painter.rect(panel, BG_HINT_SELECTED, 0.82);
            let title = match state.panel {
                Panel::Downloads => "Downloads",
                Panel::Ai => "AI site rule",
                Panel::PageAi => "AI page",
                Panel::Settings => "Settings",
                Panel::History => "History",
                Panel::Bookmarks => "Bookmarks",
                Panel::None => "",
            };
            painter.text(
                panel.x + 8.0,
                panel.y,
                PANEL_HEADER_HEIGHT,
                title,
                13.0,
                TEXT,
            );
            let close = panel_close_rect(panel);
            painter.text(close.x + 4.0, close.y, close.height, "×", 13.0, TEXT_DIM);
            if state.panel == Panel::Bookmarks {
                for (index, label) in ["Export", "Import"].iter().enumerate() {
                    let button = Rect {
                        x: panel.x + panel.width - 130.0 + index as f32 * 78.0,
                        y: panel.y + 2.0,
                        width: 74.0,
                        height: PANEL_HEADER_HEIGHT - 4.0,
                    };
                    painter.rect(button, BG_ADDRESS, 1.0);
                    painter.text(button.x + 10.0, button.y, button.height, label, 11.0, TEXT);
                }
            }
            match state.panel {
                Panel::Downloads => {
                    if state.downloads.is_empty() {
                        painter.text(
                            panel.x + 8.0,
                            panel.y + PANEL_HEADER_HEIGHT,
                            PANEL_ROW_HEIGHT,
                            "No downloads yet",
                            12.0,
                            TEXT_DIM,
                        );
                    }
                    for (index, download) in state.downloads.iter().rev().take(4).enumerate() {
                        let row_y = panel.y + PANEL_HEADER_HEIGHT + index as f32 * PANEL_ROW_HEIGHT;
                        let name = std::path::Path::new(&download.path)
                            .file_name()
                            .and_then(|value| value.to_str())
                            .unwrap_or(&download.path);
                        let state_text = match download.state {
                            0 => {
                                if download.total > 0 {
                                    format!("{name}  {} / {} B", download.received, download.total)
                                } else {
                                    format!("{name}  {} B", download.received)
                                }
                            }
                            1 => format!("{name}  complete"),
                            _ => format!("{name}  failed"),
                        };
                        let visible =
                            painter.elide(&state_text, 12.0, (panel.width - 24.0).max(0.0));
                        painter.text(panel.x + 8.0, row_y, PANEL_ROW_HEIGHT, &visible, 12.0, TEXT);
                    }
                }
                Panel::History | Panel::Bookmarks => {
                    let rows = match state.panel {
                        Panel::History => state.history,
                        _ => state.bookmarks,
                    };
                    if rows.is_empty() {
                        painter.text(
                            panel.x + 8.0,
                            panel.y + PANEL_HEADER_HEIGHT,
                            PANEL_ROW_HEIGHT,
                            "Nothing here yet",
                            12.0,
                            TEXT_DIM,
                        );
                    }
                    let capacity = ((LIST_PANEL_HEIGHT - PANEL_HEADER_HEIGHT - 8.0)
                        / PANEL_ROW_HEIGHT) as usize;
                    for (index, row) in rows.iter().take(capacity).enumerate() {
                        let row_y = panel.y + PANEL_HEADER_HEIGHT + index as f32 * PANEL_ROW_HEIGHT;
                        if index % 2 == 1 {
                            painter.rect(
                                Rect {
                                    x: panel.x + 4.0,
                                    y: row_y,
                                    width: panel.width - 8.0,
                                    height: PANEL_ROW_HEIGHT,
                                },
                                BG_ADDRESS,
                                1.0,
                            );
                        }
                        let label = if row.title.trim().is_empty() {
                            row.url.clone()
                        } else {
                            format!("{} — {}", row.title, row.url)
                        };
                        let visible = painter.elide(&label, 12.0, (panel.width - 24.0).max(0.0));
                        painter.text(panel.x + 8.0, row_y, PANEL_ROW_HEIGHT, &visible, 12.0, TEXT);
                    }
                }
                Panel::Ai => {
                    let host_text = match state.host {
                        Some(host) if !host.is_empty() => format!("Host: {host}"),
                        _ => "Host: none".to_owned(),
                    };
                    painter.text(
                        panel.x + 8.0,
                        panel.y + 28.0,
                        20.0,
                        &host_text,
                        12.0,
                        TEXT_DIM,
                    );
                    let rule_text = if state.private {
                        "Rules are disabled in private mode".to_owned()
                    } else if state.ai_pending {
                        "Generating rule...".to_owned()
                    } else {
                        match state.active_rule {
                            Some(rule) if rule.enabled => "Rule enabled".to_owned(),
                            Some(_) => "Rule disabled".to_owned(),
                            None => "No rule for this host".to_owned(),
                        }
                    };
                    painter.text(
                        panel.x + 8.0,
                        panel.y + 48.0,
                        20.0,
                        &rule_text,
                        12.0,
                        TEXT_DIM,
                    );
                    let input = ai_input_rect(width);
                    painter.rect(input, BG_ADDRESS_EDIT, 1.0);
                    let (prompt_text, cursor) = match state.ai_editing {
                        Some((text, cursor)) => (text.to_owned(), Some(cursor)),
                        None => (String::new(), None),
                    };
                    let inner_x = input.x + 8.0;
                    let inner_width = (input.width - 16.0).max(0.0);
                    if let Some(cursor) = cursor {
                        let prefix = prompt_text
                            .get(..cursor.min(prompt_text.len()))
                            .unwrap_or("");
                        let cursor_x = inner_x + painter.measure(prefix, 13.0);
                        painter.rect(
                            Rect {
                                x: cursor_x.min(input.x + input.width - 4.0),
                                y: input.y + 4.0,
                                width: 1.5,
                                height: input.height - 8.0,
                            },
                            ACCENT,
                            1.0,
                        );
                        let visible = painter.elide(&prompt_text, 13.0, inner_width);
                        painter.text(inner_x, input.y, input.height, &visible, 13.0, TEXT);
                    } else {
                        let placeholder = if state.private {
                            "AI disabled in private mode"
                        } else {
                            "Click to describe a style, Enter to generate"
                        };
                        let visible = painter.elide(placeholder, 12.0, inner_width);
                        painter.text(inner_x, input.y, input.height, &visible, 12.0, TEXT_DIM);
                    }
                    for (index, label) in ["Generate", "Toggle", "Delete"].iter().enumerate() {
                        let button = ai_button_rect(width, index);
                        painter.rect(button, BG_BUTTON, 1.0);
                        let enabled = !state.private
                            && match index {
                                1 | 2 => state.active_rule.is_some(),
                                0 => !state.ai_pending,
                                _ => true,
                            };
                        painter.text(
                            button.x + 8.0,
                            button.y,
                            button.height,
                            label,
                            12.0,
                            if enabled { TEXT } else { TEXT_DIM },
                        );
                    }
                    let help = if state.private {
                        "Private mode keeps rules and history out of SQLite"
                    } else {
                        "CSS and JS are stored locally and applied on page load"
                    };
                    painter.text(panel.x + 8.0, panel.y + 140.0, 20.0, help, 11.0, TEXT_DIM);
                }
                Panel::PageAi | Panel::Settings | Panel::None => {}
            }
        }
    }
    if let Some((_, prompt)) = state.permission.as_ref() {
        let rect = permission_rect(width);
        let (accept, deny) = banner_button_rects(rect);
        painter.rect(rect, BG_HINT_SELECTED, 0.94);
        let label = if prompt.kind == 0 {
            format!("{} access request", permission_label(prompt.permissions))
        } else {
            permission_label(prompt.permissions).to_owned()
        };
        let origin = prompt.origin.as_str();
        let message = format!("{label}: {origin}");
        let visible = painter.elide(&message, 13.0, (deny.x - rect.x - 24.0).max(40.0));
        painter.text(rect.x + 10.0, rect.y, rect.height, &visible, 13.0, TEXT);
        painter.rect(accept, BG_ADDRESS, 1.0);
        painter.text(
            accept.x + 12.0,
            accept.y,
            accept.height,
            "Allow",
            12.0,
            TEXT,
        );
        painter.rect(deny, BG_ADDRESS, 1.0);
        painter.text(deny.x + 14.0, deny.y, deny.height, "Deny", 12.0, TEXT);
    }

    if let Some((query, count, active)) = state.find {
        let bar = find_bar_rect(width);
        let close = find_close_rect(bar);
        painter.rect(bar, BG_TOOLBAR, 0.98);
        painter.rect(
            Rect {
                x: bar.x + 8.0,
                y: bar.y + 5.0,
                width: bar.width - 44.0,
                height: bar.height - 10.0,
            },
            BG_ADDRESS,
            1.0,
        );
        let visible = painter.elide(query, 13.0, (bar.width - 70.0).max(40.0));
        painter.text(
            bar.x + 16.0,
            bar.y + 5.0,
            bar.height - 10.0,
            &visible,
            13.0,
            TEXT,
        );
        let counter = if count == 0 {
            String::from("0/0")
        } else {
            format!("{active}/{count}")
        };
        painter.text(close.x - 52.0, bar.y, bar.height, &counter, 12.0, TEXT_DIM);
        painter.text(close.x + 3.0, close.y, close.height, "×", 13.0, TEXT_DIM);
    }

    if let Some(items) = state.context.as_ref() {
        let menu = context_menu_rect(
            width,
            height,
            state.context_pos.0,
            state.context_pos.1,
            items.len(),
        );
        painter.rect(menu, BG_TOOLBAR, 0.98);
        for (index, label) in items.iter().enumerate() {
            let row = Rect {
                x: menu.x + 4.0,
                y: menu.y + 4.0 + index as f32 * CONTEXT_ITEM_HEIGHT,
                width: menu.width - 8.0,
                height: CONTEXT_ITEM_HEIGHT,
            };
            let visible = painter.elide(label, 12.0, (row.width - 12.0).max(0.0));
            painter.text(row.x + 4.0, row.y, row.height, &visible, 12.0, TEXT);
        }
    }

    if let Some((_, dialog)) = state.dialog.as_ref() {
        let rect = dialog_rect(width, height);
        let (accept, cancel) = banner_button_rects(rect);
        painter.rect(rect, BG_HINT_SELECTED, 0.97);
        let title = match dialog.kind {
            1 => "Confirm",
            2 => "Prompt",
            _ => "Alert",
        };
        painter.text(rect.x + 10.0, rect.y + 6.0, 20.0, title, 13.0, TEXT);
        let visible = painter.elide(&dialog.message, 12.0, (rect.width - 20.0).max(40.0));
        painter.text(rect.x + 10.0, rect.y + 28.0, 20.0, &visible, 12.0, TEXT);
        let visible = painter.elide(&dialog.origin, 11.0, (rect.width - 20.0).max(40.0));
        painter.text(rect.x + 10.0, rect.y + 46.0, 16.0, &visible, 11.0, TEXT_DIM);
        if dialog.kind == 2 {
            painter.rect(
                Rect {
                    x: rect.x + 10.0,
                    y: rect.y + 66.0,
                    width: rect.width - 20.0,
                    height: 24.0,
                },
                BG_ADDRESS_EDIT,
                1.0,
            );
            let visible = painter.elide(&dialog.text, 13.0, (rect.width - 36.0).max(40.0));
            painter.text(rect.x + 18.0, rect.y + 66.0, 24.0, &visible, 13.0, TEXT);
        }
        painter.rect(accept, BG_ADDRESS, 1.0);
        painter.text(accept.x + 20.0, accept.y, accept.height, "OK", 12.0, TEXT);
        if dialog.kind != 0 {
            painter.rect(cancel, BG_ADDRESS, 1.0);
            painter.text(
                cancel.x + 16.0,
                cancel.y,
                cancel.height,
                "Cancel",
                12.0,
                TEXT,
            );
        }
    }

    painter.screen
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::font;
    use url::Url;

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
            hit_test(width, height, &tabs, 0, false, first_rect.x + 10.0, 10.0),
            Hit::Tab(first)
        );
        assert_eq!(
            hit_test(width, height, &tabs, 0, false, second_rect.x + 10.0, 10.0),
            Hit::Tab(second)
        );
        assert_eq!(
            hit_test(
                width,
                height,
                &tabs,
                0,
                false,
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
                false,
                new_tab_rect(width, 2).x + 4.0,
                10.0
            ),
            Hit::NewTab
        );
        assert_eq!(
            hit_test(width, height, &tabs, 0, false, 12.0, 40.0),
            Hit::Back
        );
        assert_eq!(
            hit_test(width, height, &tabs, 0, false, 44.0, 40.0),
            Hit::Forward
        );
        assert_eq!(
            hit_test(width, height, &tabs, 0, false, 76.0, 40.0),
            Hit::Reload
        );
        assert_eq!(
            hit_test(width, height, &tabs, 0, false, 200.0, 40.0),
            Hit::Address
        );
        assert_eq!(
            hit_test(width, height, &tabs, 2, false, 200.0, CHROME_HEIGHT + 10.0),
            Hit::Hint(0)
        );
        assert_eq!(
            hit_test(width, height, &tabs, 2, false, 50.0, CHROME_HEIGHT + 10.0),
            Hit::Page
        );
        assert_eq!(
            hit_test(width, height, &tabs, 0, false, 200.0, CHROME_HEIGHT + 10.0),
            Hit::Page
        );
        assert_eq!(
            hit_test(width, height, &tabs, 0, false, -1.0, 10.0),
            Hit::None
        );
    }

    #[test]
    fn overlay_hit_test_targets_banner_buttons_only() {
        let width = 1000.0;
        let height = 700.0;
        assert_eq!(
            overlay_hit_test(
                width,
                height,
                Overlays {
                    permission: true,
                    dialog: true,
                    find: false,
                    context: None,
                    crash_banner: false,
                },
                200.0,
                CHROME_HEIGHT + 20.0
            ),
            None
        );
        let permission = permission_rect(width);
        let (accept, deny) = banner_button_rects(permission);
        assert_eq!(
            overlay_hit_test(
                width,
                height,
                Overlays {
                    permission: true,
                    dialog: false,
                    find: false,
                    context: None,
                    crash_banner: false,
                },
                accept.x + 4.0,
                accept.y + 4.0
            ),
            Some(Hit::PermissionAccept)
        );
        assert_eq!(
            overlay_hit_test(
                width,
                height,
                Overlays {
                    permission: true,
                    dialog: false,
                    find: false,
                    context: None,
                    crash_banner: false,
                },
                deny.x + 4.0,
                deny.y + 4.0
            ),
            Some(Hit::PermissionDeny)
        );
        let dialog = dialog_rect(width, height);
        let (accept, cancel) = banner_button_rects(dialog);
        assert_eq!(
            overlay_hit_test(
                width,
                height,
                Overlays {
                    permission: false,
                    dialog: true,
                    find: false,
                    context: None,
                    crash_banner: false,
                },
                accept.x + 4.0,
                accept.y + 4.0
            ),
            Some(Hit::DialogAccept)
        );
        assert_eq!(
            overlay_hit_test(
                width,
                height,
                Overlays {
                    permission: false,
                    dialog: true,
                    find: false,
                    context: None,
                    crash_banner: false,
                },
                cancel.x + 4.0,
                cancel.y + 4.0
            ),
            Some(Hit::DialogCancel)
        );
        let bar = find_bar_rect(width);
        let close = find_close_rect(bar);
        assert_eq!(
            overlay_hit_test(
                width,
                height,
                Overlays {
                    permission: false,
                    dialog: false,
                    find: true,
                    context: None,
                    crash_banner: false,
                },
                close.x + 4.0,
                close.y + 4.0
            ),
            Some(Hit::FindClose)
        );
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
            panel: Panel::None,
            downloads: &[],
            active_rule: None,
            host: Some("example.com"),
            ai_editing: None,
            ai_pending: false,
            private: false,
            status: None,
            permission: None,
            dialog: None,
            find: None,
            zoom_percent: None,
            history: &[],
            bookmarks: &[],
            blocked: None,
            context: None,
            context_pos: (0.0, 0.0),
            fullscreen: false,
            page_ai: None,
            hover_url: None,
            crash_banner: false,
            diag: None,
            search_engine: "DuckDuckGo",
            ai_status: &[None, None, None],
            settings_editing: None,
        };
        let scene = build(1000.0, 700.0, &atlas, &state);
        let expected_top = 1.0 - 2.0 * CHROME_HEIGHT / 700.0;
        assert!((scene.page[3] - expected_top).abs() < 1e-5);
        assert_eq!(scene.page[0], -1.0);
        assert!(!scene.solids.is_empty());
        assert_eq!(scene.solids.len() % 6, 0);
        assert!(!scene.texts.is_empty());
        assert_eq!(scene.texts.len() % 6, 0);
        assert_eq!(page_logical_size(1000.0, 700.0, false), (1000.0, 636.0));
        assert_eq!(page_logical_size(1000.0, 700.0, true), (1000.0, 700.0));
    }

    #[test]
    fn panels_and_editor_clipboard_operations_work() {
        let mut editor = Editor::new("example");
        assert_eq!(editor.copy().as_deref(), Some("example"));
        assert_eq!(editor.cut().as_deref(), Some("example"));
        assert!(editor.text.is_empty());
        editor.insert_text("rust");
        editor.select_all();
        assert_eq!(editor.copy().as_deref(), Some("rust"));
        let mut tabs = Tabs::new();
        tabs.open("https://example.com/");
        let width = 1000.0;
        let height = 700.0;
        let downloads_x = action_button_rect(width, 0).x + 4.0;
        let ai_x = action_button_rect(width, 1).x + 4.0;
        let clear_x = action_button_rect(width, 2).x + 4.0;
        let y = TAB_STRIP_HEIGHT + 16.0;
        assert_eq!(
            hit_test(width, height, &tabs, 0, false, downloads_x, y),
            Hit::Downloads
        );
        assert_eq!(
            hit_test(width, height, &tabs, 0, false, ai_x, y),
            Hit::AiPanel
        );
        assert_eq!(
            hit_test(width, height, &tabs, 0, false, clear_x, y),
            Hit::ClearData
        );
        let download_rect = panel_rect(width, Panel::Downloads).unwrap_or(Rect {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
        });
        assert_eq!(
            panel_hit_test(
                width,
                Panel::Downloads,
                download_rect.x + 10.0,
                download_rect.y + 10.0
            ),
            Some(Hit::None)
        );
        let ai_rect = panel_rect(width, Panel::Ai).unwrap_or(Rect {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
        });
        assert_eq!(
            panel_hit_test(
                width,
                Panel::Ai,
                panel_close_rect(ai_rect).x + 2.0,
                panel_close_rect(ai_rect).y + 2.0
            ),
            Some(Hit::PanelClose)
        );
        let input = ai_input_rect(width);
        assert_eq!(
            panel_hit_test(width, Panel::Ai, input.x + 2.0, input.y + 2.0),
            Some(Hit::AiPrompt)
        );
        let generate = ai_button_rect(width, 0);
        assert_eq!(
            panel_hit_test(width, Panel::Ai, generate.x + 2.0, generate.y + 2.0),
            Some(Hit::AiGenerate)
        );
        assert_eq!(
            panel_hit_test(width, Panel::Ai, 900.0, CHROME_HEIGHT + 300.0),
            None
        );
    }

    #[test]
    fn url_hosts_are_normalized() {
        assert_eq!(
            Url::parse("https://Docs.Example.Test:443/path")
                .ok()
                .and_then(|url| url.host_str().map(str::to_owned)),
            Some("docs.example.test".to_owned())
        );
        let _ = DownloadStatus {
            id: 1,
            path: "/tmp/file".into(),
            state: 0,
            total: 2,
            received: 1,
        };
    }
}

#[cfg(test)]
mod diag_tests {
    use super::*;

    #[test]
    fn diag_view_formats_metrics() {
        let view = DiagView {
            fps: 59.97,
            frame_ms: 16.7,
            cpu_paint: false,
            completed: 120,
            unused: 3,
            quarantined: 1,
            doh_queries: 42,
            doh_answers: 40,
            doh_failures: 2,
            blocked: 17,
        };
        let lines = view.lines();
        assert!(lines[0].contains("fps 60.0"));
        assert!(lines[0].contains("frame 16.7 ms"));
        assert!(lines[1].contains("ok 120"));
        assert!(lines[1].contains("quarantine 1"));
        assert!(lines[2].contains("DoH queries 42"));
        assert!(lines[2].contains("fail 2"));
        assert!(lines[3].contains("blocked 17"));
    }
}
