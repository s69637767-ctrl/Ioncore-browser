//! Thin safe-ish Rust boundary over the C ABI in `native/cef_shell`. All entry
//! points run on the process main thread, which is also the CEF UI thread when
//! external message pumping is enabled.
//!
//! The bridge owns the `ShellConsumer` and routes lease-protected accelerated
//! paints into the render worker. Any protocol violation or software paint is
//! reported as a fatal event instead of displaying unleased pixels.

use std::{
    cell::RefCell,
    collections::VecDeque,
    ffi::{CStr, CString, c_char, c_int, c_void},
    os::unix::ffi::OsStrExt,
    path::Path,
    sync::mpsc::SyncSender,
};

use ioncore_render::{PaintInfo, ShellConsumer, worker::Command};

const PET_VIEW: c_int = 0;

type SchedulePump = extern "C" fn(i64);
type OnAfterCreated = extern "C" fn(u64, u64);
type OnBeforeClose = extern "C" fn(u64);
type OnString = extern "C" fn(u64, *const c_char);
type OnLoading = extern "C" fn(u64, c_int, c_int, c_int);
type OnPaint = extern "C" fn(u64, c_int, *const c_void);
type OnDownload = extern "C" fn(u64, u64, c_int, u64, u64, *const c_char);
type OnCacheCleared = extern "C" fn();
type OnPermissionRequest = extern "C" fn(u64, u64, c_int, *const c_char, u32);
type OnPermissionDismissed = extern "C" fn(u64, u64);
type OnJsDialog = extern "C" fn(u64, u64, c_int, *const c_char, *const c_char, *const c_char);
type OnDevToolsResult = extern "C" fn(u64, *const c_char, *const c_char);
type OnTabMetrics = extern "C" fn(u64, u64, *const c_char);
type OnFindResult = extern "C" fn(u64, c_int, c_int, c_int);
type OnFilterCheck = extern "C" fn(*const c_char) -> c_int;
type OnRequestBlocked = extern "C" fn(u64);
type OnContextMenu = extern "C" fn(u64, *const c_char, *const c_char, *const c_char, c_int);
type OnAudioState = extern "C" fn(u64, c_int);
type OnFullscreen = extern "C" fn(u64, c_int);
type OnResult = extern "C" fn(u64, c_int);
type OnPageText = extern "C" fn(u64, *const c_char);
type OnStatus = extern "C" fn(u64, *const c_char);
type OnCpuPaint = extern "C" fn(u64, *const u8, c_int, c_int);
type OnTabPid = extern "C" fn(u64, c_int);
type OnNewtabCommand = extern "C" fn(*const c_char);

#[repr(C)]
struct Callbacks {
    schedule_pump: SchedulePump,
    on_after_created: OnAfterCreated,
    on_before_close: OnBeforeClose,
    on_address_change: OnString,
    on_title_change: OnString,
    on_loading_state: OnLoading,
    on_accelerated_paint: OnPaint,
    on_cpu_paint: OnCpuPaint,
    on_popup: OnString,
    on_download_update: OnDownload,
    on_cache_cleared: OnCacheCleared,
    on_permission_request: OnPermissionRequest,
    on_permission_dismissed: OnPermissionDismissed,
    on_js_dialog: OnJsDialog,
    on_js_dialog_closed: OnBeforeClose,
    on_devtools_result: OnDevToolsResult,
    on_find_result: OnFindResult,
    on_filter_check: OnFilterCheck,
    on_request_blocked: OnRequestBlocked,
    on_context_menu: OnContextMenu,
    on_audio_state: OnAudioState,
    on_fullscreen: OnFullscreen,
    on_pdf_result: OnResult,
    on_site_cleared: OnResult,
    on_page_text: OnPageText,
    on_status: OnStatus,
    on_tab_metrics: OnTabMetrics,
    on_tab_pid: OnTabPid,
    on_newtab_command: OnNewtabCommand,
}

