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
pub const DOWNLOAD_PANEL_HEIGHT: f32 = 180.0;
pub const AI_PANEL_HEIGHT: f32 = 200.0;
pub const LIST_PANEL_HEIGHT: f32 = 360.0;
pub const FIND_BAR_HEIGHT: f32 = 34.0;
pub const CONTEXT_MENU_WIDTH: f32 = 248.0;
pub const CONTEXT_ITEM_HEIGHT: f32 = 24.0;
pub const BLOCKED_CHIP_WIDTH: f32 = 76.0;
const CLEAR_SITE_CHIP_WIDTH: f32 = 70.0;
const ZOOM_CHIP_WIDTH: f32 = 44.0;
const PANEL_HEADER_HEIGHT: f32 = 28.0;

/// Corner radii of the refreshed chrome surfaces.
pub const R_TAB: f32 = 7.0;
pub const R_FIELD: f32 = 12.0;
pub const R_BUTTON: f32 = 8.0;
pub const R_CHIP: f32 = 8.0;
pub const R_PANEL: f32 = 12.0;
pub const R_MENU: f32 = 10.0;

/// Width reserved between the address bar and the right-side action buttons
/// for chips, the tab-selection pill and group chips.
const CHIP_ZONE_WIDTH: f32 = 204.0;

fn action_zone_start(window_width: f32) -> f32 {
    window_width - 8.0 - ACTION_BUTTON_COUNT as f32 * ACTION_BUTTON_STEP
}

fn chip_zone_right(window_width: f32) -> f32 {
    action_zone_start(window_width) - 6.0
}

fn chip_zone_left(window_width: f32) -> f32 {
    chip_zone_right(window_width) - CHIP_ZONE_WIDTH
}

/// Accent colors used to underline tab groups.
pub const GROUP_COLORS: [[f32; 3]; 4] = [
    [0.36, 0.62, 0.95],
    [0.95, 0.68, 0.31],
    [0.51, 0.78, 0.42],
    [0.78, 0.55, 0.95],
];

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub fn contains(self, x: f32, y: f32) -> bool {
        x >= self.x && x <= self.x + self.width && y >= self.y && y <= self.y + self.height
    }
}

fn inflate(rect: Rect, amount: f32) -> Rect {
    Rect {
        x: rect.x - amount,
        y: rect.y - amount,
        width: rect.width + amount * 2.0,
        height: rect.height + amount * 2.0,
    }
}