unsafe extern "C" {
    fn ioncore_cef_execute_process(argc: c_int, argv: *mut *mut c_char) -> c_int;
    fn ioncore_cef_initialize(
        argc: c_int,
        argv: *mut *mut c_char,
        subprocess_path: *const c_char,
        cache_path: *const c_char,
        log_path: *const c_char,
        callbacks: *const Callbacks,
    ) -> c_int;
    fn ioncore_cef_do_message_loop_work();
    fn ioncore_cef_shutdown();
    fn ioncore_cef_create_browser(
        tag: u64,
        width: c_int,
        height: c_int,
        scale: f32,
        url: *const c_char,
    ) -> c_int;
    fn ioncore_cef_set_view(tag: u64, width: c_int, height: c_int, scale: f32);
    fn ioncore_cef_navigate(tag: u64, url: *const c_char);
    fn ioncore_cef_back(tag: u64);
    fn ioncore_cef_forward(tag: u64);
    fn ioncore_cef_reload(tag: u64);
    fn ioncore_cef_stop(tag: u64);
    fn ioncore_cef_close(tag: u64, force: c_int);
    fn ioncore_cef_set_hidden(tag: u64, hidden: c_int);
    fn ioncore_cef_set_focus(tag: u64, focus: c_int);
    fn ioncore_cef_mouse_move(tag: u64, x: c_int, y: c_int, modifiers: u32, leave: c_int);
    fn ioncore_cef_mouse_click(
        tag: u64,
        x: c_int,
        y: c_int,
        button: c_int,
        up: c_int,
        click_count: c_int,
        modifiers: u32,
    );
    fn ioncore_cef_mouse_wheel(tag: u64, x: c_int, y: c_int, dx: c_int, dy: c_int, modifiers: u32);
    fn ioncore_cef_key(
        tag: u64,
        event_type: c_int,
        modifiers: u32,
        windows_key_code: c_int,
        native_key_code: c_int,
        character: u16,
        unmodified_character: u16,
    );
    fn ioncore_cef_set_download_dir(directory: *const c_char) -> c_int;
    fn ioncore_cef_cancel_download(id: u64) -> c_int;
    fn ioncore_cef_ime_commit(tag: u64, text: *const u16, length: usize) -> c_int;
    fn ioncore_cef_execute_js(tag: u64, code: *const c_char) -> c_int;
    fn ioncore_cef_frame_action(tag: u64, action: c_int) -> c_int;
    fn ioncore_cef_clear_cache() -> c_int;
    fn ioncore_cef_permission_respond(tag: u64, prompt_id: u64, accept: c_int) -> c_int;
    fn ioncore_cef_js_dialog_respond(
        tag: u64,
        dialog_id: u64,
        accept: c_int,
        text: *const c_char,
    ) -> c_int;
    fn ioncore_cef_devtools_open(tag: u64) -> c_int;
    fn ioncore_cef_tab_metrics(tag: u64, seq: u64) -> c_int;
    fn ioncore_cef_request_pid(tag: u64) -> c_int;
    fn ioncore_cef_find(
        tag: u64,
        text: *const c_char,
        forward: c_int,
        match_case: c_int,
        find_next: c_int,
    );
    fn ioncore_cef_stop_find(tag: u64);
    fn ioncore_cef_set_zoom(tag: u64, level: f64);
    fn ioncore_cef_get_zoom(tag: u64) -> f64;
    fn ioncore_cef_set_audio_muted(tag: u64, mute: c_int);
    fn ioncore_cef_print_pdf(tag: u64, path: *const c_char);
    fn ioncore_cef_clear_site(tag: u64, url: *const c_char);
    fn ioncore_cef_request_text(tag: u64);
    fn ioncore_cef_invalidate(tag: u64);
    fn ioncore_cef_set_cpu_paint(disabled: c_int);
}

#[derive(Debug)]
pub enum BridgeEvent {
    CpuPaint {
        tag: u64,
        width: usize,
        height: usize,
        data: Vec<u8>,
    },
    Created {
        tag: u64,
        browser_id: u64,
    },
    Closed {
        tag: u64,
    },
    Address {
        tag: u64,
        url: String,
    },
    Title {
        tag: u64,
        title: String,
    },
    Loading {
        tag: u64,
        loading: bool,
        can_go_back: bool,
        can_go_forward: bool,
    },
    PaintAccepted {
        tag: u64,
    },
    Popup {
        tag: u64,
        url: String,
    },
    Download {
        tag: u64,
        id: u64,
        state: i32,
        total: u64,
        received: u64,
        path: String,
    },
    CacheCleared,
    PermissionRequest {
        tag: u64,
        prompt_id: u64,
        kind: i32,
        origin: String,
        permissions: u32,
    },
    PermissionDismissed {
        tag: u64,
        prompt_id: u64,
    },
    JsDialog {
        tag: u64,
        dialog_id: u64,
        dialog_type: i32,
        origin: String,
        message: String,
        default_text: String,
    },
    JsDialogClosed {
        tag: u64,
    },
    DevTools {
        tag: u64,
        result: Result<String, String>,
    },
    TabMetrics {
        tag: u64,
        seq: u64,
        data: String,
    },
    FindResult {
        tag: u64,
        count: u32,
        active: u32,
    },
    RequestBlocked {
        tag: u64,
    },
    ContextMenu {
        tag: u64,
        link: String,
        image: String,
        selection: String,
        editable: bool,
    },
    AudioState {
        tag: u64,
        playing: bool,
    },
    Fullscreen {
        tag: u64,
        fullscreen: bool,
    },
    PdfDone {
        tag: u64,
        ok: bool,
    },
    SiteCleared {
        tag: u64,
        ok: bool,
    },
    PageText {
        tag: u64,
        text: String,
    },
    Status {
        tag: u64,
        text: String,
    },
    TabPid {
        tag: u64,
        pid: i32,
    },
    NewtabCommand {
        query: String,
    },
    Failed {
        tag: u64,
        message: String,
    },
}

struct Bridge {
    consumer: ShellConsumer,
    sender: SyncSender<Command>,
    wake: Box<dyn Fn()>,
    events: VecDeque<BridgeEvent>,
    active_tag: u64,
    epoch: u64,
}

thread_local! {
    static BRIDGE: RefCell<Option<Bridge>> = const { RefCell::new(None) };
}

static CALLBACKS: Callbacks = Callbacks {
    schedule_pump,
    on_after_created,
    on_before_close,
    on_address_change,
    on_title_change,
    on_loading_state,
    on_accelerated_paint,
    on_cpu_paint,
    on_popup,
    on_download_update,
    on_cache_cleared,
    on_permission_request,
    on_permission_dismissed,
    on_js_dialog,
    on_js_dialog_closed,
    on_devtools_result,
    on_find_result,
    on_filter_check,
    on_request_blocked,
    on_context_menu,
    on_audio_state,
    on_fullscreen,
    on_pdf_result,
    on_site_cleared,
    on_page_text,
    on_status,
    on_tab_metrics,
    on_tab_pid,
    on_newtab_command,
};

fn push_event(event: BridgeEvent) {
    BRIDGE.with(|cell| {
        if let Ok(mut borrowed) = cell.try_borrow_mut()
            && let Some(bridge) = borrowed.as_mut()
        {
            bridge.events.push_back(event);
        }
    });
}

extern "C" fn schedule_pump(_delay_ms: i64) {
    BRIDGE.with(|cell| {
        if let Ok(borrowed) = cell.try_borrow()
            && let Some(bridge) = borrowed.as_ref()
        {
            (bridge.wake)();
        }
    });
}

extern "C" fn on_after_created(tag: u64, browser_id: u64) {
    push_event(BridgeEvent::Created { tag, browser_id });
}

extern "C" fn on_before_close(tag: u64) {
    push_event(BridgeEvent::Closed { tag });
}

extern "C" fn on_address_change(tag: u64, url: *const c_char) {
    push_event(BridgeEvent::Address {
        tag,
        url: callback_string(url),
    });
}

extern "C" fn on_title_change(tag: u64, title: *const c_char) {
    push_event(BridgeEvent::Title {
        tag,
        title: callback_string(title),
    });
}

extern "C" fn on_loading_state(
    tag: u64,
    loading: c_int,
    can_go_back: c_int,
    can_go_forward: c_int,
) {
    push_event(BridgeEvent::Loading {
        tag,
        loading: loading != 0,
        can_go_back: can_go_back != 0,
        can_go_forward: can_go_forward != 0,
    });
}

fn callback_string(pointer: *const c_char) -> String {
    if pointer.is_null() {
        return String::new();
    }
    // SAFETY: CEF passes a NUL-terminated string valid for the duration of
    // this callback; the C string is copied before returning.
    unsafe { CStr::from_ptr(pointer) }
        .to_string_lossy()
        .into_owned()
}