/// Centers a surface of the given size in the window.
pub fn centered_rect(window_width: f32, window_height: f32, width: f32, height: f32) -> Rect {
    let width = width.min((window_width - 16.0).max(240.0));
    let height = height.min((window_height - 16.0).max(120.0));
    Rect {
        x: ((window_width - width) * 0.5).max(8.0),
        y: ((window_height - height) * 0.5).max(8.0),
        width,
        height,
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
    let start = action_zone_start(window_width);
    Rect {
        x: start + index as f32 * ACTION_BUTTON_STEP + 2.0,
        y: TAB_STRIP_HEIGHT + 6.0,
        width: ACTION_BUTTON_WIDTH,
        height: 24.0,
    }
}

pub fn address_rect(window_width: f32) -> Rect {
    let right = chip_zone_left(window_width) - 4.0;
    Rect {
        x: 108.0,
        y: TAB_STRIP_HEIGHT + 6.0,
        width: (right - 8.0 - 108.0).max(40.0),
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
    pub speed: u64,
}

/// Percent complete for an active or finished download; 0 when the total size
/// is unknown.
pub fn download_percent(download: &DownloadStatus) -> u32 {
    if download.total == 0 {
        return 0;
    }
    let percent = (u128::from(download.received) * 100) / u128::from(download.total);
    percent.min(100) as u32
}

/// Human-readable byte size used by download rows.
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let value = bytes as f64;
    if value < KB {
        format!("{bytes} B")
    } else if value < MB {
        format!("{:.1} KB", value / KB)
    } else if value < GB {
        format!("{:.1} MB", value / MB)
    } else {
        format!("{:.1} GB", value / GB)
    }
}

/// Progress percent, speed or completion status shown next to a download name.
pub fn download_status_text(download: &DownloadStatus) -> String {
    match download.state {
        0 => {
            let speed = if download.speed > 0 {
                format!("{}/s", format_bytes(download.speed))
            } else {
                "starting".to_owned()
            };
            if download.total > 0 {
                format!("{}%  {speed}", download_percent(download))
            } else {
                format!("{}  {speed}", format_bytes(download.received))
            }
        }
        1 => {
            if download.received > 0 {
                format!("complete ({})", format_bytes(download.received))
            } else {
                "complete".to_owned()
            }
        }
        _ => "failed".to_owned(),
    }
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

/// Chip showing the blocked-request counter for the active tab. Placed inside
/// the reserved zone between the address bar and the action buttons.
pub fn blocked_chip_rect(window_width: f32) -> Rect {
    let right = chip_zone_right(window_width);
    Rect {
        x: right - CLEAR_SITE_CHIP_WIDTH - 4.0 - BLOCKED_CHIP_WIDTH,
        y: TAB_STRIP_HEIGHT + 10.0,
        width: BLOCKED_CHIP_WIDTH,
        height: 16.0,
    }
}

/// Chip right of the tracker chip to clear cookies and cache of the site.
pub fn clear_site_chip_rect(window_width: f32) -> Rect {
    let right = chip_zone_right(window_width);
    Rect {
        x: right - CLEAR_SITE_CHIP_WIDTH,
        y: TAB_STRIP_HEIGHT + 10.0,
        width: CLEAR_SITE_CHIP_WIDTH,
        height: 16.0,
    }
}

/// Zoom level chip left of the tracker chip.
pub fn zoom_chip_rect(window_width: f32) -> Rect {
    let blocked = blocked_chip_rect(window_width);
    Rect {
        x: blocked.x - 4.0 - ZOOM_CHIP_WIDTH,
        y: blocked.y,
        width: ZOOM_CHIP_WIDTH,
        height: blocked.height,
    }
}

/// Pill shown in the chip zone while several tabs are selected.
pub fn selection_pill_rect(window_width: f32) -> Rect {
    Rect {
        x: chip_zone_left(window_width),
        y: TAB_STRIP_HEIGHT + 7.0,
        width: CHIP_ZONE_WIDTH,
        height: 22.0,
    }
}

/// Buttons of the selection pill: group, ungroup, clear.
pub fn selection_button_rects(pill: Rect) -> [Rect; 3] {
    let widths = [58.0f32, 66.0, 48.0];
    let mut x = pill.x + pill.width - 6.0;
    let mut rects = [Rect {
        x: 0.0,
        y: 0.0,
        width: 0.0,
        height: 0.0,
    }; 3];
    for (index, width) in widths.iter().enumerate().rev() {
        x -= width;
        rects[index] = Rect {
            x,
            y: pill.y + 3.0,
            width: *width,
            height: pill.height - 6.0,
        };
        x -= 4.0;
    }
    rects
}

/// Chip for one tab group (index in display order).
pub fn group_chip_rect(window_width: f32, index: usize) -> Rect {
    Rect {
        x: chip_zone_left(window_width) + index as f32 * 82.0,
        y: TAB_STRIP_HEIGHT + 7.0,
        width: 78.0,
        height: 22.0,
    }
}

fn group_chip_close_rect(chip: Rect) -> Rect {
    Rect {
        x: chip.x + chip.width - 20.0,
        y: chip.y + 3.0,
        width: 17.0,
        height: chip.height - 6.0,
    }
}

/// Floating tooltip anchored at the cursor (tab resource usage).
pub fn tooltip_rect(
    window_width: f32,
    window_height: f32,
    cursor: (f32, f32),
    width: f32,
    height: f32,
) -> Rect {
    let width = width.min((window_width - 16.0).max(60.0));
    let mut x = cursor.0 + 14.0;
    if x + width > window_width - 4.0 {
        x = (cursor.0 - width - 10.0).max(4.0);
    }
    let mut y = cursor.1 + 18.0;
    if y + height > window_height - 4.0 {
        y = (cursor.1 - height - 10.0).max(4.0);
    }
    Rect {
        x,
        y,
        width,
        height,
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
        y: CHROME_HEIGHT + 4.0,
        width,
        height: FIND_BAR_HEIGHT,
    }
}

pub fn find_input_rect(window_width: f32) -> Rect {
    let bar = find_bar_rect(window_width);
    Rect {
        x: bar.x + 8.0,
        y: bar.y + 5.0,
        width: (bar.width - 148.0).max(60.0),
        height: bar.height - 10.0,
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

fn find_prev_rect(bar: Rect) -> Rect {
    Rect {
        x: bar.x + bar.width - 76.0,
        y: bar.y + 5.0,
        width: 24.0,
        height: bar.height - 10.0,
    }
}

fn find_next_rect(bar: Rect) -> Rect {
    Rect {
        x: bar.x + bar.width - 48.0,
        y: bar.y + 5.0,
        width: 24.0,
        height: bar.height - 10.0,
    }
}

fn find_counter_x(bar: Rect) -> f32 {
    bar.x + bar.width - 130.0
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
    centered_rect(window_width, window_height, 440.0, 132.0)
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

/// Settings panel geometry: a centered dialog.
pub fn settings_rect(window_width: f32, window_height: f32) -> Rect {
    centered_rect(window_width, window_height, 360.0, 262.0)
}

fn settings_row_rect(panel: Rect, index: usize) -> Rect {
    Rect {
        x: panel.x + 10.0,
        y: panel.y + PANEL_HEADER_HEIGHT + 6.0 + index as f32 * 26.0,
        width: panel.width - 20.0,
        height: 22.0,
    }
}

pub fn settings_input_rect(window_width: f32, window_height: f32) -> Rect {
    let panel = settings_rect(window_width, window_height);
    Rect {
        x: panel.x + 10.0,
        y: panel.y + panel.height - 30.0,
        width: panel.width - 20.0,
        height: 22.0,
    }
}

/// Hit-test for the settings panel rows.
pub fn settings_hit_test(window_width: f32, window_height: f32, x: f32, y: f32) -> Option<Hit> {
    let panel = settings_rect(window_width, window_height);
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
            if find_prev_rect(bar).contains(x, y) {
                return Some(Hit::FindPrev);
            }
            if find_next_rect(bar).contains(x, y) {
                return Some(Hit::FindNext);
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

/// Page AI panel: a centered dialog.
pub fn page_ai_rect(window_width: f32, window_height: f32) -> Rect {
    let height = ((window_height - CHROME_HEIGHT) * 0.66).clamp(260.0, 560.0);
    centered_rect(window_width, window_height, 480.0, height)
}

fn page_ai_mode_rect(panel: Rect, index: usize) -> Rect {
    Rect {
        x: panel.x + 10.0 + index as f32 * 96.0,
        y: panel.y + PANEL_HEADER_HEIGHT + 6.0,
        width: 88.0,
        height: 22.0,
    }
}

pub fn page_ai_input_rect(panel: Rect) -> Rect {
    Rect {
        x: panel.x + 10.0,
        y: panel.y + panel.height - 62.0,
        width: panel.width - 20.0,
        height: 26.0,
    }
}

fn page_ai_submit_rect(panel: Rect) -> Rect {
    Rect {
        x: panel.x + 10.0,
        y: panel.y + panel.height - 30.0,
        width: 110.0,
        height: 22.0,
    }
}

fn page_ai_clear_rect(panel: Rect) -> Rect {
    let submit = page_ai_submit_rect(panel);
    Rect {
        x: submit.x + submit.width + 8.0,
        y: submit.y,
        width: 80.0,
        height: submit.height,
    }
}

/// Hit-test for the page AI panel.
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
    if page_ai_clear_rect(panel).contains(x, y) {
        return Some(Hit::PageAiClear);
    }
    Some(Hit::None)
}

fn history_clear_rect(panel: Rect) -> Rect {
    Rect {
        x: panel.x + panel.width - 104.0,
        y: panel.y + 4.0,
        width: 72.0,
        height: PANEL_HEADER_HEIGHT - 8.0,
    }
}

fn history_input_rect(panel: Rect) -> Rect {
    Rect {
        x: panel.x + 10.0,
        y: panel.y + PANEL_HEADER_HEIGHT + 4.0,
        width: panel.width - 20.0,
        height: 24.0,
    }
}

const HISTORY_ROWS_TOP: f32 = PANEL_HEADER_HEIGHT + 32.0;

fn download_row_rect(panel: Rect, index: usize) -> Rect {
    Rect {
        x: panel.x + 10.0,
        y: panel.y + PANEL_HEADER_HEIGHT + 6.0 + index as f32 * PANEL_ROW_HEIGHT,
        width: panel.width - 20.0,
        height: PANEL_ROW_HEIGHT,
    }
}

fn download_primary_rect(row: Rect) -> Rect {
    Rect {
        x: row.x + row.width - 124.0,
        y: row.y + 2.0,
        width: 58.0,
        height: row.height - 4.0,
    }
}

fn download_folder_rect(row: Rect) -> Rect {
    Rect {
        x: row.x + row.width - 62.0,
        y: row.y + 2.0,
        width: 58.0,
        height: row.height - 4.0,
    }
}

fn panel_row_rect(panel: Rect, panel_kind: Panel, index: usize) -> Rect {
    let top = match panel_kind {
        Panel::History => panel.y + HISTORY_ROWS_TOP,
        _ => panel.y + PANEL_HEADER_HEIGHT + 6.0,
    };
    Rect {
        x: panel.x + 10.0,
        y: top + index as f32 * PANEL_ROW_HEIGHT,
        width: panel.width - 20.0,
        height: PANEL_ROW_HEIGHT,
    }
}

fn panel_row_capacity(panel_kind: Panel) -> usize {
    let used = match panel_kind {
        Panel::History => HISTORY_ROWS_TOP,
        Panel::Bookmarks => PANEL_HEADER_HEIGHT + 6.0,
        _ => PANEL_HEADER_HEIGHT,
    };
    ((LIST_PANEL_HEIGHT - used) / PANEL_ROW_HEIGHT).max(0.0) as usize
}

fn panel_rect(window_width: f32, window_height: f32, panel: Panel) -> Option<Rect> {
    let (height, width) = match panel {
        Panel::None => return None,
        Panel::Downloads => (DOWNLOAD_PANEL_HEIGHT, PANEL_WIDTH),
        Panel::Ai => (AI_PANEL_HEIGHT, PANEL_WIDTH),
        Panel::PageAi | Panel::Settings => return None,
        Panel::History | Panel::Bookmarks => (LIST_PANEL_HEIGHT, 600.0),
    };
    Some(centered_rect(window_width, window_height, width, height))
}

fn panel_close_rect(panel: Rect) -> Rect {
    Rect {
        x: panel.x + panel.width - 26.0,
        y: panel.y + 4.0,
        width: 20.0,
        height: PANEL_HEADER_HEIGHT - 8.0,
    }
}

pub fn ai_input_rect(window_width: f32, window_height: f32) -> Rect {
    let Some(panel) = panel_rect(window_width, window_height, Panel::Ai) else {
        return Rect {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
        };
    };
    Rect {
        x: panel.x + 10.0,
        y: panel.y + 82.0,
        width: panel.width - 20.0,
        height: 26.0,
    }
}

fn ai_button_rect(window_width: f32, window_height: f32, index: usize) -> Rect {
    let Some(panel) = panel_rect(window_width, window_height, Panel::Ai) else {
        return Rect {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
        };
    };
    let widths = [90.0, 90.0, 78.0];
    let mut x = panel.x + 10.0;
    for (position, width) in widths.iter().enumerate() {
        if position == index {
            return Rect {
                x,
                y: panel.y + 116.0,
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
    PageAiClear,
    HistoryClear,
    HistorySearch,
    FindPrev,
    FindNext,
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
    DownloadCancel(usize),
    DownloadFolder(usize),
    GroupTabs,
    UngroupTabs,
    ClearSelection,
    GroupClose(u64),
}

/// Right-side chrome zone state needed for hit testing (selection/groups).
#[derive(Debug, Clone, Copy, Default)]
pub struct ChromeZone<'a> {
    pub selection_count: usize,
    pub group_chips: &'a [(u64, usize)],
}

#[allow(clippy::too_many_arguments)]
pub fn hit_test(
    window_width: f32,
    window_height: f32,
    tabs: &Tabs,
    visible_hints: usize,
    fullscreen: bool,
    zone: ChromeZone<'_>,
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
        if zone.selection_count > 0 {
            let pill = selection_pill_rect(window_width);
            if pill.contains(x, y) {
                let buttons = selection_button_rects(pill);
                if buttons[0].contains(x, y) {
                    return Hit::GroupTabs;
                }
                if buttons[1].contains(x, y) {
                    return Hit::UngroupTabs;
                }
                if buttons[2].contains(x, y) {
                    return Hit::ClearSelection;
                }
                return Hit::None;
            }
        } else {
            for (index, (group, _)) in zone.group_chips.iter().enumerate() {
                let chip = group_chip_rect(window_width, index);
                if chip.contains(x, y) {
                    if group_chip_close_rect(chip).contains(x, y) {
                        return Hit::GroupClose(*group);
                    }
                    return Hit::None;
                }
            }
            if blocked_chip_rect(window_width).contains(x, y) {
                return Hit::ToggleFilter;
            }
            if clear_site_chip_rect(window_width).contains(x, y) {
                return Hit::ClearSite;
            }
        }
        if address.contains(x, y) {
            return Hit::Address;
        }
        return Hit::None;
    }
    Hit::Page
}

pub fn panel_hit_test(
    window_width: f32,
    window_height: f32,
    panel: Panel,
    downloads: &[DownloadStatus],
    x: f32,
    y: f32,
) -> Option<Hit> {
    let rect = panel_rect(window_width, window_height, panel)?;
    if !rect.contains(x, y) {
        return None;
    }
    if panel_close_rect(rect).contains(x, y) {
        return Some(Hit::PanelClose);
    }
    if panel == Panel::Bookmarks && y < rect.y + PANEL_HEADER_HEIGHT {
        for (index, width) in [(0usize, 74.0f32), (1, 74.0)] {
            let button = Rect {
                x: rect.x + rect.width - 134.0 + index as f32 * 78.0,
                y: rect.y + 4.0,
                width,
                height: PANEL_HEADER_HEIGHT - 8.0,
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
    if panel == Panel::History {
        if history_clear_rect(rect).contains(x, y) {
            return Some(Hit::HistoryClear);
        }
        if history_input_rect(rect).contains(x, y) {
            return Some(Hit::HistorySearch);
        }
    }
    match panel {
        Panel::Downloads => {
            for index in 0..5 {
                let Some(download) = downloads
                    .len()
                    .checked_sub(index + 1)
                    .and_then(|offset| downloads.get(offset))
                else {
                    break;
                };
                let row = download_row_rect(rect, index);
                if !row.contains(x, y) {
                    continue;
                }
                if download.state == 0 && download_primary_rect(row).contains(x, y) {
                    return Some(Hit::DownloadCancel(index));
                }
                if download.state == 1 {
                    if download_primary_rect(row).contains(x, y)
                        || !download_folder_rect(row).contains(x, y)
                    {
                        return Some(Hit::DownloadOpen(index));
                    }
                    return Some(Hit::DownloadFolder(index));
                }
                return Some(Hit::None);
            }
            Some(Hit::None)
        }
        Panel::History | Panel::Bookmarks => {
            let capacity = panel_row_capacity(panel);
            for index in 0..capacity {
                if panel_row_rect(rect, panel, index).contains(x, y) {
                    return Some(if panel == Panel::History {
                        Hit::HistoryRow(index)
                    } else {
                        Hit::BookmarkRow(index)
                    });
                }
            }
            Some(Hit::None)
        }
        Panel::Ai => {
            if ai_input_rect(window_width, window_height).contains(x, y) {
                return Some(Hit::AiPrompt);
            }
            if ai_button_rect(window_width, window_height, 0).contains(x, y) {
                return Some(Hit::AiGenerate);
            }
            if ai_button_rect(window_width, window_height, 1).contains(x, y) {
                return Some(Hit::RuleToggle);
            }
            if ai_button_rect(window_width, window_height, 2).contains(x, y) {
                return Some(Hit::RuleDelete);
            }
            Some(Hit::None)
        }
        Panel::None | Panel::PageAi | Panel::Settings => Some(Hit::None),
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

/// Text editor state shared by the address bar, find bar and panel prompts.
/// The caret sits at `cursor`; an active selection spans from `anchor`.
#[derive(Debug, Clone)]
pub struct Editor {
    pub text: String,
    pub cursor: usize,
    pub anchor: Option<usize>,
}

impl Editor {
    pub fn new(text: &str) -> Self {
        Self {
            text: text.into(),
            cursor: text.len(),
            anchor: Some(0),
        }
    }

    fn bound(&self, index: usize) -> usize {
        let mut index = index.min(self.text.len());
        while index > 0 && !self.text.is_char_boundary(index) {
            index -= 1;
        }
        index
    }

    /// Active selection range as ordered `(start, end)` byte offsets.
    pub fn selection(&self) -> Option<(usize, usize)> {
        let anchor = self.anchor?;
        Some((anchor.min(self.cursor), anchor.max(self.cursor)))
    }

    pub fn selected_text(&self) -> Option<String> {
        let (start, end) = self.selection()?;
        self.text.get(start..end).map(str::to_owned)
    }

    fn collapse(&mut self) {
        self.anchor = None;
    }

    fn delete_selection(&mut self) -> bool {
        if let Some((start, end)) = self.selection() {
            self.text.replace_range(start..end, "");
            self.cursor = start;
            self.collapse();
            true
        } else {
            false
        }
    }

    pub fn set_cursor(&mut self, index: usize) {
        self.collapse();
        self.cursor = self.bound(index);
    }

    /// Begins a mouse drag-selection at the clicked offset.
    pub fn start_drag(&mut self, index: usize) {
        self.set_cursor(index);
        self.anchor = Some(self.cursor);
    }

    pub fn drag_to(&mut self, index: usize) {
        self.cursor = self.bound(index);
    }

    /// Selects the word under the clicked offset (mouse double click).
    pub fn select_word_at(&mut self, index: usize) {
        let index = self.bound(index);
        let is_word = |ch: char| ch.is_alphanumeric() || ch == '_';
        if !self.text[index..].chars().next().is_some_and(is_word) {
            self.set_cursor(index);
            return;
        }
        let start = self.text[..index]
            .char_indices()
            .rev()
            .take_while(|(_, ch)| is_word(*ch))
            .last()
            .map_or(index, |(offset, _)| offset);
        let end = index
            + self.text[index..]
                .chars()
                .take_while(|ch| is_word(*ch))
                .map(char::len_utf8)
                .sum::<usize>();
        self.anchor = Some(start);
        self.cursor = end;
    }

    pub fn insert_char(&mut self, ch: char) {
        if ch.is_control() {
            return;
        }
        self.delete_selection();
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
        if self.delete_selection() {
            return;
        }
        self.cursor = self.bound(self.cursor);
        if let Some((index, _)) = self.text[..self.cursor].char_indices().last() {
            self.text.remove(index);
            self.cursor = index;
        }
    }

    pub fn delete(&mut self) {
        if self.delete_selection() {
            return;
        }
        self.cursor = self.bound(self.cursor);
        if self.cursor < self.text.len() {
            self.text.remove(self.cursor);
        }
    }

    pub fn left(&mut self, extend: bool) {
        if !extend && let Some((start, _)) = self.selection() {
            self.collapse();
            self.cursor = start;
            return;
        }
        if extend && self.anchor.is_none() {
            self.anchor = Some(self.cursor);
        }
        self.cursor = self.bound(self.cursor);
        if let Some((index, _)) = self.text[..self.cursor].char_indices().last() {
            self.cursor = index;
        }
    }

    pub fn right(&mut self, extend: bool) {
        if !extend && let Some((_, end)) = self.selection() {
            self.collapse();
            self.cursor = end;
            return;
        }
        if extend && self.anchor.is_none() {
            self.anchor = Some(self.cursor);
        }
        self.cursor = self.bound(self.cursor);
        if let Some(ch) = self.text[self.cursor..].chars().next() {
            self.cursor += ch.len_utf8();
        }
    }

    pub fn copy(&self) -> Option<String> {
        self.selected_text()
    }

    pub fn cut(&mut self) -> Option<String> {
        let text = self.selected_text()?;
        self.delete_selection();
        Some(text)
    }

    pub fn select_all(&mut self) {
        self.anchor = Some(0);
        self.cursor = self.text.len();
    }

    pub fn home(&mut self, extend: bool) {
        if extend && self.anchor.is_none() {
            self.anchor = Some(self.cursor);
        }
        if !extend {
            self.collapse();
        }
        self.cursor = 0;
    }

    pub fn end(&mut self, extend: bool) {
        if extend && self.anchor.is_none() {
            self.anchor = Some(self.cursor);
        }
        if !extend {
            self.collapse();
        }
        self.cursor = self.text.len();
    }
}

/// Maps a click x-offset (relative to the text origin) to a caret byte index.
pub fn editor_index_at(text: &str, atlas: &Atlas, size: f32, x: f32) -> usize {
    let scale = (size / NOMINAL_LOGICAL_PIXELS) / atlas.scale as f32;
    let mut pen = 0.0;
    let mut last = 0;
    for (offset, ch) in text.char_indices() {
        let advance = atlas
            .glyph(ch)
            .map_or(0.0, |glyph| glyph.advance as f32 * scale);
        if x < pen + advance * 0.5 {
            return offset;
        }
        pen += advance;
        last = offset + ch.len_utf8();
    }
    last
}

/// Editing field view: `(text, caret byte offset, active selection range)`.
pub type FieldView<'a> = (&'a str, usize, Option<(usize, usize)>);
/// Settings field view with the field label in front.
pub type SettingsFieldView<'a> = (&'a str, &'a str, usize, Option<(usize, usize)>);
/// Find bar view: `(text, caret, selection, match count, active match)`.
pub type FindView<'a> = (&'a str, usize, Option<(usize, usize)>, u32, u32);

pub struct UiState<'a> {
    pub tabs: &'a Tabs,
    pub editing: Option<FieldView<'a>>,
    pub hints: &'a [SearchHit],
    pub selected_hint: Option<usize>,
    pub panel: Panel,
    pub downloads: &'a [DownloadStatus],
    pub active_rule: Option<&'a SiteRule>,
    pub host: Option<&'a str>,
    pub ai_editing: Option<FieldView<'a>>,
    pub ai_pending: bool,
    pub private: bool,
    pub status: Option<&'a str>,
    pub permission: Option<(String, PermissionBanner)>,
    pub dialog: Option<(u64, DialogBanner)>,
    pub find: Option<FindView<'a>>,
    pub zoom_percent: Option<u32>,
    pub history: &'a [SearchHit],
    pub history_query: &'a str,
    pub history_editing: Option<FieldView<'a>>,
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
    pub settings_editing: Option<SettingsFieldView<'a>>,
    pub hover_tab: Option<u64>,
    pub tab_selection: &'a [u64],
    pub tab_groups: &'a [(u64, u64, usize)],
    pub tab_tooltip: Option<&'a str>,
    pub cursor: (f32, f32),
    /// Horizontal offsets (logical pixels) for tabs sliding during reorder.
    pub tab_offsets: &'a [(u64, f32)],
    pub dragged_tab: Option<u64>,
    pub tab_drop_group: Option<u64>,
    /// Panel open/close animation progress (0 hidden .. 1 fully shown).
    pub panel_progress: f32,
}

/// View model for the page AI panel.
pub struct PageAiView<'a> {
    pub mode: u8,
    pub editing: Option<FieldView<'a>>,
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
    opacity: f32,
}

const BG_BACKDROP: [f32; 3] = [0.0, 0.0, 0.0];
const BG_TAB_STRIP: [f32; 3] = [0.055, 0.06, 0.075];
const BG_TOOLBAR: [f32; 3] = [0.098, 0.108, 0.13];
const BG_TAB_ACTIVE: [f32; 3] = [0.19, 0.21, 0.26];
const BG_TAB_IDLE: [f32; 3] = [0.13, 0.145, 0.175];
const BG_TAB_HOVER: [f32; 3] = [0.145, 0.16, 0.195];
const BG_TAB_SELECTED: [f32; 3] = [0.17, 0.24, 0.36];
const BG_BUTTON: [f32; 3] = [0.145, 0.16, 0.195];
const BG_INPUT: [f32; 3] = [0.13, 0.145, 0.175];
const BG_INPUT_EDIT: [f32; 3] = [0.105, 0.12, 0.15];
const BG_PANEL: [f32; 3] = [0.155, 0.17, 0.21];
const BG_PANEL_ROW: [f32; 3] = [0.19, 0.21, 0.26];
const BG_HINT: [f32; 3] = [0.15, 0.17, 0.21];
const BG_HINT_SELECTED: [f32; 3] = [0.22, 0.32, 0.46];
const ACCENT: [f32; 3] = [0.35, 0.62, 0.95];
const TEXT: [f32; 3] = [0.90, 0.92, 0.95];
const TEXT_DIM: [f32; 3] = [0.52, 0.56, 0.62];
const TEXT_FAINT: [f32; 3] = [0.40, 0.44, 0.50];

impl Painter<'_> {
    fn ndc(&self, x: f32, y: f32) -> [f32; 2] {
        [x / self.width * 2.0 - 1.0, 1.0 - y / self.height * 2.0]
    }

    fn rect(&mut self, rect: Rect, color: [f32; 3], alpha: f32) {
        self.rounded(rect, 0.0, color, alpha);
    }

    fn rounded(&mut self, rect: Rect, radius: f32, color: [f32; 3], alpha: f32) {
        let alpha = alpha * self.opacity;
        if rect.width <= 0.0 || rect.height <= 0.0 || alpha <= 0.0 {
            return;
        }
        let radius = radius.max(0.0).min(rect.width * 0.5).min(rect.height * 0.5);
        let center = [
            rect.x + rect.width * 0.5,
            rect.y + rect.height * 0.5,
            rect.width * 0.5,
            rect.height * 0.5,
        ];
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
            self.screen.solids.push([
                corner[0], corner[1], color[0], color[1], color[2], alpha, center[0], center[1],
                center[2], center[3], radius, 0.0,
            ]);
        }
    }

    /// Rounded input field: soft focus glow plus accent border when focused.
    fn field(&mut self, rect: Rect, radius: f32, fill: [f32; 3], focused: bool) {
        if focused {
            self.rounded(inflate(rect, 3.0), radius + 3.0, ACCENT, 0.16);
            self.rounded(inflate(rect, 1.0), radius + 1.0, ACCENT, 0.85);
        }
        self.rounded(rect, radius, fill, 1.0);
    }

    fn caret(&mut self, x: f32, y: f32, height: f32) {
        self.rect(
            Rect {
                x,
                y,
                width: 1.5,
                height,
            },
            ACCENT,
            1.0,
        );
    }

    /// Selection highlight behind text, clamped to the field.
    fn selection_span(&mut self, rect: Rect, text: &str, selection: (usize, usize), size: f32) {
        let (start, end) = selection;
        if start >= end || start > text.len() {
            return;
        }
        let end = end.min(text.len());
        let before = text.get(..start).unwrap_or("");
        let covered = text.get(..end).unwrap_or("");
        let x0 = rect.x + self.measure(before, size);
        let x1 = (rect.x + self.measure(covered, size)).min(rect.x + rect.width);
        if x1 <= x0 {
            return;
        }
        self.rounded(
            Rect {
                x: x0,
                y: rect.y,
                width: x1 - x0,
                height: rect.height,
            },
            3.0,
            ACCENT,
            0.30,
        );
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
                    self.screen.texts.push([
                        ndc[0],
                        ndc[1],
                        u,
                        v,
                        color[0],
                        color[1],
                        color[2],
                        self.opacity,
                    ]);
                }
            }
            pen += advance;
        }
        pen - x
    }

    /// Elided text vertically centered in `row`.
    fn row_text(&mut self, row: Rect, text: &str, size: f32, color: [f32; 3], pad: f32) {
        let visible = self.elide(text, size, (row.width - pad * 2.0).max(0.0));
        self.text(row.x + pad, row.y, row.height, &visible, size, color);
    }
}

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
        opacity: 1.0,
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

        // Tab strip: rounded pills, hover, multi-select tint and group color.
        let tab_count = state.tabs.len();
        let active_id = state.tabs.active_id();
        for (index, tab) in state.tabs.iter().enumerate() {
            let mut rect = tab_rect(width, index, tab_count);
            if let Some((_, offset)) = state.tab_offsets.iter().find(|(id, _)| *id == tab.id) {
                rect.x += *offset;
            }
            let active = Some(tab.id) == active_id;
            let selected = state.tab_selection.contains(&tab.id);
            let hovered = state.hover_tab == Some(tab.id);
            let dragged = state.dragged_tab == Some(tab.id);
            let group = state
                .tab_groups
                .iter()
                .find(|(tab_id, _, _)| *tab_id == tab.id)
                .map(|(_, group, _)| *group);
            let fill = if active {
                BG_TAB_ACTIVE
            } else if selected {
                BG_TAB_SELECTED
            } else if hovered {
                BG_TAB_HOVER
            } else {
                BG_TAB_IDLE
            };
            if dragged {
                painter.rounded(inflate(rect, 1.5), R_TAB + 1.5, ACCENT, 0.55);
            }
            painter.rounded(
                rect,
                R_TAB,
                fill,
                if active || selected || hovered || dragged {
                    1.0
                } else {
                    0.0
                },
            );
            if let Some(group) = group {
                let bar = Rect {
                    x: rect.x + 6.0,
                    y: rect.y + rect.height - 3.0,
                    width: (rect.width - 12.0).max(4.0),
                    height: 3.0,
                };
                painter.rounded(
                    bar,
                    1.5,
                    GROUP_COLORS[group as usize % GROUP_COLORS.len()],
                    0.95,
                );
            }
            let close = close_rect(rect);
            let title_max = (close.x - rect.x - 12.0).max(0.0);
            let title = painter.elide(tab.display_title(), 13.0, title_max);
            painter.text(
                rect.x + 8.0,
                rect.y,
                rect.height,
                &title,
                13.0,
                if active || selected { TEXT } else { TEXT_DIM },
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
        painter.rounded(new_tab, R_TAB, BG_TAB_IDLE, 0.6);
        painter.text(
            new_tab.x + 6.0,
            new_tab.y,
            new_tab.height,
            "+",
            15.0,
            TEXT_DIM,
        );

        // Navigation buttons.
        let active = state.tabs.active();
        let can_back = active.is_some_and(|tab| tab.can_go_back);
        let can_forward = active.is_some_and(|tab| tab.can_go_forward);
        for index in 0..3 {
            let rect = button_rect(index);
            painter.rounded(rect, R_BUTTON, BG_BUTTON, 1.0);
        }
        painter.text(
            button_rect(0).x + 7.0,
            button_rect(0).y,
            button_rect(0).height,
            "‹",
            17.0,
            if can_back { TEXT } else { TEXT_FAINT },
        );
        painter.text(
            button_rect(1).x + 7.0,
            button_rect(1).y,
            button_rect(1).height,
            "›",
            17.0,
            if can_forward { TEXT } else { TEXT_FAINT },
        );
        painter.text(
            button_rect(2).x + 2.0,
            button_rect(2).y,
            button_rect(2).height,
            "⟳",
            15.0,
            TEXT,
        );

        // Address pill with focus ring, caret and selection.
        let address = address_rect(width);
        let focused = state.editing.is_some();
        painter.field(
            address,
            R_FIELD,
            if focused { BG_INPUT_EDIT } else { BG_INPUT },
            focused,
        );
        let (address_text, cursor, selection) = match state.editing {
            Some((text, cursor, selection)) => (text.to_owned(), Some(cursor), selection),
            None => (
                active.map_or_else(String::new, |tab| tab.display_url().to_owned()),
                None,
                None,
            ),
        };
        let address_inner_x = address.x + 10.0;
        let address_inner_width = (address.width - 20.0).max(0.0);
        if let Some(cursor) = cursor {
            if let Some(selection) = selection {
                painter.selection_span(
                    Rect {
                        x: address_inner_x,
                        y: address.y + 3.0,
                        width: address.width - 20.0,
                        height: address.height - 6.0,
                    },
                    &address_text,
                    selection,
                    14.0,
                );
            }
            let prefix_end = cursor.min(address_text.len());
            let prefix = address_text.get(..prefix_end).unwrap_or("");
            let cursor_x = address_inner_x + painter.measure(prefix, 14.0);
            painter.caret(
                cursor_x.min(address.x + address.width - 4.0),
                address.y + 4.0,
                address.height - 8.0,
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
            let placeholder = format!("Search {} or enter address", state.search_engine);
            painter.text(
                address_inner_x,
                address.y,
                address.height,
                &placeholder,
                14.0,
                TEXT_FAINT,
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
            painter.rounded(
                Rect {
                    x: 0.0,
                    y: CHROME_HEIGHT - 2.0,
                    width: (width * 0.35).max(24.0),
                    height: 2.0,
                },
                1.0,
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
            painter.rounded(
                rect,
                R_BUTTON,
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

        // Right chip zone: selection pill, group chips, or status chips.
        if !state.tab_selection.is_empty() {
            let pill = selection_pill_rect(width);
            painter.rounded(pill, R_CHIP, BG_INPUT, 1.0);
            let label = format!("{}", state.tab_selection.len());
            painter.text(pill.x + 10.0, pill.y, pill.height, &label, 12.0, TEXT_DIM);
            let buttons = selection_button_rects(pill);
            let labels = ["Group", "Ungroup", "Clear"];
            for (rect, label) in buttons.into_iter().zip(labels) {
                painter.rounded(rect, 6.0, BG_BUTTON, 1.0);
                let size = 11.0;
                let label_width = painter.measure(label, size);
                let text_x = rect.x + ((rect.width - label_width) * 0.5).max(2.0);
                painter.text(text_x, rect.y, rect.height, label, size, TEXT);
            }
        } else {
            let mut displayed = 0usize;
            let mut seen: Vec<u64> = Vec::new();
            for (_, group, _) in state.tab_groups {
                if seen.contains(group) {
                    continue;
                }
                seen.push(*group);
                if displayed >= 2 {
                    break;
                }
                let count = state
                    .tab_groups
                    .iter()
                    .filter(|(_, group_id, _)| group_id == group)
                    .count();
                let chip = group_chip_rect(width, displayed);
                if state.tab_drop_group == Some(*group) {
                    painter.rounded(inflate(chip, 2.0), R_CHIP + 2.0, ACCENT, 0.45);
                }
                painter.rounded(chip, R_CHIP, BG_INPUT, 1.0);
                let color = GROUP_COLORS[*group as usize % GROUP_COLORS.len()];
                painter.rounded(
                    Rect {
                        x: chip.x + 6.0,
                        y: chip.y + chip.height * 0.5 - 3.0,
                        width: 6.0,
                        height: 6.0,
                    },
                    3.0,
                    color,
                    1.0,
                );
                painter.text(
                    chip.x + 17.0,
                    chip.y,
                    chip.height,
                    &format!("{count}"),
                    11.0,
                    TEXT_DIM,
                );
                let close = group_chip_close_rect(chip);
                painter.text(close.x + 3.0, close.y, close.height, "×", 12.0, TEXT_DIM);
                displayed += 1;
            }
            if displayed == 0 {
                if let Some(percent) = state.zoom_percent {
                    let label = format!("{percent}%");
                    let rect = zoom_chip_rect(width);
                    painter.rounded(rect, R_CHIP, BG_INPUT, 1.0);
                    painter.text(rect.x + 6.0, rect.y, rect.height, &label, 11.0, TEXT_DIM);
                }
                if let Some((count, allowed)) = state.blocked {
                    let chip = blocked_chip_rect(width);
                    painter.rounded(chip, R_CHIP, BG_INPUT, 1.0);
                    let label = if allowed {
                        String::from("off")
                    } else if count == 0 {
                        String::from("blocked 0")
                    } else {
                        format!("blocked {count}")
                    };
                    painter.text(chip.x + 6.0, chip.y, chip.height, &label, 11.0, TEXT_DIM);
                    let clear = clear_site_chip_rect(width);
                    painter.rounded(clear, R_CHIP, BG_INPUT, 1.0);
                    painter.text(
                        clear.x + 6.0,
                        clear.y,
                        clear.height,
                        "clear",
                        11.0,
                        TEXT_DIM,
                    );
                }
            }
        }

        if let Some(status) = state.status {
            let max_width = (width - 220.0).clamp(80.0, 280.0);
            let visible = painter.elide(status, 12.0, max_width);
            let text_width = painter.measure(&visible, 12.0);
            let x = (width - 8.0 - text_width).max(8.0);
            painter.text(x, 0.0, TAB_STRIP_HEIGHT, &visible, 12.0, TEXT_DIM);
        }
    }

    // Centered panels with a dimmed backdrop.
    let has_modal = state.panel != Panel::None || state.dialog.is_some();
    if has_modal && !state.fullscreen {
        let alpha = if state.panel != Panel::None {
            0.34 * state.panel_progress
        } else {
            0.34
        };
        painter.rect(
            Rect {
                x: 0.0,
                y: 0.0,
                width,
                height,
            },
            BG_BACKDROP,
            alpha,
        );
    }

    if state.panel == Panel::Settings {
        painter.opacity = state.panel_progress;
        let panel = settings_rect(width, height);
        painter.rounded(panel, R_PANEL, BG_PANEL, 0.99);
        painter.text(
            panel.x + 12.0,
            panel.y + 4.0,
            PANEL_HEADER_HEIGHT,
            "Settings",
            13.0,
            TEXT,
        );
        let close = panel_close_rect(panel);
        painter.text(close.x + 4.0, close.y, close.height, "×", 13.0, TEXT_DIM);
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
            painter.rounded(rect, 6.0, BG_PANEL_ROW, 1.0);
            painter.row_text(rect, label, 12.0, TEXT, 6.0);
        }
        if let Some((field, text, cursor, selection)) = state.settings_editing {
            let input = settings_input_rect(width, height);
            painter.text(input.x, input.y - 16.0, 14.0, field, 11.0, TEXT_FAINT);
            painter.field(input, 7.0, BG_INPUT_EDIT, true);
            if let Some(selection) = selection {
                painter.selection_span(
                    Rect {
                        x: input.x + 8.0,
                        y: input.y + 3.0,
                        width: (input.width - 16.0).max(0.0),
                        height: input.height - 6.0,
                    },
                    text,
                    selection,
                    12.0,
                );
            }
            let prefix = text.get(..cursor.min(text.len())).unwrap_or("");
            let cursor_x = input.x + 8.0 + painter.measure(prefix, 12.0);
            painter.caret(
                cursor_x.min(input.x + input.width - 4.0),
                input.y + 3.0,
                input.height - 6.0,
            );
            let visible = painter.elide(text, 12.0, (input.width - 16.0).max(0.0));
            painter.text(input.x + 8.0, input.y, input.height, &visible, 12.0, TEXT);
        }
        painter.opacity = 1.0;
    }

    if let Some(panel) = panel_rect(width, height, state.panel) {
        painter.opacity = state.panel_progress;
        painter.rounded(panel, R_PANEL, BG_PANEL, 0.99);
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
            panel.x + 12.0,
            panel.y + 4.0,
            PANEL_HEADER_HEIGHT,
            title,
            13.0,
            TEXT,
        );
        let close = panel_close_rect(panel);
        painter.text(close.x + 4.0, close.y, close.height, "×", 13.0, TEXT_DIM);
        painter.rect(
            Rect {
                x: panel.x + 10.0,
                y: panel.y + PANEL_HEADER_HEIGHT,
                width: panel.width - 20.0,
                height: 1.0,
            },
            BG_PANEL_ROW,
            1.0,
        );
        if state.panel == Panel::Bookmarks {
            for (index, label) in ["Export", "Import"].iter().enumerate() {
                let button = Rect {
                    x: panel.x + panel.width - 134.0 + index as f32 * 78.0,
                    y: panel.y + 4.0,
                    width: 74.0,
                    height: PANEL_HEADER_HEIGHT - 8.0,
                };
                painter.rounded(button, 6.0, BG_PANEL_ROW, 1.0);
                painter.text(button.x + 10.0, button.y, button.height, label, 11.0, TEXT);
            }
        }
        if state.panel == Panel::History {
            let clear = history_clear_rect(panel);
            painter.rounded(clear, 6.0, BG_PANEL_ROW, 1.0);
            painter.text(clear.x + 10.0, clear.y, clear.height, "Clear", 11.0, TEXT);
        }
        match state.panel {
            Panel::Downloads => {
                if state.downloads.is_empty() {
                    painter.text(
                        panel.x + 12.0,
                        panel.y + PANEL_HEADER_HEIGHT + 6.0,
                        PANEL_ROW_HEIGHT,
                        "No downloads yet",
                        12.0,
                        TEXT_FAINT,
                    );
                }
                for (index, download) in state.downloads.iter().rev().take(5).enumerate() {
                    let row = download_row_rect(panel, index);
                    let name = std::path::Path::new(&download.path)
                        .file_name()
                        .and_then(|value| value.to_str())
                        .unwrap_or(&download.path);
                    let label = format!("{name}  {}", download_status_text(download));
                    let text_width = (row.width - 132.0).max(40.0);
                    let visible = painter.elide(&label, 12.0, text_width);
                    let color = match download.state {
                        0 => TEXT_DIM,
                        1 => TEXT,
                        _ => TEXT_FAINT,
                    };
                    painter.text(row.x + 4.0, row.y, row.height, &visible, 12.0, color);
                    match download.state {
                        0 => {
                            let cancel = download_primary_rect(row);
                            painter.rounded(cancel, 5.0, BG_BUTTON, 1.0);
                            painter.text(
                                cancel.x + 8.0,
                                cancel.y,
                                cancel.height,
                                "Cancel",
                                11.0,
                                TEXT,
                            );
                        }
                        1 => {
                            let open = download_primary_rect(row);
                            painter.rounded(open, 5.0, BG_BUTTON, 1.0);
                            painter.text(open.x + 13.0, open.y, open.height, "Open", 11.0, TEXT);
                            let folder = download_folder_rect(row);
                            painter.rounded(folder, 5.0, BG_BUTTON, 1.0);
                            painter.text(
                                folder.x + 8.0,
                                folder.y,
                                folder.height,
                                "Folder",
                                11.0,
                                TEXT,
                            );
                        }
                        _ => {}
                    }
                }
            }
            Panel::History | Panel::Bookmarks => {
                if state.panel == Panel::History {
                    let input = history_input_rect(panel);
                    painter.field(input, 7.0, BG_INPUT_EDIT, state.history_editing.is_some());
                    let (query, cursor, selection) = match state.history_editing {
                        Some((text, cursor, selection)) => (text, Some(cursor), selection),
                        None => (state.history_query, None, None),
                    };
                    if let Some(selection) = selection {
                        painter.selection_span(
                            Rect {
                                x: input.x + 8.0,
                                y: input.y + 3.0,
                                width: (input.width - 16.0).max(0.0),
                                height: input.height - 6.0,
                            },
                            query,
                            selection,
                            12.0,
                        );
                    }
                    if let Some(cursor) = cursor {
                        let prefix = query.get(..cursor.min(query.len())).unwrap_or("");
                        let cursor_x = input.x + 8.0 + painter.measure(prefix, 12.0);
                        painter.caret(
                            cursor_x.min(input.x + input.width - 4.0),
                            input.y + 3.0,
                            input.height - 6.0,
                        );
                    }
                    if query.is_empty() {
                        let placeholder =
                            painter.elide("Search history", 12.0, (input.width - 16.0).max(0.0));
                        painter.text(
                            input.x + 8.0,
                            input.y,
                            input.height,
                            &placeholder,
                            12.0,
                            TEXT_FAINT,
                        );
                    } else {
                        let visible = painter.elide(query, 12.0, (input.width - 16.0).max(0.0));
                        painter.text(input.x + 8.0, input.y, input.height, &visible, 12.0, TEXT);
                    }
                }
                let rows = match state.panel {
                    Panel::History => state.history,
                    _ => state.bookmarks,
                };
                if rows.is_empty() {
                    let empty = if state.panel == Panel::History
                        && !state.history_query.trim().is_empty()
                    {
                        "No matches"
                    } else {
                        "Nothing here yet"
                    };
                    let top = if state.panel == Panel::History {
                        panel.y + HISTORY_ROWS_TOP
                    } else {
                        panel.y + PANEL_HEADER_HEIGHT + 6.0
                    };
                    painter.text(
                        panel.x + 12.0,
                        top,
                        PANEL_ROW_HEIGHT,
                        empty,
                        12.0,
                        TEXT_FAINT,
                    );
                }
                let capacity = panel_row_capacity(state.panel);
                for (index, row) in rows.iter().take(capacity).enumerate() {
                    let row_rect = panel_row_rect(panel, state.panel, index);
                    if index % 2 == 1 {
                        painter.rounded(
                            Rect {
                                x: panel.x + 6.0,
                                y: row_rect.y,
                                width: panel.width - 12.0,
                                height: PANEL_ROW_HEIGHT,
                            },
                            6.0,
                            BG_PANEL_ROW,
                            0.55,
                        );
                    }
                    let label = if row.title.trim().is_empty() {
                        row.url.clone()
                    } else {
                        format!("{} — {}", row.title, row.url)
                    };
                    painter.row_text(row_rect, &label, 12.0, TEXT, 4.0);
                }
            }
            Panel::Ai => {
                let host_text = match state.host {
                    Some(host) if !host.is_empty() => format!("Host: {host}"),
                    _ => "Host: none".to_owned(),
                };
                painter.text(
                    panel.x + 12.0,
                    panel.y + 34.0,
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
                    panel.x + 12.0,
                    panel.y + 54.0,
                    20.0,
                    &rule_text,
                    12.0,
                    TEXT_DIM,
                );
                let input = ai_input_rect(width, height);
                painter.field(
                    input,
                    R_FIELD - 3.0,
                    BG_INPUT_EDIT,
                    state.ai_editing.is_some(),
                );
                let (prompt_text, cursor, selection) = match state.ai_editing {
                    Some((text, cursor, selection)) => (text.to_owned(), Some(cursor), selection),
                    None => (String::new(), None, None),
                };
                let inner_x = input.x + 8.0;
                let inner_width = (input.width - 16.0).max(0.0);
                if let Some(cursor) = cursor {
                    if let Some(selection) = selection {
                        painter.selection_span(
                            Rect {
                                x: inner_x,
                                y: input.y + 3.0,
                                width: (input.width - 16.0).max(0.0),
                                height: input.height - 6.0,
                            },
                            &prompt_text,
                            selection,
                            13.0,
                        );
                    }
                    let prefix = prompt_text
                        .get(..cursor.min(prompt_text.len()))
                        .unwrap_or("");
                    let cursor_x = inner_x + painter.measure(prefix, 13.0);
                    painter.caret(
                        cursor_x.min(input.x + input.width - 4.0),
                        input.y + 4.0,
                        input.height - 8.0,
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
                    painter.text(inner_x, input.y, input.height, &visible, 12.0, TEXT_FAINT);
                }
                for (index, label) in ["Generate", "Toggle", "Delete"].iter().enumerate() {
                    let button = ai_button_rect(width, height, index);
                    painter.rounded(button, 6.0, BG_BUTTON, 1.0);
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
                        if enabled { TEXT } else { TEXT_FAINT },
                    );
                }
                let help = if state.private {
                    "Private mode keeps rules and history out of SQLite"
                } else {
                    "CSS and JS are stored locally and applied on page load"
                };
                painter.text(
                    panel.x + 12.0,
                    panel.y + 152.0,
                    20.0,
                    help,
                    11.0,
                    TEXT_FAINT,
                );
            }
            Panel::PageAi | Panel::Settings | Panel::None => {}
        }
        painter.opacity = 1.0;
    }

    if let Some((_, prompt)) = state.permission.as_ref() {
        let rect = permission_rect(width);
        let (accept, deny) = banner_button_rects(rect);
        painter.rounded(rect, R_MENU, BG_HINT_SELECTED, 0.96);
        let label = if prompt.kind == 0 {
            format!("{} access request", permission_label(prompt.permissions))
        } else {
            permission_label(prompt.permissions).to_owned()
        };
        let origin = prompt.origin.as_str();
        let message = format!("{label}: {origin}");
        let visible = painter.elide(&message, 13.0, (deny.x - rect.x - 24.0).max(40.0));
        painter.text(rect.x + 10.0, rect.y, rect.height, &visible, 13.0, TEXT);
        painter.rounded(accept, 6.0, BG_INPUT, 1.0);
        painter.text(
            accept.x + 12.0,
            accept.y,
            accept.height,
            "Allow",
            12.0,
            TEXT,
        );
        painter.rounded(deny, 6.0, BG_INPUT, 1.0);
        painter.text(deny.x + 14.0, deny.y, deny.height, "Deny", 12.0, TEXT);
    }

    if let Some((query, cursor, selection, count, active)) = state.find {
        let bar = find_bar_rect(width);
        let close = find_close_rect(bar);
        painter.rounded(bar, R_MENU, BG_PANEL, 0.99);
        let input = find_input_rect(width);
        painter.field(input, 7.0, BG_INPUT_EDIT, true);
        if let Some(selection) = selection {
            painter.selection_span(
                Rect {
                    x: input.x + 8.0,
                    y: input.y + 2.0,
                    width: (input.width - 16.0).max(0.0),
                    height: input.height - 4.0,
                },
                query,
                selection,
                13.0,
            );
        }
        let prefix = query.get(..cursor.min(query.len())).unwrap_or("");
        let cursor_x = input.x + 8.0 + painter.measure(prefix, 13.0);
        painter.caret(
            cursor_x.min(input.x + input.width - 4.0),
            input.y + 3.0,
            input.height - 6.0,
        );
        let visible = painter.elide(query, 13.0, (input.width - 16.0).max(40.0));
        painter.text(input.x + 8.0, input.y, input.height, &visible, 13.0, TEXT);
        let counter = if count == 0 {
            String::from("0/0")
        } else {
            format!("{active}/{count}")
        };
        painter.text(
            find_counter_x(bar),
            bar.y,
            bar.height,
            &counter,
            12.0,
            TEXT_DIM,
        );
        for (rect, label) in [(find_prev_rect(bar), "‹"), (find_next_rect(bar), "›")] {
            painter.rounded(rect, 5.0, BG_BUTTON, 1.0);
            painter.text(rect.x + 7.0, rect.y, rect.height, label, 13.0, TEXT);
        }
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
        painter.rounded(menu, R_MENU, BG_PANEL, 0.99);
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
        painter.rounded(rect, R_PANEL, BG_PANEL, 0.99);
        let title = match dialog.kind {
            1 => "Confirm",
            2 => "Prompt",
            _ => "Alert",
        };
        painter.text(rect.x + 12.0, rect.y + 6.0, 20.0, title, 13.0, TEXT);
        let visible = painter.elide(&dialog.message, 12.0, (rect.width - 20.0).max(40.0));
        painter.text(rect.x + 12.0, rect.y + 28.0, 20.0, &visible, 12.0, TEXT);
        let visible = painter.elide(&dialog.origin, 11.0, (rect.width - 20.0).max(40.0));
        painter.text(rect.x + 12.0, rect.y + 46.0, 16.0, &visible, 11.0, TEXT_DIM);
        if dialog.kind == 2 {
            let input = Rect {
                x: rect.x + 12.0,
                y: rect.y + 66.0,
                width: rect.width - 24.0,
                height: 24.0,
            };
            painter.field(input, 7.0, BG_INPUT_EDIT, true);
            let visible = painter.elide(&dialog.text, 13.0, (rect.width - 40.0).max(40.0));
            painter.text(rect.x + 20.0, rect.y + 66.0, 24.0, &visible, 13.0, TEXT);
        }
        painter.rounded(accept, 6.0, BG_INPUT, 1.0);
        painter.text(accept.x + 20.0, accept.y, accept.height, "OK", 12.0, TEXT);
        if dialog.kind != 0 {
            painter.rounded(cancel, 6.0, BG_INPUT, 1.0);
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

    if state.crash_banner {
        let banner = crash_banner_rect(width);
        painter.rounded(banner, R_MENU, BG_HINT_SELECTED, 0.97);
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
            (crash_no_rect(banner), "Dismiss", BG_INPUT),
        ] {
            painter.rounded(rect, 6.0, hit_value, 1.0);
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
        painter.rounded(plaque, 6.0, BG_INPUT, 0.92);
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
        painter.rounded(panel, R_MENU, BG_PANEL, 0.97);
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
        painter.opacity = state.panel_progress;
        let panel = page_ai_rect(width, height);
        painter.rounded(panel, R_PANEL, BG_PANEL, 0.99);
        painter.text(
            panel.x + 12.0,
            panel.y + 4.0,
            PANEL_HEADER_HEIGHT,
            "AI page",
            13.0,
            TEXT,
        );
        let close = panel_close_rect(panel);
        painter.text(close.x + 4.0, close.y, close.height, "×", 13.0, TEXT_DIM);
        for (index, label) in ["Summarize", "Translate", "Ask"].iter().enumerate() {
            let rect = page_ai_mode_rect(panel, index);
            painter.rounded(
                rect,
                6.0,
                if view.mode == index as u8 {
                    ACCENT
                } else {
                    BG_PANEL_ROW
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
                panel.x + 12.0,
                panel.y + PANEL_HEADER_HEIGHT + 30.0,
                20.0,
                &painter.elide(&state_line, 12.0, panel.width - 20.0),
                12.0,
                TEXT_DIM,
            );
        }
        let answer_bottom = panel.y + panel.height - 70.0;
        let mut line_y = panel.y + PANEL_HEADER_HEIGHT + 54.0;
        let answer_color = if view.answer.starts_with("AI error:") {
            [0.95, 0.52, 0.48]
        } else {
            TEXT
        };
        for word in view.answer.split_whitespace() {
            if line_y >= answer_bottom {
                break;
            }
            let line = painter.elide(word, 12.0, panel.width - 20.0);
            painter.text(panel.x + 12.0, line_y, 16.0, &line, 12.0, answer_color);
            line_y += 16.0;
        }
        let input = page_ai_input_rect(panel);
        painter.field(input, R_FIELD - 3.0, BG_INPUT_EDIT, view.editing.is_some());
        let (question, cursor, selection) = match view.editing {
            Some((text, cursor, selection)) => (text.to_owned(), Some(cursor), selection),
            None => (String::new(), None, None),
        };
        if let Some(cursor) = cursor {
            if let Some(selection) = selection {
                painter.selection_span(
                    Rect {
                        x: input.x + 8.0,
                        y: input.y + 3.0,
                        width: (input.width - 16.0).max(0.0),
                        height: input.height - 6.0,
                    },
                    &question,
                    selection,
                    13.0,
                );
            }
            let prefix = question.get(..cursor.min(question.len())).unwrap_or("");
            let cursor_x = input.x + 8.0 + painter.measure(prefix, 13.0);
            painter.caret(
                cursor_x.min(input.x + input.width - 4.0),
                input.y + 4.0,
                input.height - 8.0,
            );
        }
        let visible = painter.elide(&question, 13.0, (input.width - 16.0).max(0.0));
        painter.text(input.x + 8.0, input.y, input.height, &visible, 13.0, TEXT);
        let submit = page_ai_submit_rect(panel);
        painter.rounded(submit, 6.0, BG_INPUT, 1.0);
        painter.text(submit.x + 6.0, submit.y, submit.height, "Run", 12.0, TEXT);
        let clear = page_ai_clear_rect(panel);
        painter.rounded(clear, 6.0, BG_BUTTON, 1.0);
        painter.text(clear.x + 6.0, clear.y, clear.height, "Clear", 12.0, TEXT);
        painter.opacity = 1.0;
    }

    let hint_rows = state.hints.len().min(MAX_HINTS);
    for index in 0..hint_rows {
        let Some(hit) = state.hints.get(index) else {
            break;
        };
        let address = address_rect(width);
        let selected = state.selected_hint == Some(index);
        let rect = Rect {
            x: address.x,
            y: CHROME_HEIGHT + 4.0 + index as f32 * HINT_HEIGHT,
            width: address.width,
            height: HINT_HEIGHT - 3.0,
        };
        painter.rounded(
            rect,
            6.0,
            if selected { BG_HINT_SELECTED } else { BG_HINT },
            0.99,
        );
        let label = if hit.title.trim().is_empty() {
            hit.url.clone()
        } else {
            format!("{} — {}", hit.title, hit.url)
        };
        painter.row_text(rect, &label, 13.0, TEXT, 8.0);
    }

    if let Some(tooltip) = state.tab_tooltip
        && !state.fullscreen
    {
        let lines: Vec<&str> = tooltip.split('\n').collect();
        let text_width = lines
            .iter()
            .map(|line| painter.measure(line, 12.0))
            .fold(0.0, f32::max);
        let tip_width = (text_width + 20.0).max(120.0);
        let tip_height = lines.len() as f32 * 17.0 + 12.0;
        let tip = tooltip_rect(width, height, state.cursor, tip_width, tip_height);
        painter.rounded(tip, R_MENU, BG_PANEL, 0.99);
        painter.rounded(inflate(tip, 1.0), R_MENU + 1.0, ACCENT, 0.28);
        for (index, line) in lines.iter().enumerate() {
            painter.text(
                tip.x + 10.0,
                tip.y + 6.0 + index as f32 * 17.0,
                16.0,
                line,
                12.0,
                if index == 0 { TEXT } else { TEXT_DIM },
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
        assert!(editor.selection().is_none());
        editor.insert_char('a');
        editor.backspace();
        assert_eq!(editor.text, "!");
        editor.left(false);
        editor.right(false);
        editor.insert_char('x');
        editor.home(false);
        editor.delete();
        assert_eq!(editor.text, "x");
        editor.insert_text("rust");
        assert_eq!(editor.text, "rustx");
        editor.end(false);
        editor.backspace();
        assert_eq!(editor.text, "rust");
    }

    #[test]
    fn editor_mouse_selection_replaces_and_copies() {
        let mut editor = Editor::new("hello world");
        editor.start_drag(6);
        editor.drag_to(11);
        assert_eq!(editor.selection(), Some((6, 11)));
        assert_eq!(editor.selected_text().as_deref(), Some("world"));
        assert_eq!(editor.copy().as_deref(), Some("world"));
        editor.insert_char('X');
        assert_eq!(editor.text, "hello X");
        assert!(editor.selection().is_none());
        editor.select_word_at(1);
        assert_eq!(editor.selection(), Some((0, 5)));
        editor.cut();
        assert_eq!(editor.text, " X");
        editor.set_cursor(0);
        editor.select_all();
        assert_eq!(editor.selection(), Some((0, 2)));
    }

    #[test]
    fn editor_shift_movement_extends_and_collapses() {
        let mut editor = Editor::new("abcd");
        editor.set_cursor(4);
        editor.left(true);
        editor.left(true);
        assert_eq!(editor.selection(), Some((2, 4)));
        editor.right(false);
        assert_eq!(editor.selection(), None);
        assert_eq!(editor.cursor, 4);
        editor.home(true);
        assert_eq!(editor.selection(), Some((0, 4)));
        editor.end(false);
        assert_eq!(editor.cursor, 4);
    }

    #[test]
    fn editor_index_at_matches_click_offsets() {
        let atlas = font::synthetic();
        let text = "one two";
        assert_eq!(editor_index_at(text, &atlas, 14.0, -5.0), 0);
        assert_eq!(editor_index_at(text, &atlas, 14.0, 10_000.0), text.len());
        let middle = editor_index_at(text, &atlas, 14.0, 20.0);
        assert!(middle <= text.len());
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
        let zone = ChromeZone::default();
        assert_eq!(
            hit_test(
                width,
                height,
                &tabs,
                0,
                false,
                zone,
                first_rect.x + 10.0,
                10.0
            ),
            Hit::Tab(first)
        );
        assert_eq!(
            hit_test(
                width,
                height,
                &tabs,
                0,
                false,
                zone,
                second_rect.x + 10.0,
                10.0
            ),
            Hit::Tab(second)
        );
        assert_eq!(
            hit_test(
                width,
                height,
                &tabs,
                0,
                false,
                zone,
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
                zone,
                new_tab_rect(width, 2).x + 4.0,
                10.0
            ),
            Hit::NewTab
        );
        assert_eq!(
            hit_test(width, height, &tabs, 0, false, zone, 12.0, 40.0),
            Hit::Back
        );
        assert_eq!(
            hit_test(width, height, &tabs, 0, false, zone, 44.0, 40.0),
            Hit::Forward
        );
        assert_eq!(
            hit_test(width, height, &tabs, 0, false, zone, 76.0, 40.0),
            Hit::Reload
        );
        assert_eq!(
            hit_test(width, height, &tabs, 0, false, zone, 200.0, 40.0),
            Hit::Address
        );
        assert_eq!(
            hit_test(
                width,
                height,
                &tabs,
                2,
                false,
                zone,
                200.0,
                CHROME_HEIGHT + 10.0
            ),
            Hit::Hint(0)
        );
        assert_eq!(
            hit_test(
                width,
                height,
                &tabs,
                2,
                false,
                zone,
                50.0,
                CHROME_HEIGHT + 10.0
            ),
            Hit::Page
        );
        assert_eq!(
            hit_test(
                width,
                height,
                &tabs,
                0,
                false,
                zone,
                200.0,
                CHROME_HEIGHT + 10.0
            ),
            Hit::Page
        );
        assert_eq!(
            hit_test(width, height, &tabs, 0, false, zone, -1.0, 10.0),
            Hit::None
        );
    }

    #[test]
    fn chip_zone_stays_clear_of_action_buttons() {
        let width = 1000.0;
        let clear = clear_site_chip_rect(width);
        let blocked = blocked_chip_rect(width);
        let zoom = zoom_chip_rect(width);
        let address = address_rect(width);
        let actions_start = action_button_rect(width, 0).x;
        assert!(clear.x + clear.width <= actions_start);
        assert!(blocked.x + blocked.width < clear.x);
        assert!(zoom.x + zoom.width < blocked.x);
        assert!(address.x + address.width < zoom.x);
        let centered = centered_rect(width, 700.0, 360.0, 262.0);
        assert!((centered.x - (width - centered.width) / 2.0).abs() < 0.01);
        assert_eq!(centered.width, 360.0);
    }

    #[test]
    fn selection_pill_and_group_chips_hit_test() {
        let width = 1000.0;
        let tabs = Tabs::new();
        let zone = ChromeZone {
            selection_count: 2,
            group_chips: &[],
        };
        let pill = selection_pill_rect(width);
        let buttons = selection_button_rects(pill);
        assert_eq!(
            hit_test(
                width,
                700.0,
                &tabs,
                0,
                false,
                zone,
                buttons[0].x + 4.0,
                buttons[0].y + 4.0
            ),
            Hit::GroupTabs
        );
        assert_eq!(
            hit_test(
                width,
                700.0,
                &tabs,
                0,
                false,
                zone,
                buttons[2].x + 4.0,
                buttons[2].y + 4.0
            ),
            Hit::ClearSelection
        );
        let zone = ChromeZone {
            selection_count: 0,
            group_chips: &[(7, 3)],
        };
        let chip = group_chip_rect(width, 0);
        let close = Rect {
            x: chip.x + chip.width - 18.0,
            y: chip.y + 5.0,
            width: 14.0,
            height: 12.0,
        };
        assert_eq!(
            hit_test(
                width,
                700.0,
                &tabs,
                0,
                false,
                zone,
                close.x + 6.0,
                close.y + 5.0
            ),
            Hit::GroupClose(7)
        );
    }

    #[test]
    fn tooltip_rect_is_clamped_into_window() {
        let tip = tooltip_rect(800.0, 600.0, (760.0, 580.0), 200.0, 80.0);
        assert!(tip.x >= 4.0 && tip.y >= 4.0);
        assert!(tip.x + tip.width <= 800.0);
        assert!(tip.y + tip.height <= 600.0);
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
            editing: Some(("example", 3, None)),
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
            history_query: "",
            history_editing: None,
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
            hover_tab: None,
            tab_selection: &[],
            tab_groups: &[],
            tab_tooltip: None,
            cursor: (0.0, 0.0),
            tab_offsets: &[],
            dragged_tab: None,
            tab_drop_group: None,
            panel_progress: 1.0,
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
    fn panels_open_centered_with_backdrop() {
        let atlas = font::synthetic();
        let mut tabs = Tabs::new();
        tabs.open("https://example.com/");
        let state = UiState {
            tabs: &tabs,
            editing: None,
            hints: &[],
            selected_hint: None,
            panel: Panel::Settings,
            downloads: &[],
            active_rule: None,
            host: None,
            ai_editing: None,
            ai_pending: false,
            private: false,
            status: None,
            permission: None,
            dialog: None,
            find: None,
            zoom_percent: None,
            history: &[],
            history_query: "",
            history_editing: None,
            bookmarks: &[],
            blocked: None,
            context: None,
            context_pos: (0.0, 0.0),
            fullscreen: false,
            page_ai: None,
            hover_url: None,
            crash_banner: false,
            diag: None,
            search_engine: "Google",
            ai_status: &[None, None, None],
            settings_editing: None,
            hover_tab: None,
            tab_selection: &[],
            tab_groups: &[],
            tab_tooltip: None,
            cursor: (0.0, 0.0),
            tab_offsets: &[],
            dragged_tab: None,
            tab_drop_group: None,
            panel_progress: 1.0,
        };
        let panel = settings_rect(1000.0, 700.0);
        assert!((panel.x - (1000.0 - panel.width) / 2.0).abs() < 0.01);
        assert!(panel.y > CHROME_HEIGHT);
        let scene = build(1000.0, 700.0, &atlas, &state);
        // Backdrop covers the full window with a large quad.
        assert!(
            scene
                .solids
                .iter()
                .any(|vertex| vertex[0] == -1.0 && vertex[1] == 1.0 && vertex[5] < 0.9)
        );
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
        let tabs = Tabs::new();
        let width = 1000.0;
        let height = 700.0;
        let downloads_x = action_button_rect(width, 0).x + 4.0;
        let ai_x = action_button_rect(width, 1).x + 4.0;
        let clear_x = action_button_rect(width, 2).x + 4.0;
        let y = TAB_STRIP_HEIGHT + 16.0;
        let zone = ChromeZone::default();
        assert_eq!(
            hit_test(width, height, &tabs, 0, false, zone, downloads_x, y),
            Hit::Downloads
        );
        assert_eq!(
            hit_test(width, height, &tabs, 0, false, zone, ai_x, y),
            Hit::AiPanel
        );
        assert_eq!(
            hit_test(width, height, &tabs, 0, false, zone, clear_x, y),
            Hit::ClearData
        );
        let download_rect = panel_rect(width, height, Panel::Downloads).unwrap_or(Rect {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
        });
        assert_eq!(
            panel_hit_test(
                width,
                height,
                Panel::Downloads,
                &[],
                download_rect.x + 10.0,
                download_rect.y + 10.0
            ),
            Some(Hit::None)
        );
        let ai_rect = panel_rect(width, height, Panel::Ai).unwrap_or(Rect {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
        });
        assert_eq!(
            panel_hit_test(
                width,
                height,
                Panel::Ai,
                &[],
                panel_close_rect(ai_rect).x + 2.0,
                panel_close_rect(ai_rect).y + 2.0
            ),
            Some(Hit::PanelClose)
        );
        let input = ai_input_rect(width, height);
        assert_eq!(
            panel_hit_test(width, height, Panel::Ai, &[], input.x + 2.0, input.y + 2.0),
            Some(Hit::AiPrompt)
        );
        let generate = ai_button_rect(width, height, 0);
        assert_eq!(
            panel_hit_test(
                width,
                height,
                Panel::Ai,
                &[],
                generate.x + 2.0,
                generate.y + 2.0
            ),
            Some(Hit::AiGenerate)
        );
        assert_eq!(
            panel_hit_test(width, height, Panel::Ai, &[], 900.0, CHROME_HEIGHT + 300.0),
            None
        );
    }

    #[test]
    fn download_status_text_covers_progress_speed_and_states() {
        let mut download = DownloadStatus {
            id: 1,
            path: "/tmp/file.bin".into(),
            state: 0,
            total: 1024,
            received: 512,
            speed: 2048,
        };
        assert_eq!(download_percent(&download), 50);
        assert_eq!(download_status_text(&download), "50%  2.0 KB/s");
        download.total = 0;
        assert_eq!(download_status_text(&download), "512 B  2.0 KB/s");
        download.speed = 0;
        assert_eq!(download_status_text(&download), "512 B  starting");
        download.state = 1;
        download.received = 2048;
        assert_eq!(download_status_text(&download), "complete (2.0 KB)");
        download.state = 2;
        assert_eq!(download_status_text(&download), "failed");
    }

    #[test]
    fn history_panel_search_and_clear_hit_testing() {
        let width = 1000.0;
        let height = 700.0;
        let panel = panel_rect(width, height, Panel::History).unwrap_or(Rect {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
        });
        let input = history_input_rect(panel);
        assert_eq!(
            panel_hit_test(
                width,
                height,
                Panel::History,
                &[],
                input.x + 4.0,
                input.y + 4.0
            ),
            Some(Hit::HistorySearch)
        );
        let clear = history_clear_rect(panel);
        assert_eq!(
            panel_hit_test(
                width,
                height,
                Panel::History,
                &[],
                clear.x + 4.0,
                clear.y + 4.0
            ),
            Some(Hit::HistoryClear)
        );
        let row = panel_row_rect(panel, Panel::History, 0);
        assert_eq!(
            panel_hit_test(width, height, Panel::History, &[], row.x + 4.0, row.y + 4.0),
            Some(Hit::HistoryRow(0))
        );
    }

    #[test]
    fn page_ai_clear_and_find_buttons_hit_test() {
        let width = 1000.0;
        let height = 700.0;
        let panel = page_ai_rect(width, height);
        let clear = page_ai_clear_rect(panel);
        assert_eq!(
            page_ai_hit_test(width, height, clear.x + 4.0, clear.y + 4.0),
            Some(Hit::PageAiClear)
        );
        let bar = find_bar_rect(width);
        let prev = find_prev_rect(bar);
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
                prev.x + 4.0,
                prev.y + 4.0
            ),
            Some(Hit::FindPrev)
        );
        let next = find_next_rect(bar);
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
                next.x + 4.0,
                next.y + 4.0
            ),
            Some(Hit::FindNext)
        );
    }

    #[test]
    fn download_panel_hit_targets_actions() {
        let width = 1000.0;
        let height = 700.0;
        let panel = panel_rect(width, height, Panel::Downloads).unwrap_or(Rect {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
        });
        let row = download_row_rect(panel, 0);
        let primary = download_primary_rect(row);
        let folder = download_folder_rect(row);
        let active = [DownloadStatus {
            id: 7,
            path: "/tmp/a.bin".into(),
            state: 0,
            total: 10,
            received: 1,
            speed: 0,
        }];
        assert_eq!(
            panel_hit_test(
                width,
                height,
                Panel::Downloads,
                &active,
                primary.x + 4.0,
                primary.y + 4.0
            ),
            Some(Hit::DownloadCancel(0))
        );
        let done = [DownloadStatus {
            id: 7,
            path: "/tmp/a.bin".into(),
            state: 1,
            total: 10,
            received: 10,
            speed: 0,
        }];
        assert_eq!(
            panel_hit_test(
                width,
                height,
                Panel::Downloads,
                &done,
                primary.x + 4.0,
                primary.y + 4.0
            ),
            Some(Hit::DownloadOpen(0))
        );
        assert_eq!(
            panel_hit_test(
                width,
                height,
                Panel::Downloads,
                &done,
                folder.x + 4.0,
                folder.y + 4.0
            ),
            Some(Hit::DownloadFolder(0))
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
            speed: 0,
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