extern "C" fn on_accelerated_paint(tag: u64, element_type: c_int, info: *const c_void) {
    if info.is_null() {
        push_event(BridgeEvent::Failed {
            message: "CEF accelerated paint info was null".into(),
            tag,
        });
        return;
    }
    // SAFETY: the C ABI passes a live `cef_accelerated_paint_info_t` whose
    // layout and size are asserted by `PaintInfo` for this callback only.
    let info = unsafe { &*(info as *const PaintInfo) };
    BRIDGE.with(|cell| {
        let Ok(mut borrowed) = cell.try_borrow_mut() else {
            return;
        };
        let Some(bridge) = borrowed.as_mut() else {
            return;
        };
        if element_type != PET_VIEW || tag != bridge.active_tag {
            if let Err(error) = bridge.consumer.skip(info) {
                bridge.events.push_back(BridgeEvent::Failed {
                    tag,
                    message: format!("CEF skipped paint lease violation: {error}"),
                });
            }
            return;
        }
        let epoch = bridge.epoch;
        let sender = bridge.sender.clone();
        let outcome = bridge
            .consumer
            .paint(info, epoch, |command| sender.try_send(command).is_ok());
        match outcome {
            Ok(true) => bridge.events.push_back(BridgeEvent::PaintAccepted { tag }),
            Ok(false) => {}
            Err(error) => bridge.events.push_back(BridgeEvent::Failed {
                tag,
                message: format!("CEF accelerated paint rejected: {error}"),
            }),
        }
    });
}

extern "C" fn on_cpu_paint(tag: u64, buffer: *const u8, width: c_int, height: c_int) {
    let (width, height) = (width.max(0) as usize, height.max(0) as usize);
    let expected = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(4));
    let data = match (buffer.is_null(), expected) {
        (false, Some(expected)) => {
            // SAFETY: CEF owns a live BGRA buffer of width*height*4 bytes for
            // this callback only; copy it out before returning.
            unsafe { std::slice::from_raw_parts(buffer, expected) }.to_vec()
        }
        _ => Vec::new(),
    };
    push_event(BridgeEvent::CpuPaint {
        tag,
        width,
        height,
        data,
    });
}

extern "C" fn on_popup(tag: u64, url: *const c_char) {
    push_event(BridgeEvent::Popup {
        tag,
        url: callback_string(url),
    });
}

extern "C" fn on_download_update(
    tag: u64,
    id: u64,
    state: c_int,
    total: u64,
    received: u64,
    path: *const c_char,
) {
    push_event(BridgeEvent::Download {
        tag,
        id,
        state,
        total,
        received,
        path: callback_string(path),
    });
}

extern "C" fn on_cache_cleared() {
    push_event(BridgeEvent::CacheCleared);
}

extern "C" fn on_permission_request(
    tag: u64,
    prompt_id: u64,
    kind: c_int,
    origin: *const c_char,
    permissions: u32,
) {
    push_event(BridgeEvent::PermissionRequest {
        tag,
        prompt_id,
        kind,
        origin: callback_string(origin),
        permissions,
    });
}

extern "C" fn on_permission_dismissed(tag: u64, prompt_id: u64) {
    push_event(BridgeEvent::PermissionDismissed { tag, prompt_id });
}

extern "C" fn on_js_dialog(
    tag: u64,
    dialog_id: u64,
    dialog_type: c_int,
    origin: *const c_char,
    message: *const c_char,
    default_text: *const c_char,
) {
    push_event(BridgeEvent::JsDialog {
        tag,
        dialog_id,
        dialog_type,
        origin: callback_string(origin),
        message: callback_string(message),
        default_text: callback_string(default_text),
    });
}

extern "C" fn on_js_dialog_closed(tag: u64) {
    push_event(BridgeEvent::JsDialogClosed { tag });
}

extern "C" fn on_filter_check(host: *const c_char) -> c_int {
    // SAFETY: CEF passes a live NUL-terminated string for this callback.
    let Some(host) = (unsafe { CStr::from_ptr(host) })
        .to_str()
        .ok()
        .filter(|host| !host.is_empty())
    else {
        return 0;
    };
    i32::from(crate::shell::filter::decide(&host.to_ascii_lowercase()).blocked)
}

extern "C" fn on_request_blocked(tag: u64) {
    push_event(BridgeEvent::RequestBlocked { tag });
}

extern "C" fn on_context_menu(
    tag: u64,
    link: *const c_char,
    image: *const c_char,
    selection: *const c_char,
    editable: c_int,
) {
    let text = |raw: *const c_char| -> String {
        // SAFETY: CEF guarantees live NUL-terminated strings for this callback.
        unsafe { CStr::from_ptr(raw) }
            .to_str()
            .unwrap_or_default()
            .to_owned()
    };
    push_event(BridgeEvent::ContextMenu {
        tag,
        link: text(link),
        image: text(image),
        selection: text(selection),
        editable: editable != 0,
    });
}

extern "C" fn on_audio_state(tag: u64, playing: c_int) {
    push_event(BridgeEvent::AudioState {
        tag,
        playing: playing != 0,
    });
}

extern "C" fn on_fullscreen(tag: u64, fullscreen: c_int) {
    push_event(BridgeEvent::Fullscreen {
        tag,
        fullscreen: fullscreen != 0,
    });
}

extern "C" fn on_pdf_result(tag: u64, ok: c_int) {
    push_event(BridgeEvent::PdfDone { tag, ok: ok != 0 });
}

extern "C" fn on_site_cleared(tag: u64, ok: c_int) {
    push_event(BridgeEvent::SiteCleared { tag, ok: ok != 0 });
}

extern "C" fn on_page_text(tag: u64, text: *const c_char) {
    let text = if text.is_null() {
        String::new()
    } else {
        // SAFETY: CEF passes a live NUL-terminated string for this callback.
        unsafe { CStr::from_ptr(text) }
            .to_str()
            .unwrap_or_default()
            .to_owned()
    };
    push_event(BridgeEvent::PageText { tag, text });
}

extern "C" fn on_status(tag: u64, text: *const c_char) {
    let text = if text.is_null() {
        String::new()
    } else {
        // SAFETY: CEF passes a live NUL-terminated string for this callback.
        unsafe { CStr::from_ptr(text) }
            .to_str()
            .unwrap_or_default()
            .to_owned()
    };
    push_event(BridgeEvent::Status { tag, text });
}

extern "C" fn on_find_result(tag: u64, count: c_int, active: c_int, _final: c_int) {
    push_event(BridgeEvent::FindResult {
        tag,
        count: u32::try_from(count).unwrap_or(0),
        active: u32::try_from(active).unwrap_or(0),
    });
}

extern "C" fn on_devtools_result(tag: u64, url: *const c_char, error: *const c_char) {
    // SAFETY: the callback contract is a live NUL-terminated C string; reading
    // only the first byte distinguishes empty from non-empty payloads.
    let result = if url.is_null() || unsafe { *url } != 0 {
        Ok(callback_string(url))
    } else {
        Err(callback_string(error))
    };
    push_event(BridgeEvent::DevTools { tag, result });
}

extern "C" fn on_tab_metrics(tag: u64, seq: u64, data: *const c_char) {
    let data = if data.is_null() {
        String::new()
    } else {
        // SAFETY: CEF passes a live NUL-terminated string for this callback.
        unsafe { CStr::from_ptr(data) }
            .to_str()
            .unwrap_or_default()
            .to_owned()
    };
    push_event(BridgeEvent::TabMetrics { tag, seq, data });
}

extern "C" fn on_tab_pid(tag: u64, pid: c_int) {
    push_event(BridgeEvent::TabPid { tag, pid });
}

extern "C" fn on_newtab_command(query: *const c_char) {
    push_event(BridgeEvent::NewtabCommand {
        query: callback_string(query),
    });
}

fn cstring(text: &str) -> Option<CString> {
    CString::new(text).ok()
}

fn path_cstring(path: &Path) -> Option<CString> {
    CString::new(path.as_os_str().as_bytes()).ok()
}

fn process_argv() -> Option<(Vec<CString>, Vec<*mut c_char>)> {
    let mut strings = Vec::new();
    for argument in std::env::args_os() {
        strings.push(CString::new(argument.as_bytes()).ok()?);
    }
    let pointers = strings
        .iter()
        .map(|string| string.as_ptr().cast_mut())
        .collect::<Vec<_>>();
    Some((strings, pointers))
}

/// Runs CEF subprocess dispatch. Returns `Some(exit_code)` when this process is
/// a CEF helper and must exit immediately without opening a window.
pub fn execute_process() -> Option<i32> {
    let (_strings, mut pointers) = process_argv()?;
    let argc = c_int::try_from(pointers.len()).ok()?;
    // SAFETY: `pointers` is a live NUL-terminated argv array for the call.
    let code = unsafe { ioncore_cef_execute_process(argc, pointers.as_mut_ptr()) };
    (code >= 0).then_some(code)
}

/// Installs the Rust DoH hook and initializes CEF with the browser callbacks.
/// The hook must already be installed in this process before calling.
pub fn initialize(subprocess_path: &Path, cache_path: &Path, log_path: &Path) -> bool {
    let Some(subprocess) = path_cstring(subprocess_path) else {
        return false;
    };
    let Some(cache) = path_cstring(cache_path) else {
        return false;
    };
    let Some(log) = path_cstring(log_path) else {
        return false;
    };
    let Some((_strings, mut pointers)) = process_argv() else {
        return false;
    };
    let Some(argc) = c_int::try_from(pointers.len()).ok() else {
        return false;
    };
    // SAFETY: all strings and argv pointers stay live for this call; the
    // callback table is a process-static with the exact C ABI layout.
    let result = unsafe {
        ioncore_cef_initialize(
            argc,
            pointers.as_mut_ptr(),
            subprocess.as_ptr(),
            cache.as_ptr(),
            log.as_ptr(),
            &CALLBACKS,
        )
    };
    result != 0
}

pub fn do_work() {
    // SAFETY: called on the main/UI thread during the winit event loop.
    unsafe { ioncore_cef_do_message_loop_work() };
}

pub fn shutdown() {
    // SAFETY: called once on the main/UI thread after every browser reported
    // OnBeforeClose and the event loop has finished pumping.
    unsafe { ioncore_cef_shutdown() };
}

/// Installs the callback bridge context for the current main thread.
pub fn install(sender: SyncSender<Command>, wake: Box<dyn Fn()>) {
    BRIDGE.with(|cell| {
        *cell.borrow_mut() = Some(Bridge {
            consumer: ShellConsumer::new(),
            sender,
            wake,
            events: VecDeque::new(),
            active_tag: 0,
            epoch: 0,
        });
    });
}

/// Drops the callback bridge after `shutdown`; later callbacks become no-ops.
pub fn detach() {
    BRIDGE.with(|cell| {
        cell.borrow_mut().take();
    });
}

pub fn set_active(tag: u64) {
    BRIDGE.with(|cell| {
        if let Ok(mut borrowed) = cell.try_borrow_mut()
            && let Some(bridge) = borrowed.as_mut()
        {
            bridge.active_tag = tag;
        }
    });
}

pub fn set_epoch(epoch: u64) {
    BRIDGE.with(|cell| {
        if let Ok(mut borrowed) = cell.try_borrow_mut()
            && let Some(bridge) = borrowed.as_mut()
        {
            bridge.epoch = epoch;
        }
    });
}

pub fn take_events() -> Vec<BridgeEvent> {
    BRIDGE.with(|cell| {
        let Ok(mut borrowed) = cell.try_borrow_mut() else {
            return Vec::new();
        };
        let Some(bridge) = borrowed.as_mut() else {
            return Vec::new();
        };
        bridge.events.drain(..).collect()
    })
}

/// Polls producer receipts and confirms quarantined frames retired by an older
/// render device epoch. Never blocks the UI thread.
pub fn poll() {
    BRIDGE.with(|cell| {
        if let Ok(mut borrowed) = cell.try_borrow_mut()
            && let Some(bridge) = borrowed.as_mut()
        {
            bridge.consumer.poll();
            let _ = bridge.consumer.confirm_retired(bridge.epoch);
        }
    });
}

pub fn counts() -> (u64, u64, u64) {
    BRIDGE.with(|cell| {
        if let Ok(borrowed) = cell.try_borrow()
            && let Some(bridge) = borrowed.as_ref()
        {
            bridge.consumer.counts()
        } else {
            (0, 0, 0)
        }
    })
}

pub fn outstanding() -> usize {
    BRIDGE.with(|cell| {
        if let Ok(borrowed) = cell.try_borrow()
            && let Some(bridge) = borrowed.as_ref()
        {
            bridge.consumer.outstanding()
        } else {
            0
        }
    })
}

pub fn create_browser(tag: u64, width: i32, height: i32, scale: f32, url: &str) -> bool {
    let Some(url) = cstring(url) else {
        return false;
    };
    // SAFETY: url is a live NUL-terminated string for the duration of the call.
    unsafe { ioncore_cef_create_browser(tag, width, height, scale, url.as_ptr()) != 0 }
}

pub fn set_view(tag: u64, width: i32, height: i32, scale: f32) {
    // SAFETY: pure scalar C ABI call on the UI thread.
    unsafe { ioncore_cef_set_view(tag, width, height, scale) };
}

pub fn navigate(tag: u64, url: &str) {
    let Some(url) = cstring(url) else {
        return;
    };
    // SAFETY: url is a live NUL-terminated string for the duration of the call.
    unsafe { ioncore_cef_navigate(tag, url.as_ptr()) };
}

pub fn back(tag: u64) {
    // SAFETY: pure scalar C ABI call on the UI thread.
    unsafe { ioncore_cef_back(tag) };
}

pub fn forward(tag: u64) {
    // SAFETY: pure scalar C ABI call on the UI thread.
    unsafe { ioncore_cef_forward(tag) };
}

pub fn reload(tag: u64) {
    // SAFETY: pure scalar C ABI call on the UI thread.
    unsafe { ioncore_cef_reload(tag) };
}

pub fn stop(tag: u64) {
    // SAFETY: pure scalar C ABI call on the UI thread.
    unsafe { ioncore_cef_stop(tag) };
}

pub fn close(tag: u64, force: bool) {
    // SAFETY: pure scalar C ABI call on the UI thread.
    unsafe { ioncore_cef_close(tag, force as c_int) };
}

pub fn set_hidden(tag: u64, hidden: bool) {
    // SAFETY: pure scalar C ABI call on the UI thread.
    unsafe { ioncore_cef_set_hidden(tag, hidden as c_int) };
}

pub fn set_focus(tag: u64, focus: bool) {
    // SAFETY: pure scalar C ABI call on the UI thread.
    unsafe { ioncore_cef_set_focus(tag, focus as c_int) };
}

pub fn mouse_move(tag: u64, x: i32, y: i32, modifiers: u32, leave: bool) {
    // SAFETY: pure scalar C ABI call on the UI thread.
    unsafe { ioncore_cef_mouse_move(tag, x, y, modifiers, leave as c_int) };
}

pub fn mouse_click(
    tag: u64,
    x: i32,
    y: i32,
    button: i32,
    up: bool,
    click_count: i32,
    modifiers: u32,
) {
    // SAFETY: pure scalar C ABI call on the UI thread.
    unsafe {
        ioncore_cef_mouse_click(tag, x, y, button, up as c_int, click_count, modifiers);
    };
}

pub fn mouse_wheel(tag: u64, x: i32, y: i32, dx: i32, dy: i32, modifiers: u32) {
    // SAFETY: pure scalar C ABI call on the UI thread.
    unsafe { ioncore_cef_mouse_wheel(tag, x, y, dx, dy, modifiers) };
}

pub const KEY_RAWKEYDOWN: i32 = 0;
pub const KEY_KEYUP: i32 = 2;
pub const KEY_CHAR: i32 = 3;

pub fn key(
    tag: u64,
    event_type: i32,
    modifiers: u32,
    windows_key_code: i32,
    character: u16,
    unmodified_character: u16,
) {
    // SAFETY: pure scalar C ABI call on the UI thread; native key code is 0
    // because the bridge reports Windows virtual-key codes.
    unsafe {
        ioncore_cef_key(
            tag,
            event_type,
            modifiers,
            windows_key_code,
            0,
            character,
            unmodified_character,
        );
    };
}

pub fn set_download_dir(directory: &Path) -> bool {
    let Some(directory) = path_cstring(directory) else {
        return false;
    };
    // SAFETY: the path is a live NUL-terminated string for the call.
    unsafe { ioncore_cef_set_download_dir(directory.as_ptr()) != 0 }
}

/// Cancels an active download by its CEF item id. Returns `false` when the
/// download is unknown or already finished.
pub fn cancel_download(id: u64) -> bool {
    // SAFETY: pure scalar C ABI call on the UI thread.
    unsafe { ioncore_cef_cancel_download(id) != 0 }
}

/// Commits composed text (UTF-16, BMP and astral) through the OSR IME path.
pub fn ime_commit(tag: u64, text: &str) -> bool {
    let units = text.encode_utf16().collect::<Vec<u16>>();
    if units.is_empty() {
        return false;
    }
    // SAFETY: the UTF-16 buffer is live for the duration of the call and the
    // bridge copies it into the IME commit before returning.
    unsafe { ioncore_cef_ime_commit(tag, units.as_ptr(), units.len()) != 0 }
}

pub fn execute_js(tag: u64, code: &str) -> bool {
    let Some(code) = cstring(code) else {
        return false;
    };
    // SAFETY: code is a live NUL-terminated UTF-8 string for the call.
    unsafe { ioncore_cef_execute_js(tag, code.as_ptr()) != 0 }
}

pub const FRAME_COPY: i32 = 0;
pub const FRAME_CUT: i32 = 1;
pub const FRAME_PASTE: i32 = 2;
pub const FRAME_SELECT_ALL: i32 = 3;

pub fn frame_action(tag: u64, action: i32) -> bool {
    // SAFETY: pure scalar C ABI call on the UI thread.
    unsafe { ioncore_cef_frame_action(tag, action) != 0 }
}

pub fn clear_cache() -> bool {
    // SAFETY: called on the main/UI thread after CEF initialization.
    unsafe { ioncore_cef_clear_cache() != 0 }
}

/// Requests DevTools for a browser tag. Returns `false` when remote debugging
/// is unavailable, in which case `on_devtools_result` will not fire.
pub fn devtools_open(tag: u64) -> bool {
    // SAFETY: `ioncore_cef_devtools_open` is a plain C call on the UI thread.
    let ok = unsafe { ioncore_cef_devtools_open(tag) };
    ok != 0
}

/// Requests `Performance.getMetrics` for a browser tag via DevTools. The
/// answer arrives as `BridgeEvent::TabMetrics`. Returns `false` when the
/// browser is gone or DevTools is unavailable.
pub fn tab_metrics(tag: u64, seq: u64) -> bool {
    // SAFETY: `ioncore_cef_tab_metrics` is a plain C call on the UI thread.
    let ok = unsafe { ioncore_cef_tab_metrics(tag, seq) };
    ok != 0
}

/// Asks the renderer of a browser tag for its process id. The answer arrives
/// as `BridgeEvent::TabPid`. Returns `false` when the browser or frame is gone.
pub fn request_pid(tag: u64) -> bool {
    // SAFETY: `ioncore_cef_request_pid` is a plain C call on the UI thread.
    unsafe { ioncore_cef_request_pid(tag) != 0 }
}

/// Runs find-in-page on a browser tag; empty text stops finding.
pub fn find(tag: u64, text: &str, forward: bool, find_next: bool) -> bool {
    let Some(text) = cstring(text) else {
        return false;
    };
    // SAFETY: text is a live NUL-terminated UTF-8 string for the call.
    unsafe {
        ioncore_cef_find(
            tag,
            text.as_ptr(),
            i32::from(forward),
            0,
            i32::from(find_next),
        )
    };
    true
}

/// Stops find-in-page and clears the highlighted selection.
pub fn stop_find(tag: u64) {
    // SAFETY: pure scalar C ABI call on the UI thread.
    unsafe { ioncore_cef_stop_find(tag) };
}

pub fn print_pdf(tag: u64, path: &str) -> bool {
    let Some(path) = cstring(path) else {
        return false;
    };
    // SAFETY: path is a live NUL-terminated UTF-8 string for the call.
    unsafe { ioncore_cef_print_pdf(tag, path.as_ptr()) };
    true
}

pub fn clear_site(tag: u64, url: &str) -> bool {
    let Some(url) = cstring(url) else {
        return false;
    };
    // SAFETY: url is a live NUL-terminated UTF-8 string for the call.
    unsafe { ioncore_cef_clear_site(tag, url.as_ptr()) };
    true
}

/// Selects the software OnPaint path for browsers created afterwards.
pub fn set_cpu_paint(disabled: bool) {
    // SAFETY: pure scalar C ABI call on the UI thread.
    unsafe { ioncore_cef_set_cpu_paint(i32::from(disabled)) };
}

pub fn invalidate(tag: u64) {
    // SAFETY: pure scalar C ABI call on the UI thread.
    unsafe { ioncore_cef_invalidate(tag) };
}

pub fn request_text(tag: u64) {
    // SAFETY: pure scalar C ABI call on the UI thread.
    unsafe { ioncore_cef_request_text(tag) };
}

pub fn set_audio_muted(tag: u64, mute: bool) {
    // SAFETY: pure scalar C ABI call on the UI thread.
    unsafe { ioncore_cef_set_audio_muted(tag, i32::from(mute)) };
}

pub fn set_zoom(tag: u64, level: f64) {
    // SAFETY: pure scalar C ABI call on the UI thread.
    unsafe { ioncore_cef_set_zoom(tag, level) };
}

pub fn get_zoom(tag: u64) -> f64 {
    // SAFETY: pure scalar C ABI call on the UI thread.
    unsafe { ioncore_cef_get_zoom(tag) }
}

pub fn permission_respond(tag: u64, prompt_id: u64, accept: bool) -> bool {
    // SAFETY: pure scalar C ABI call on the UI thread.
    unsafe { ioncore_cef_permission_respond(tag, prompt_id, accept as c_int) != 0 }
}

pub fn js_dialog_respond(tag: u64, dialog_id: u64, accept: bool, text: &str) -> bool {
    let Some(text) = cstring(text) else {
        return false;
    };
    // SAFETY: the text is a live NUL-terminated string for the call.
    unsafe { ioncore_cef_js_dialog_respond(tag, dialog_id, accept as c_int, text.as_ptr()) != 0 }
}
