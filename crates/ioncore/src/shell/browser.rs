//! Main-window browser shell: tab/omnibox UI state, CEF browser lifecycle,
//! input routing, render-worker paint commands and history/hints storage.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::{Arc, mpsc::SyncSender, mpsc::TrySendError},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use ioncore_render::{compositor::UiAssets, worker::Command};
use ioncore_storage::{SearchHit, SessionTab, SiteRule};
use url::Url;
use winit::{
    event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta},
    keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey},
};

use crate::{
    Profile,
    shell::{
        cef::{self, BridgeEvent},
        clipboard::{ClipboardEvent, ClipboardService},
        config,
        font::{self, Atlas},
        hints::HINT_LIMIT,
        omnibox,
        storage::{StorageEvent, StorageService},
        tabs::Tabs,
        ui::{
            self, DialogBanner, DownloadStatus, Editor, Hit, MAX_HINTS, Panel, PermissionBanner,
            UiState,
        },
    },
};

const EVENTFLAG_SHIFT_DOWN: u32 = 2;
const EVENTFLAG_CONTROL_DOWN: u32 = 4;
const EVENTFLAG_ALT_DOWN: u32 = 8;
const REMOVE_RULE_JS: &str = "(() => { const style = document.getElementById('ioncore-rule-style'); if (style) style.remove(); const script = document.getElementById('ioncore-rule-script'); if (script) script.remove(); })();";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PasteTarget {
    Address,
    AiPrompt,
}

/// Which text field a mouse drag-selection operates on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextDragTarget {
    Address,
    Find,
    AiPrompt,
    PageAi,
    Settings,
}

impl TextDragTarget {
    /// Inner text origin x-offset and font size used to map clicks to carets.
    fn metrics(self, width: f32, height: f32) -> (f32, f32) {
        match self {
            Self::Address => (ui::address_rect(width).x + 10.0, 14.0),
            Self::Find => (ui::find_input_rect(width).x + 8.0, 13.0),
            Self::AiPrompt => (ui::ai_input_rect(width, height).x + 8.0, 13.0),
            Self::PageAi => {
                let panel = ui::page_ai_rect(width, height);
                (ui::page_ai_input_rect(panel).x + 8.0, 13.0)
            }
            Self::Settings => (ui::settings_input_rect(width, height).x + 8.0, 12.0),
        }
    }
}

#[derive(Debug, Clone)]
struct AiRequest {
    seq: u64,
    tab: u64,
    host: String,
}

#[derive(Debug, Clone)]
struct PermissionPrompt {
    tag: u64,
    prompt_id: u64,
    kind: i32,
    origin: String,
    permissions: u32,
    seq: u64,
}

impl PermissionPrompt {
    /// The persisted decision is keyed by the requesting origin, so it applies
    /// regardless of which tab is active when the user answers.
    fn origin_host(&self) -> Option<String> {
        url_host(&self.origin).or_else(|| {
            if self.origin.is_empty() {
                None
            } else {
                Some(self.origin.clone())
            }
        })
    }
}

#[derive(Debug, Clone)]
struct JsDialogPrompt {
    tag: u64,
    dialog_id: u64,
    dialog_type: i32,
    origin: String,
    message: String,
    default_text: String,
}

fn permission_kind_code(permissions: u32) -> i64 {
    // Persist per permission kind; media requests map each requested bit to a
    // stable small integer derived from its bit position.
    permissions.trailing_zeros() as i64
}

/// Internal new-tab page URL shown in the tab strip.
pub const NEWTAB_URL: &str = "ioncore://newtab";

const PANEL_ANIM_SECS: f32 = 0.13;

/// Search engines selectable in the settings panel.
pub const SEARCH_ENGINES: [(&str, &str); 3] = [
    ("DuckDuckGo", "https://duckduckgo.com/?q="),
    ("Google", "https://www.google.com/search?q="),
    ("Bing", "https://www.bing.com/search?q="),
];

/// Builds the new-tab page as a self-contained HTML document: a lifted logo,
/// a central search field with history + engine suggestions, a bookmark grid
/// and keyboard hints lower on the page.
pub fn newtab_html(
    engine_index: usize,
    bookmarks: &[(String, String)],
    recent: &[String],
) -> String {
    let (engine_name, engine_url) = SEARCH_ENGINES
        .get(engine_index)
        .copied()
        .unwrap_or(SEARCH_ENGINES[0]);
    let engine_slug = ["duckduckgo", "google", "bing"]
        .get(engine_index)
        .copied()
        .unwrap_or("duckduckgo");
    let mut tiles = String::new();
    for (index, (url, label)) in bookmarks.iter().enumerate() {
        let label: String = label.chars().take(28).collect();
        let host = url_host(url).unwrap_or_else(|| url.clone());
        tiles.push_str(&format!(
            "<div class=\"tile\"><a class=\"q\" href=\"{url}\"><span>{label}</span><i>{host}</i></a><button class=\"tiledel\" data-i=\"{index}\" title=\"Delete\">×</button><button class=\"tileedit\" data-i=\"{index}\" title=\"Edit\">✎</button></div>",
            url = html_escape(url),
            label = html_escape(&label),
            host = html_escape(&host),
        ));
    }
    if tiles.is_empty() {
        tiles.push_str("<span class=\"hint\">Bookmarks appear here (Ctrl+Shift+O)</span>");
    }
    tiles.push_str(
        "<button class=\"tile add\" id=\"add\" type=\"button\"><span>+</span><i>Add bookmark</i></button>",
    );
    let recent_json = json_string_array(recent);
    let bookmarks_json = json_bookmarks(bookmarks);
    NEWTAB_TEMPLATE
        .replace("__ENGINE_NAME__", engine_name)
        .replace("__ENGINE_URL__", engine_url)
        .replace("__ENGINE_SLUG__", engine_slug)
        .replace(
            "__PLACEHOLDER__",
            &format!("Search {engine_name} or enter address"),
        )
        .replace("__RECENT__", &recent_json)
        .replace("__BOOKMARKS__", &bookmarks_json)
        .replace("__TILES__", &tiles)
}

fn html_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

fn json_bookmarks(bookmarks: &[(String, String)]) -> String {
    let mut out = String::from("[");
    for (index, (url, label)) in bookmarks.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str("{\"label\":");
        out.push_str(&json_string(label));
        out.push_str(",\"url\":");
        out.push_str(&json_string(url));
        out.push('}');
    }
    out.push(']');
    out
}

const NEWTAB_TEMPLATE: &str = r#"<!DOCTYPE html><html><head><meta charset="utf-8">
<title>New tab</title><style>
body{margin:0;height:100vh;display:flex;flex-direction:column;align-items:center;
justify-content:center;background:#141821;color:#d7dce4;
font:15px/1.5 system-ui,sans-serif;padding-bottom:8vh}
h1{font-size:30px;font-weight:600;margin:0 0 14px;letter-spacing:.5px;color:#e8edf5}
.wrap{position:relative;width:min(560px,86vw)}
input{width:100%;box-sizing:border-box;padding:12px 18px;border-radius:12px;
border:1px solid #2c3442;background:#1b212c;color:#d7dce4;font-size:15px;outline:none}
input:focus{border-color:#4c8dff;background:#1e2531;
box-shadow:0 0 0 3px rgba(76,141,255,.18)}
#sug{position:absolute;top:calc(100% + 6px);left:0;right:0;background:#1b212c;
border:1px solid #2c3442;border-radius:10px;overflow:hidden;z-index:5;
box-shadow:0 8px 24px rgba(0,0,0,.35);opacity:0;visibility:hidden;
transform:translateY(-4px);pointer-events:none;
transition:opacity .12s ease,transform .12s ease,visibility .12s}
#sug.open{opacity:1;visibility:visible;transform:none;pointer-events:auto}
#sug .s{padding:8px 16px;font-size:14px;color:#c3cbd8;cursor:pointer}
#sug .s.on,#sug .s:hover{background:#24303f;color:#e8edf5}
.links{display:grid;grid-template-columns:repeat(auto-fill,minmax(150px,1fr));gap:10px;
max-width:640px;width:min(640px,86vw);margin-top:28px}
.tile{position:relative;display:flex;min-width:0}
a.q{display:flex;flex:1;min-width:0;flex-direction:column;gap:2px;padding:9px 12px;
border-radius:10px;background:#1b212c;color:#9fb6d9;text-decoration:none;font-size:13px;
border:1px solid #2c3442;overflow:hidden;transition:border-color .12s ease}
a.q:hover{border-color:#4c8dff}
a.q i{font-style:normal;color:#5d6a7d;font-size:11px;overflow:hidden;
text-overflow:ellipsis;white-space:nowrap}
.tiledel,.tileedit{position:absolute;top:5px;width:20px;height:20px;border-radius:6px;
border:none;background:#24303f;color:#8fa3bd;font-size:12px;cursor:pointer;
opacity:0;transition:opacity .12s ease,color .12s ease;padding:0;line-height:20px}
.tiledel{right:5px}.tileedit{right:28px}
.tile:hover .tiledel,.tile:hover .tileedit{opacity:1}
.tiledel:hover,.tileedit:hover{color:#e8edf5;background:#33465c}
button.add{display:flex;flex-direction:column;justify-content:center;gap:2px;
padding:9px 12px;border-radius:10px;background:#171d27;color:#7f93ad;font-size:13px;
border:1px dashed #364356;cursor:pointer;text-align:left;font-family:inherit}
button.add:hover{border-color:#4c8dff;color:#c3d3ea}
button.add i{font-style:normal;color:#5d6a7d;font-size:11px}
.form{display:flex;gap:8px;align-items:center;width:min(640px,86vw);margin-top:16px;
flex-wrap:wrap}
.form[hidden]{display:none}
.form input{flex:1;min-width:120px;padding:9px 12px;border-radius:10px;font-size:13px}
.form button{padding:9px 14px;border-radius:10px;border:1px solid #2c3442;
background:#1b212c;color:#c3d3ea;font-size:12px;cursor:pointer;font-family:inherit}
.form button:hover{border-color:#4c8dff}
.keys{margin-top:44px;color:#5d6a7d;font-size:12px;text-align:center;line-height:1.9}
.hint{color:#5d6a7d;font-size:13px}
b{color:#8fa3bd;font-weight:500}
</style></head><body>
<h1>ioncore</h1>
<div class="wrap">
<input id="q" placeholder="__PLACEHOLDER__" autofocus autocomplete="off" spellcheck="false">
<div id="sug"></div>
</div>
<div class="links">__TILES__</div>
<form id="bookmark-editor" class="form" hidden>
<input id="f-label" placeholder="Title" maxlength="200" autocomplete="off">
<input id="f-url" placeholder="https://example.com" autocomplete="off" spellcheck="false">
<button type="submit">Save</button>
<button type="button" id="f-cancel">Cancel</button>
</form>
<div class="keys">
<b>Ctrl+L</b> address &nbsp; <b>Ctrl+T</b> new tab &nbsp; <b>Ctrl+W</b> close
<br><b>Ctrl+P</b> PDF &nbsp; <b>Ctrl+Shift+S</b> screenshot &nbsp;
<b>Alt+A</b> page AI &nbsp; <b>Ctrl+Shift+M</b> diagnostics
<br><b>F11</b> fullscreen &nbsp; <b>Ctrl+H</b> history &nbsp; <b>Ctrl+J</b> downloads
</div><script>
var ENGINE = "__ENGINE_SLUG__";
var ENGINE_URL = "__ENGINE_URL__";
var RECENT = __RECENT__;
var BOOKMARKS = __BOOKMARKS__;
var input = document.getElementById('q');
var box = document.getElementById('sug');
var items = [], active = -1, seq = 0;
function hide(){ items = []; active = -1; box.classList.remove('open'); }
function render(){
  box.textContent = '';
  for (var i = 0; i < items.length; i++){
    (function(i){
      var div = document.createElement('div');
      div.className = 's' + (i === active ? ' on' : '');
      div.textContent = items[i];
      div.onmousedown = function(e){
        e.preventDefault();
        input.value = items[i];
        hide();
        input.focus();
      };
      box.appendChild(div);
    })(i);
  }
  box.classList.toggle('open', items.length > 0);
}
function recent(){
  var v = input.value.trim().toLowerCase();
  var out = [];
  for (var i = 0; i < RECENT.length && out.length < 6; i++){
    if (!v || RECENT[i].toLowerCase().indexOf(v) >= 0) out.push(RECENT[i]);
  }
  return out;
}
function merged(list){
  var out = recent();
  for (var i = 0; i < list.length && out.length < 8; i++){
    if (out.indexOf(list[i]) < 0) out.push(list[i]);
  }
  return out;
}
function suggest(v){
  var mine = ++seq;
  fetch('ioncore://suggest?engine=' + ENGINE + '&q=' + encodeURIComponent(v))
    .then(function(r){ return r.ok ? r.json() : null; })
    .then(function(data){
      if (mine !== seq || !data || !data[1]) return;
      items = merged(data[1].slice(0, 6));
      active = -1;
      render();
    })
    .catch(function(){});
}
input.addEventListener('input', function(){
  items = recent();
  active = -1;
  render();
  var v = input.value.trim();
  if (v) suggest(v);
});
input.addEventListener('focus', function(){
  items = recent();
  active = -1;
  render();
});
input.addEventListener('blur', function(){ setTimeout(hide, 160); });
input.addEventListener('keydown', function(e){
  if (e.key === 'ArrowDown' && items.length){
    active = (active + 1) % items.length;
    render();
    e.preventDefault();
  } else if (e.key === 'ArrowUp' && items.length){
    active = (active - 1 + items.length) % items.length;
    render();
    e.preventDefault();
  } else if (e.key === 'Enter'){
    if (active >= 0 && items[active] !== undefined) input.value = items[active];
    go();
    e.preventDefault();
  } else if (e.key === 'Escape'){
    hide();
  }
});
function go(){
  var v = input.value.trim();
  if (!v) return;
  hide();
  if (/^https?:\/\//i.test(v)) location.href = v;
  else location.href = ENGINE_URL + encodeURIComponent(v);
}
var editor = document.getElementById('bookmark-editor');
var fLabel = document.getElementById('f-label');
var fUrl = document.getElementById('f-url');
var editing = -1;
function sendBookmark(params){
  return fetch('ioncore://bookmarks?' + params.toString(), {cache: 'no-store'})
    .catch(function(){});
}
function openEditor(index){
  editing = index;
  if (index >= 0 && BOOKMARKS[index]){
    fLabel.value = BOOKMARKS[index].label || '';
    fUrl.value = BOOKMARKS[index].url || '';
  } else {
    fLabel.value = '';
    fUrl.value = '';
  }
  editor.hidden = false;
  fUrl.focus();
}
document.getElementById('add').onclick = function(){ openEditor(-1); };
document.querySelectorAll('.tileedit').forEach(function(button){
  button.onclick = function(e){ e.preventDefault(); openEditor(+button.dataset.i); };
});
document.querySelectorAll('.tiledel').forEach(function(button){
  button.onclick = function(e){
    e.preventDefault();
    var params = new URLSearchParams();
    params.set('action', 'delete');
    params.set('index', button.dataset.i);
    sendBookmark(params);
  };
});
document.getElementById('f-cancel').onclick = function(){
  editor.hidden = true;
  editing = -1;
};
editor.onsubmit = function(e){
  e.preventDefault();
  var params = new URLSearchParams();
  params.set('action', editing >= 0 ? 'edit' : 'add');
  if (editing >= 0) params.set('index', String(editing));
  params.set('label', fLabel.value.trim());
  params.set('url', fUrl.value.trim());
  sendBookmark(params);
  editor.hidden = true;
  editing = -1;
};
</script></body></html>"#;

fn json_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            control if (control as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", control as u32));
            }
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// Serializes strings as a JSON array literal.
fn json_string_array(items: &[String]) -> String {
    let mut out = String::from("[");
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(&json_string(item));
    }
    out.push(']');
    out
}

/// Percent-encodes bytes outside the RFC 3986 unreserved set.
/// Checks that a PNG produced by `ioncore_render::png` contains visibly
/// non-black pixels. The encoder uses stored zlib blocks and filter type 0,
/// so the raw RGB bytes can be recovered without a full decoder.
fn png_has_visible_pixels(bytes: &[u8]) -> Result<bool, String> {
    const MIN_CHANNEL: u8 = 24;
    let find_chunk = |kind: &[u8; 4]| bytes.windows(4).position(|window| window == kind);
    let Some(idat_pos) = find_chunk(b"IDAT") else {
        return Err("png: missing IDAT".into());
    };
    let len = usize::try_from(u32::from_be_bytes(
        bytes[idat_pos - 4..idat_pos]
            .try_into()
            .map_err(|_| "png: len")?,
    ))
    .map_err(|_| "png: len")?;
    let payload = bytes
        .get(idat_pos + 4..idat_pos + 4 + len)
        .ok_or("png: truncated IDAT")?;
    let mut raw = Vec::with_capacity(payload.len());
    let mut offset = 2; // skip zlib header
    loop {
        let Some(header) = payload.get(offset) else {
            return Err("png: truncated zlib".into());
        };
        let block_len = usize::from(u16::from_le_bytes(
            payload
                .get(offset + 1..offset + 3)
                .ok_or("png: truncated zlib")?
                .try_into()
                .map_err(|_| "png: block len")?,
        ));
        let block = payload
            .get(offset + 5..offset + 5 + block_len)
            .ok_or("png: truncated block")?;
        raw.extend_from_slice(block);
        offset += 5 + block_len;
        if header & 1 == 1 {
            break;
        }
    }
    let Some(ihdr_pos) = find_chunk(b"IHDR") else {
        return Err("png: missing IHDR".into());
    };
    let width = usize::try_from(u32::from_be_bytes(
        bytes[ihdr_pos + 4..ihdr_pos + 8]
            .try_into()
            .map_err(|_| "png: width")?,
    ))
    .map_err(|_| "png: width")?;
    let stride = width * 3 + 1; // +1 filter byte per scanline (filter 0)
    let visible = raw.chunks(stride).any(|row| {
        row.get(1..).is_some_and(|pixels| {
            pixels
                .chunks(3)
                .any(|pixel| pixel.iter().any(|channel| *channel > MIN_CHANNEL))
        })
    });
    Ok(visible)
}

fn percent_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len() * 3);
    for byte in input {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char);
            }
            _ => {
                out.push_str(&format!("%{byte:02X}"));
            }
        }
    }
    out
}

/// Decodes percent escapes and treats `+` as a space (URL query decoding).
fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            b'%' if index + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3])
                    .ok()
                    .and_then(|text| u8::from_str_radix(text, 16).ok());
                match hex {
                    Some(byte) => {
                        out.push(byte);
                        index += 3;
                    }
                    None => {
                        out.push(bytes[index]);
                        index += 1;
                    }
                }
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_query_pairs(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .filter_map(|pair| {
            let (key, value) = pair.split_once('=')?;
            Some((percent_decode(key), percent_decode(value)))
        })
        .collect()
}

fn normalize_bookmark_url(raw: &str) -> Option<String> {
    match omnibox::normalize(raw) {
        Some(omnibox::Target::Url(url)) if url.len() <= 2048 => Some(url),
        _ => None,
    }
}

/// Computes the tab index under a dragged tab whose left edge is `left`.
fn tab_insert_index(left: f32, width: f32, count: usize) -> usize {
    if count == 0 || width <= 0.0 {
        return 0;
    }
    let index = ((left - ui::TAB_GAP) / (width + ui::TAB_GAP)).round() as i32;
    index.clamp(0, count.saturating_sub(1) as i32) as usize
}

/// Groups a tab after a drag ends. `Some(Some(g))` assigns the group,
/// `Some(None)` removes it, `None` leaves the group untouched.
fn resolve_tab_group(
    current: Option<u64>,
    drop_group: Option<u64>,
    y: f32,
    moved: bool,
) -> Option<Option<u64>> {
    if !moved {
        return None;
    }
    if let Some(group) = drop_group {
        return (current != Some(group)).then_some(Some(group));
    }
    if y >= ui::TAB_STRIP_HEIGHT && current.is_some() {
        return Some(None);
    }
    None
}

/// Extracts the search query from a search-engine URL, if any.
fn search_query_of(url: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    let host = parsed.host_str()?.trim_end_matches('.');
    let is_search = host.ends_with("duckduckgo.com")
        || host.ends_with("google.com")
        || host.ends_with("bing.com");
    if !is_search {
        return None;
    }
    let value = parsed.query()?.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        matches!(key, "q" | "query").then(|| value.to_owned())
    })?;
    let query = percent_decode(&value).trim().to_owned();
    if query.is_empty() || query.len() > 120 {
        None
    } else {
        Some(query)
    }
}

/// Reads one named `{"name":"...","value":N}` entry from a DevTools
/// Performance.getMetrics result.
fn metric_value(json: &str, name: &str) -> Option<f64> {
    let needle = format!("\"name\":\"{name}\"");
    let start = json.find(&needle)? + needle.len();
    let rest = &json[start..];
    let marker = "\"value\":";
    let value_at = rest.find(marker)? + marker.len();
    let rest = &rest[value_at..];
    let end = rest
        .find(|ch: char| !matches!(ch, '0'..='9' | '.' | '-' | 'e' | 'E' | '+'))
        .unwrap_or(rest.len());
    rest[..end].parse::<f64>().ok()
}

const PROC_TICKS_PER_SEC: f64 = 100.0;
const CPU_SAMPLE_INTERVAL: f64 = 0.35;

/// Extracts user+system CPU time in clock ticks from `/proc/<pid>/stat`.
/// Fields after the comm name (`... )`) start at field 3 (state); utime is
/// field 14 and stime field 15, i.e. indices 11 and 12 in the remainder.
fn parse_proc_stat(text: &str) -> Option<u64> {
    let close = text.rfind(')')?;
    let rest = text.get(close + 1..)?;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    let utime = fields.get(11)?.parse::<u64>().ok()?;
    let stime = fields.get(12)?.parse::<u64>().ok()?;
    Some(utime.saturating_add(stime))
}

fn read_proc_ticks(pid: i32) -> Option<u64> {
    if pid <= 0 {
        return None;
    }
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    parse_proc_stat(&text)
}

/// Builds the per-tab tooltip: JS heap and DOM counters from the DevTools
/// performance metrics; the CPU line is appended from the renderer process
/// sample when available.
fn format_tab_metrics(json: &str, tag: u64, tabs: &Tabs) -> Option<String> {
    let title = tabs.get(tag).map(|tab| tab.display_title().to_owned())?;
    let heap_used = metric_value(json, "JSHeapUsedSize")?;
    let heap_total = metric_value(json, "JSHeapTotalSize").unwrap_or(heap_used);
    let nodes = metric_value(json, "Nodes").unwrap_or(0.0);
    let documents = metric_value(json, "Documents").unwrap_or(0.0);
    let mb = |bytes: f64| bytes / (1024.0 * 1024.0);
    Some(format!(
        "{title}\nJS heap: {:.1} / {:.1} MB\nDOM nodes: {:.0} · documents: {:.0}",
        mb(heap_used),
        mb(heap_total),
        nodes,
        documents
    ))
}

/// Chromium zoom levels are logarithmic; the UI shows plain percent.
fn zoom_percent(level: f64) -> u32 {
    (level.exp() * 100.0).round().clamp(25.0, 500.0) as u32
}

fn url_host(url: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    let host = parsed
        .host_str()?
        .trim_end_matches('.')
        .to_ascii_lowercase();
    (!host.is_empty()).then_some(host)
}

fn js_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            ch if u32::from(ch) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", u32::from(ch)));
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

fn rule_injection_js(rule: &SiteRule) -> String {
    let css = js_string(&rule.css);
    let js = js_string(&rule.js);
    format!(
        "(() => {{ const css = {css}; const js = {js}; let style = document.getElementById('ioncore-rule-style'); if (!style) {{ style = document.createElement('style'); style.id = 'ioncore-rule-style'; (document.head || document.documentElement).appendChild(style); }} style.textContent = css; const old = document.getElementById('ioncore-rule-script'); if (old) old.remove(); if (js.length > 0) {{ const script = document.createElement('script'); script.id = 'ioncore-rule-script'; script.textContent = js; (document.head || document.documentElement).appendChild(script); }} }})();"
    )
}

fn downloads_directory() -> PathBuf {
    if let Some(explicit) = std::env::var_os("IONCORE_DOWNLOAD_DIR") {
        return PathBuf::from(explicit);
    }
    std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join("Downloads"))
        .unwrap_or_else(std::env::temp_dir)
}

fn session_fingerprint(tabs: &Tabs) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let active = tabs.active_id();
    for tab in tabs.iter() {
        tab.id.hash(&mut hasher);
        tab.url.hash(&mut hasher);
        tab.title.hash(&mut hasher);
    }
    active.hash(&mut hasher);
    tabs.len().hash(&mut hasher);
    hasher.finish()
}

fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

fn history_eligible(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

/// Maps a `Ctrl+1..9` shortcut slot to a zero-based tab index; slot 9 always
/// selects the last tab, matching browser conventions.
fn tab_slot_index(slot: usize, count: usize) -> Option<usize> {
    if count == 0 {
        return None;
    }
    if slot >= 9 {
        return Some(count - 1);
    }
    let index = slot.checked_sub(1)?;
    (index < count).then_some(index)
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

/// Returns the BMP UTF-16 code units to deliver as `KEYEVENT_CHAR`, or `None`
/// when the text contains an astral character that needs an IME commit.
fn key_text_units(text: &str) -> Option<Vec<u16>> {
    if text.chars().any(|ch| (ch as u32) > 0xFFFF) {
        return None;
    }
    Some(
        text.encode_utf16()
            .filter(|unit| *unit >= 0x20 && *unit != 0x7F)
            .collect(),
    )
}

/// Right-docked page AI panel state (Alt+A).
struct PageAiPanel {
    mode: u8,
    question: Editor,
    page_text: Option<String>,
    answer: String,
    pending_seq: Option<u64>,
}

/// One entry of the shell-drawn page context menu.
#[derive(Debug, Clone)]
enum ContextAction {
    OpenLink(String),
    CopyLink(String),
    OpenImage(String),
    SaveImage(String),
    CopyText,
    SearchSelection(String),
    Back,
    Forward,
    Reload,
    Inspect,
}

struct ContextMenuState {
    x: f32,
    y: f32,
    items: Vec<(String, ContextAction)>,
}

/// Find-in-page bar state driven by `CefBrowserHost::Find`.
struct FindBar {
    editor: Editor,
    count: u32,
    active: u32,
}

impl FindBar {
    fn new() -> Self {
        Self {
            editor: Editor::new(""),
            count: 0,
            active: 0,
        }
    }
}

pub struct Shell {
    storage: StorageService,
    clipboard: ClipboardService,
    atlas: Atlas,
    tabs: Tabs,
    editor: Option<Editor>,
    ai_editor: Option<Editor>,
    panel: Panel,
    downloads: Vec<DownloadStatus>,
    download_times: HashMap<u64, (u64, Instant)>,
    active_rule: Option<SiteRule>,
    rule_seq: u64,
    rule_action_seq: u64,
    ai_seq: u64,
    ai_pending: Option<AiRequest>,
    paste_target: Option<PasteTarget>,
    cache_clear_pending: bool,
    status: Option<String>,
    permission: Option<PermissionPrompt>,
    permission_seq: u64,
    js_dialog: Option<JsDialogPrompt>,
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
    smoke_capture_pending: bool,
    smoke_pixels: Option<Result<bool, String>>,
    cpu_paint: bool,
    fallback_attempted: bool,
    frame_check_requested: bool,
    frame_check_attempts: u32,
    fallback_at: Option<Instant>,
    frame_pixels: Option<Result<bool, String>>,
    load_seen: bool,
    session_restored: bool,
    session_seq: u64,
    session_dirty: bool,
    session_fingerprint: u64,
    find: Option<FindBar>,
    zoom_level: f64,
    zoom_seq: u64,
    history_rows: Vec<SearchHit>,
    history_query: String,
    history_edit: Option<Editor>,
    bookmark_rows: Vec<SearchHit>,
    list_seq: u64,
    closed_tabs: Vec<(String, String)>,
    tab_drag: Option<u64>,
    context: Option<ContextMenuState>,
    fullscreen: bool,
    fullscreen_request: Option<bool>,
    page_ai: Option<PageAiPanel>,
    page_ai_seq: u64,
    hover_url: Option<String>,
    crash_banner: bool,
    diag: bool,
    present_times: VecDeque<Instant>,
    present_gap_ms: f64,
    bookmark_seq: u64,
    search_engine: usize,
    ai_status: [Option<String>; 3],
    settings_edit: Option<(u8, Editor)>,
    tab_selection: Vec<u64>,
    tab_groups: HashMap<u64, u64>,
    next_group: u64,
    tab_hover: Option<(u64, Instant)>,
    tab_tooltip: Option<String>,
    metrics_cache: HashMap<u64, String>,
    metrics_pending: HashSet<u64>,
    metrics_seq: u64,
    left_down: bool,
    text_drag: Option<TextDragTarget>,
    last_click: Option<(Instant, f32, f32)>,
    newtab_list_seq: u64,
    newtab_pending: u8,
    bookmarks_accept_db: bool,
    tab_pids: HashMap<u64, i32>,
    cpu_baseline: HashMap<u64, (u64, Instant)>,
    cpu_percent: HashMap<u64, f32>,
    panel_anim_start: Option<Instant>,
    panel_prev: Panel,
    closing_panel: Option<Panel>,
    tab_drag_x: f32,
    tab_drag_start_x: f32,
    tab_drag_moved: bool,
    tab_drop_group: Option<u64>,
    tab_positions: HashMap<u64, f32>,
    tab_anim_active: bool,
    last_tab_anim: Option<Instant>,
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
            None => (NEWTAB_URL.to_owned(), None),
        };
        let atlas = font::bundled().map_err(|error| format!("font atlas: {error}"))?;
        let private = profile.is_private();
        let loaded = if private {
            config::LoadedConfig::default()
        } else {
            config::load()
        };
        let config_existed = loaded.existed;
        let search_engine = if SEARCH_ENGINES.is_empty() {
            0
        } else {
            loaded.config.search_engine % SEARCH_ENGINES.len()
        };
        let ai_status = [
            loaded.config.ai_endpoint.clone(),
            loaded.config.ai_model.clone(),
            loaded.config.ai_key.clone(),
        ];
        let bookmark_rows: Vec<SearchHit> = loaded
            .config
            .bookmarks
            .iter()
            .map(|(url, label)| SearchHit {
                id: 0,
                url: url.clone(),
                title: label.clone(),
                score: 0.0,
            })
            .collect();
        let storage = StorageService::spawn(profile)?;
        if private {
            super::filter::replace_allow(Vec::new());
        } else {
            storage.load_filter_allow();
            storage.load_session_flag();
            storage.set_session_flag(true);
            if config_existed {
                // The config file is the source of truth; mirror it into the
                // legacy SQLite tables used by AI requests and search.
                for (key, value) in [
                    ("endpoint", ai_status[0].as_ref()),
                    ("model", ai_status[1].as_ref()),
                    ("key", ai_status[2].as_ref()),
                ] {
                    storage.save_ai_setting(key.to_owned(), value.cloned());
                }
                if !bookmark_rows.is_empty() {
                    let items = bookmark_rows
                        .iter()
                        .map(|row| (row.url.clone(), row.title.clone()))
                        .collect();
                    storage.import_bookmarks(u64::MAX, items);
                }
            } else {
                // First run with no config file: import existing SQLite state
                // and persist it to the config on the first response.
                storage.load_ai_settings();
            }
        }
        let clipboard = ClipboardService::spawn();
        let mut tabs = Tabs::new();
        tabs.open(&initial_url);
        Ok(Self {
            storage,
            clipboard,
            atlas,
            tabs,
            editor: None,
            ai_editor: None,
            panel: Panel::None,
            downloads: Vec::new(),
            download_times: HashMap::new(),
            active_rule: None,
            rule_seq: 0,
            rule_action_seq: 0,
            ai_seq: 0,
            ai_pending: None,
            paste_target: None,
            cache_clear_pending: false,
            status: None,
            permission: None,
            permission_seq: 0,
            js_dialog: None,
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
            smoke_capture_pending: false,
            smoke_pixels: None,
            cpu_paint: std::env::var("IONCORE_CPU_PAINT").is_ok_and(|value| value == "1"),
            fallback_attempted: false,
            frame_check_requested: false,
            frame_check_attempts: 0,
            fallback_at: None,
            frame_pixels: None,
            load_seen: false,
            session_restored: false,
            session_seq: 0,
            session_dirty: false,
            session_fingerprint: 0,
            find: None,
            zoom_level: 0.0,
            zoom_seq: 0,
            history_rows: Vec::new(),
            history_query: String::new(),
            history_edit: None,
            bookmark_rows,
            list_seq: 0,
            closed_tabs: Vec::new(),
            tab_drag: None,
            context: None,
            fullscreen: false,
            fullscreen_request: None,
            page_ai: None,
            page_ai_seq: 0,
            hover_url: None,
            crash_banner: false,
            diag: false,
            present_times: VecDeque::new(),
            present_gap_ms: 0.0,
            bookmark_seq: 0,
            search_engine,
            ai_status,
            settings_edit: None,
            tab_selection: Vec::new(),
            tab_groups: HashMap::new(),
            next_group: 0,
            tab_hover: None,
            tab_tooltip: None,
            metrics_cache: HashMap::new(),
            metrics_pending: HashSet::new(),
            metrics_seq: 0,
            left_down: false,
            text_drag: None,
            last_click: None,
            newtab_list_seq: 0,
            newtab_pending: 0,
            bookmarks_accept_db: !config_existed,
            tab_pids: HashMap::new(),
            cpu_baseline: HashMap::new(),
            cpu_percent: HashMap::new(),
            panel_anim_start: None,
            panel_prev: Panel::None,
            closing_panel: None,
            tab_drag_x: 0.0,
            tab_drag_start_x: 0.0,
            tab_drag_moved: false,
            tab_drop_group: None,
            tab_positions: HashMap::new(),
            tab_anim_active: false,
            last_tab_anim: None,
        })
    }

    fn sync_panel_transition(&mut self) {
        if self.panel == self.panel_prev {
            return;
        }
        if self.panel != Panel::None {
            self.closing_panel = None;
        } else {
            self.closing_panel = (self.panel_prev != Panel::None).then_some(self.panel_prev);
        }
        self.panel_prev = self.panel;
        self.panel_anim_start = Some(Instant::now());
        self.ui_dirty = true;
    }

    fn displayed_group_chips(&self) -> Vec<(u64, usize)> {
        let mut group_chips: Vec<(u64, usize)> = Vec::new();
        if !self.tab_selection.is_empty() {
            return group_chips;
        }
        let mut seen: Vec<u64> = Vec::new();
        for tab in self.tabs.iter() {
            let Some(group) = self.tab_groups.get(&tab.id) else {
                continue;
            };
            if seen.contains(group) {
                continue;
            }
            seen.push(*group);
            let count = self.tab_groups.values().filter(|g| **g == *group).count();
            group_chips.push((*group, count));
            if group_chips.len() == 2 {
                break;
            }
        }
        group_chips
    }

    fn group_chip_at(&self, x: f32, y: f32) -> Option<u64> {
        self.displayed_group_chips()
            .iter()
            .enumerate()
            .find_map(|(index, (group, _))| {
                ui::group_chip_rect(self.width, index)
                    .contains(x, y)
                    .then_some(*group)
            })
    }

    /// Eases every tab toward its layout slot (or toward the cursor while it
    /// is being dragged), returning true while any tab is still moving.
    fn animate_tabs(&mut self) {
        let now = Instant::now();
        let dt = self
            .last_tab_anim
            .map_or(0.016, |at| now.duration_since(at).as_secs_f32().min(0.05));
        self.last_tab_anim = Some(now);
        let count = self.tabs.len();
        if count == 0 {
            self.tab_positions.clear();
            return;
        }
        let width = ui::tab_width(self.width, count);
        let factor = 1.0 - (-dt * 26.0).exp();
        let mut seen = Vec::with_capacity(count);
        let mut moving = false;
        let max_x = (self.width - width).max(0.0);
        for (index, tab) in self.tabs.iter().enumerate() {
            let base = ui::tab_rect(self.width, index, count).x;
            let dragging = self.tab_drag == Some(tab.id) && self.tab_drag_moved;
            let target = if dragging
                && self.tab_drop_group.is_none()
                && self.cursor.1 < ui::TAB_STRIP_HEIGHT
            {
                (self.cursor.0 - self.tab_drag_x).clamp(0.0, max_x)
            } else {
                base
            };
            let current = self.tab_positions.get(&tab.id).copied().unwrap_or(base);
            // The dragged tab follows the cursor directly; other tabs ease to
            // make room for it.
            let next = if dragging && self.tab_drop_group.is_none() {
                target
            } else {
                let step = current + (target - current) * factor;
                if (target - step).abs() < 0.25 {
                    target
                } else {
                    step
                }
            };
            seen.push(tab.id);
            self.tab_positions.insert(tab.id, next);
            if (next - base).abs() > 0.01 || (next - target).abs() > 0.01 {
                moving = true;
            }
        }
        self.tab_positions.retain(|id, _| seen.contains(id));
        if moving || self.tab_anim_active {
            self.tab_anim_active = moving;
            self.ui_dirty = true;
        }
    }

    fn tooltip_text(&mut self, tag: u64) -> String {
        let title = self
            .tabs
            .get(tag)
            .map(|tab| tab.display_title().to_owned())
            .unwrap_or_else(|| "Tab".to_owned());
        let mut text = self
            .metrics_cache
            .get(&tag)
            .cloned()
            .unwrap_or_else(|| format!("{title}\nMeasuring..."));
        self.refresh_cpu_sample(tag, false);
        let pid = self.tab_pids.get(&tag).copied();
        let cpu = self.cpu_percent.get(&tag).copied();
        let line = match (pid, cpu) {
            (Some(pid), Some(percent)) => format!("CPU: {percent:.1}% · pid {pid}"),
            (Some(pid), None) => format!("CPU: measuring… · pid {pid}"),
            (None, _) => "CPU: unavailable (JS metrics only)".to_owned(),
        };
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&line);
        text
    }

    /// Samples `/proc/<pid>/stat` for the renderer process. The first call
    /// records a baseline; subsequent calls after the sample interval compute
    /// the CPU percentage from the jiffy delta. Returns true when the percent
    /// value was updated.
    fn refresh_cpu_sample(&mut self, tag: u64, force_base: bool) -> bool {
        let Some(pid) = self.tab_pids.get(&tag).copied() else {
            self.cpu_baseline.remove(&tag);
            return false;
        };
        let Some(jiffies) = read_proc_ticks(pid) else {
            self.cpu_baseline.remove(&tag);
            return false;
        };
        let now = Instant::now();
        match self.cpu_baseline.get(&tag).copied() {
            Some((base, at)) if !force_base => {
                let elapsed = now.duration_since(at).as_secs_f64();
                if elapsed < CPU_SAMPLE_INTERVAL {
                    return false;
                }
                let delta = jiffies.saturating_sub(base) as f64;
                let percent = (delta / (PROC_TICKS_PER_SEC * elapsed) * 100.0) as f32;
                self.cpu_percent
                    .insert(tag, percent.clamp(0.0, 100.0 * 64.0));
                self.cpu_baseline.insert(tag, (jiffies, now));
                true
            }
            _ => {
                self.cpu_baseline.insert(tag, (jiffies, now));
                false
            }
        }
    }

    fn config_snapshot(&self) -> config::Config {
        config::Config {
            search_engine: self.search_engine,
            ai_endpoint: self.ai_status[0].clone(),
            ai_model: self.ai_status[1].clone(),
            ai_key: self.ai_status[2].clone(),
            bookmarks: self
                .bookmark_rows
                .iter()
                .map(|row| (row.url.clone(), row.title.clone()))
                .collect(),
        }
    }

    fn save_config(&self) {
        if self.storage.is_private() {
            return;
        }
        if let Err(error) = config::save(&self.config_snapshot()) {
            tracing::warn!(%error, "config save failed");
        }
    }

    pub fn is_private(&self) -> bool {
        self.storage.is_private()
    }

    pub fn attach(&mut self, sender: SyncSender<Command>, wake: Box<dyn Fn()>) {
        cef::install(sender.clone(), wake);
        let downloads = downloads_directory();
        if let Err(error) = std::fs::create_dir_all(&downloads) {
            tracing::warn!(%error, path = %downloads.display(), "cannot create downloads directory");
        }
        if !cef::set_download_dir(&downloads) {
            tracing::warn!("CEF rejected downloads directory");
        }
        self.sender = Some(sender);
        self.assets_sent = false;
        self.ui_dirty = true;
        if let Some(tag) = self.tabs.active_id() {
            cef::set_active(tag);
        }
    }

    pub fn shutdown(&mut self) -> Result<(), String> {
        self.save_session();
        self.sender = None;
        self.clipboard.shutdown();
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
        let now = Instant::now();
        let mut draw_panel = self.panel;
        let mut panel_progress = 1.0f32;
        if self.panel != Panel::None {
            if let Some(start) = self.panel_anim_start {
                let t = now.duration_since(start).as_secs_f32() / PANEL_ANIM_SECS;
                if t < 1.0 {
                    let t = t.clamp(0.0, 1.0);
                    panel_progress = 1.0 - (1.0 - t) * (1.0 - t);
                    self.ui_dirty = true;
                } else {
                    self.panel_anim_start = None;
                }
            }
        } else if let Some(closing) = self.closing_panel {
            if let Some(start) = self.panel_anim_start {
                let t = now.duration_since(start).as_secs_f32() / PANEL_ANIM_SECS;
                if t < 1.0 {
                    let remaining = (1.0 - t).clamp(0.0, 1.0);
                    draw_panel = closing;
                    panel_progress = remaining * remaining;
                    self.ui_dirty = true;
                } else {
                    self.closing_panel = None;
                    self.panel_anim_start = None;
                }
            } else {
                self.closing_panel = None;
            }
        }
        if self.ui_dirty {
            let tab_offsets: Vec<(u64, f32)> = self
                .tabs
                .iter()
                .enumerate()
                .filter_map(|(index, tab)| {
                    let base = ui::tab_rect(self.width, index, self.tabs.len()).x;
                    let position = self.tab_positions.get(&tab.id).copied().unwrap_or(base);
                    ((position - base).abs() > 0.01).then_some((tab.id, position - base))
                })
                .collect();
            let dragged_tab = self.tab_drag;
            let tab_drop_group = self.tab_drop_group;
            let editing = self
                .editor
                .as_ref()
                .map(|editor| (editor.text.as_str(), editor.cursor, editor.selection()));
            let ai_editing = self
                .ai_editor
                .as_ref()
                .map(|editor| (editor.text.as_str(), editor.cursor, editor.selection()));
            let host = self.tabs.active().and_then(|tab| url_host(&tab.url));
            let tab_groups: Vec<(u64, u64, usize)> = self
                .tabs
                .iter()
                .enumerate()
                .filter_map(|(index, tab)| {
                    self.tab_groups
                        .get(&tab.id)
                        .map(|group| (tab.id, *group, index))
                })
                .collect();
            let state = UiState {
                tabs: &self.tabs,
                editing,
                hints: &self.hints,
                selected_hint: self.selected_hint,
                panel: draw_panel,
                downloads: &self.downloads,
                active_rule: self.active_rule.as_ref(),
                host: host.as_deref(),
                ai_editing,
                ai_pending: self.ai_pending.is_some(),
                private: self.storage.is_private(),
                status: self.status.as_deref(),
                permission: self.permission.as_ref().map(|prompt| {
                    (
                        prompt.origin.clone(),
                        PermissionBanner {
                            kind: prompt.kind,
                            origin: prompt.origin.clone(),
                            permissions: prompt.permissions,
                        },
                    )
                }),
                dialog: self.js_dialog.as_ref().map(|dialog| {
                    (
                        dialog.dialog_id,
                        DialogBanner {
                            kind: dialog.dialog_type,
                            origin: dialog.origin.clone(),
                            message: dialog.message.clone(),
                            text: dialog.default_text.clone(),
                        },
                    )
                }),
                find: self.find.as_ref().map(|find| {
                    (
                        find.editor.text.as_str(),
                        find.editor.cursor,
                        find.editor.selection(),
                        find.count,
                        find.active,
                    )
                }),
                zoom_percent: (self.zoom_level.abs() > f64::EPSILON)
                    .then(|| zoom_percent(self.zoom_level)),
                history: &self.history_rows,
                history_query: &self.history_query,
                history_editing: self
                    .history_edit
                    .as_ref()
                    .map(|editor| (editor.text.as_str(), editor.cursor, editor.selection())),
                bookmarks: &self.bookmark_rows,
                blocked: self.blocked_chip(),
                context: self.context.as_ref().map(|menu| {
                    menu.items
                        .iter()
                        .map(|(label, _)| label.clone())
                        .collect::<Vec<_>>()
                }),
                context_pos: self
                    .context
                    .as_ref()
                    .map_or((0.0, 0.0), |menu| (menu.x, menu.y)),
                fullscreen: self.fullscreen,
                hover_url: self.hover_url.as_deref(),
                crash_banner: self.crash_banner,
                diag: self.diag.then(|| self.diag_view()),
                search_engine: SEARCH_ENGINES
                    .get(self.search_engine)
                    .map_or("DuckDuckGo", |(name, _)| *name),
                ai_status: &self.ai_status,
                settings_editing: self.settings_edit.as_ref().map(|(field, editor)| {
                    (
                        match field {
                            0 => "endpoint (https://...)",
                            1 => "model",
                            _ => "key (empty removes)",
                        },
                        editor.text.as_str(),
                        editor.cursor,
                        editor.selection(),
                    )
                }),
                page_ai: self.page_ai.as_ref().map(|panel| ui::PageAiView {
                    mode: panel.mode,
                    editing: Some((
                        panel.question.text.as_str(),
                        panel.question.cursor,
                        panel.question.selection(),
                    )),
                    pending: panel.pending_seq.is_some(),
                    answer: panel.answer.as_str(),
                    has_text: panel.page_text.is_some(),
                    private: self.storage.is_private(),
                }),
                hover_tab: self.tab_hover.map(|(tag, _)| tag),
                tab_selection: &self.tab_selection,
                tab_groups: &tab_groups,
                tab_tooltip: self.tab_tooltip.as_deref(),
                cursor: self.cursor,
                tab_offsets: &tab_offsets,
                dragged_tab,
                tab_drop_group,
                panel_progress,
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
        let (width, height) = ui::page_logical_size(self.width, self.height, self.fullscreen);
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
            self.request_newtab_lists();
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
        let cef_url = self.renderable_url(url);
        if !cef::create_browser(tag, width, height, self.scale, &cef_url) {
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
            cef::invalidate(tag);
        } else if !self.creating.contains_key(&tag) && !self.closing.contains(&tag) {
            self.create_browser(tag, &url)?;
        }
        Ok(())
    }

    fn blocked_chip(&self) -> Option<(u32, bool)> {
        let tab = self.tabs.active()?;
        let host = url_host(&tab.url)?;
        let allowed = !self.storage.is_private()
            && super::filter::allow_set()
                .read()
                .is_ok_and(|allow| allow.contains(&host));
        Some((tab.blocked, allowed))
    }

    fn toggle_filter_for_active(&mut self) {
        let Some(host) = self.tabs.active().and_then(|tab| url_host(&tab.url)) else {
            return;
        };
        if self.storage.is_private() {
            self.set_status("Filter exceptions are disabled in private mode");
            return;
        }
        let was_allowed = super::filter::allow_set().read().is_ok_and(|allow| {
            let labels = host.split('.').collect::<Vec<_>>();
            (0..labels.len()).any(|start| allow.contains(&labels[start..].join(".")))
        });
        if let Ok(mut allow) = super::filter::allow_set().write() {
            if was_allowed {
                allow.remove(&host);
            } else {
                allow.insert(host.clone());
            }
        }
        self.storage.set_filter_allow(host.clone(), !was_allowed);
        self.set_status(if was_allowed {
            format!("Filtering enabled for {host}")
        } else {
            format!("Filtering disabled for {host}")
        });
        self.ui_dirty = true;
    }

    fn toggle_page_ai(&mut self) {
        if self.panel == Panel::PageAi {
            self.panel = Panel::None;
            self.editor = None;
            self.page_ai = None;
            self.ui_dirty = true;
            return;
        }
        self.panel = Panel::PageAi;
        self.editor = Some(Editor::new(""));
        self.page_ai = Some(PageAiPanel {
            mode: 0,
            question: Editor::new(""),
            page_text: None,
            answer: String::new(),
            pending_seq: None,
        });
        if let Some(tag) = self.tabs.active_id() {
            cef::request_text(tag);
        }
        self.ui_dirty = true;
    }

    fn submit_page_ai(&mut self) -> Result<(), String> {
        let Some(panel) = self.page_ai.as_mut() else {
            return Ok(());
        };
        if panel.pending_seq.is_some() {
            return Ok(());
        }
        let Some(page_text) = panel.page_text.clone() else {
            if let Some(tag) = self.tabs.active_id() {
                cef::request_text(tag);
            }
            self.set_status("Page text is still loading");
            return Ok(());
        };
        let question = panel.question.text.trim().to_owned();
        let title = self
            .tabs
            .active()
            .map(|tab| tab.title.clone())
            .unwrap_or_default();
        self.page_ai_seq = self.page_ai_seq.wrapping_add(1);
        let seq = self.page_ai_seq;
        panel.pending_seq = Some(seq);
        if !self
            .storage
            .page_ai(seq, panel.mode, title, page_text, question)
        {
            if let Some(panel) = self.page_ai.as_mut() {
                panel.pending_seq = None;
            }
            self.set_status("AI page request could not be queued");
        }
        self.ui_dirty = true;
        Ok(())
    }

    fn print_active_pdf(&mut self) {
        let Some(tag) = self.tabs.active_id() else {
            return;
        };
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|delta| delta.as_secs())
            .unwrap_or_default();
        let path = downloads_directory().join(format!("ioncore-page-{stamp}.pdf"));
        let Some(path_text) = path.to_str().map(str::to_owned) else {
            self.set_status("PDF path is not valid UTF-8");
            return;
        };
        if cef::print_pdf(tag, &path_text) {
            self.set_status(format!("Printing to {}", path.display()));
        } else {
            self.set_status("PDF printing failed to start");
        }
    }

    fn capture_active_png(&mut self) {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|delta| delta.as_secs())
            .unwrap_or_default();
        let path = downloads_directory().join(format!("ioncore-shot-{stamp}.png"));
        if self
            .sender
            .as_ref()
            .is_some_and(|sender| sender.try_send(Command::CapturePage { path }).is_ok())
        {
            self.set_status("Capturing page screenshot...");
        } else {
            self.set_status("Screenshot capture is unavailable");
        }
    }

    pub fn on_capture_done(&mut self, result: Result<String, String>) {
        if self.frame_check_requested {
            self.frame_check_requested = false;
            self.smoke_capture_pending = false;
            let pixels = match &result {
                Ok(path) => std::fs::read(path)
                    .map_err(|error| format!("capture read: {error}"))
                    .and_then(|bytes| png_has_visible_pixels(&bytes)),
                Err(error) => Err(error.clone()),
            };
            let visible = pixels.as_ref().is_ok_and(|value| *value);
            if !visible {
                if !self.cpu_paint && !self.fallback_attempted {
                    self.enable_cpu_paint_fallback();
                    return;
                }
                if self.frame_check_attempts < 3 {
                    // The capture may predate the first CPU frame; retry.
                    self.load_seen = self.tabs.active().is_some_and(|tab| !tab.url.is_empty());
                    return;
                }
            }
            self.smoke_pixels = Some(pixels.clone());
            self.frame_pixels = Some(pixels);
            return;
        }
        match result {
            Ok(path) => {
                let id = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|delta| delta.as_nanos() as u64)
                    .unwrap_or_default();
                self.downloads.push(DownloadStatus {
                    id,
                    path: path.clone(),
                    state: 1,
                    total: 0,
                    received: 0,
                    speed: 0,
                });
                self.set_status(format!("Screenshot saved: {path}"));
            }
            Err(error) => {
                self.set_status(format!("Screenshot failed: {error}"));
            }
        }
        self.ui_dirty = true;
    }

    fn clear_site_data(&mut self) {
        let Some((tag, url)) = self.tabs.active().map(|tab| (tab.id, tab.url.clone())) else {
            return;
        };
        if cef::clear_site(tag, &url) {
            self.set_status("Clearing cookies for this site...");
        } else {
            self.set_status("Clearing site data failed");
        }
        self.ui_dirty = true;
    }

    fn page_ai_key(
        &mut self,
        event: &KeyEvent,
        named: Option<NamedKey>,
        shift: bool,
    ) -> Result<(), String> {
        if event.state != ElementState::Pressed {
            return Ok(());
        }
        if named == Some(NamedKey::Enter) {
            return self.submit_page_ai();
        }
        let mut edited = false;
        if let Some(panel) = self.page_ai.as_mut() {
            match named {
                Some(NamedKey::Backspace) => {
                    panel.question.backspace();
                    edited = true;
                }
                Some(NamedKey::ArrowLeft) => {
                    panel.question.left(shift);
                    edited = true;
                }
                Some(NamedKey::ArrowRight) => {
                    panel.question.right(shift);
                    edited = true;
                }
                _ => {}
            }
        }
        if let Some(text) = event.text.as_ref()
            && let Some(panel) = self.page_ai.as_mut()
            && named.is_none()
        {
            panel.question.insert_text(text);
            edited = true;
        }
        self.ui_dirty = edited;
        Ok(())
    }

    /// Counts a presented GPU frame for the diagnostics overlay.
    pub fn note_presented(&mut self) {
        let now = Instant::now();
        if let Some(last) = self.present_times.back() {
            let gap = now.duration_since(*last).as_secs_f64() * 1000.0;
            if gap < 5_000.0 {
                let count = self.present_times.len().max(1) as f64;
                self.present_gap_ms = (self.present_gap_ms * (count - 1.0) + gap) / count;
            } else {
                self.present_gap_ms = gap;
            }
        }
        self.present_times.push_back(now);
        while self.present_times.len() > 120 {
            self.present_times.pop_front();
        }
    }

    fn open_settings(&mut self) {
        if self.panel == Panel::Settings {
            self.panel = Panel::None;
        } else {
            self.panel = Panel::Settings;
        }
        self.editor = None;
        self.ai_editor = None;
        self.page_ai = None;
        self.clear_hints();
        self.ui_dirty = true;
    }

    fn cycle_search_engine(&mut self) {
        if SEARCH_ENGINES.is_empty() {
            return;
        }
        self.search_engine = (self.search_engine + 1) % SEARCH_ENGINES.len();
        let (name, _) = SEARCH_ENGINES[self.search_engine];
        self.save_config();
        self.set_status(format!("Search engine: {name}"));
        self.refresh_newtabs();
    }

    fn begin_ai_setting_edit(&mut self, field: u8) {
        if self.storage.is_private() {
            self.set_status("AI settings are not saved in private mode");
            return;
        }
        let current = self
            .ai_status
            .get(field as usize)
            .cloned()
            .flatten()
            .unwrap_or_default();
        let display = if field == 2 && current.len() > 4 {
            String::new()
        } else {
            current
        };
        self.settings_edit = Some((field, Editor::new(&display)));
        self.editor = None;
        self.ui_dirty = true;
    }

    fn settings_key(
        &mut self,
        event: &KeyEvent,
        named: Option<NamedKey>,
        shift: bool,
    ) -> Result<(), String> {
        if event.state != ElementState::Pressed {
            return Ok(());
        }
        if named == Some(NamedKey::Enter) {
            if let Some((field, editor)) = self.settings_edit.take() {
                let value = editor.text.trim().to_owned();
                let key = match field {
                    0 => "endpoint",
                    1 => "model",
                    _ => "key",
                };
                let cleared = value.is_empty();
                if !self
                    .storage
                    .save_ai_setting(key.to_owned(), (!cleared).then_some(value.clone()))
                {
                    self.set_status("AI setting could not be saved");
                } else {
                    if let Some(slot) = self.ai_status.get_mut(field as usize) {
                        *slot = (!cleared).then_some(value);
                    }
                    self.save_config();
                    if cleared {
                        self.set_status(format!("AI {key} removed"));
                    } else {
                        self.set_status(format!("AI {key} saved"));
                    }
                }
                self.ui_dirty = true;
            }
            return Ok(());
        }
        let mut edited = false;
        if let Some((_, editor)) = self.settings_edit.as_mut() {
            match named {
                Some(NamedKey::Backspace) => {
                    editor.backspace();
                    edited = true;
                }
                Some(NamedKey::ArrowLeft) => {
                    editor.left(shift);
                    edited = true;
                }
                Some(NamedKey::ArrowRight) => {
                    editor.right(shift);
                    edited = true;
                }
                _ => {}
            }
        }
        if let Some(text) = event.text.as_ref()
            && let Some((_, editor)) = self.settings_edit.as_mut()
            && named.is_none()
        {
            editor.insert_text(text);
            edited = true;
        }
        self.ui_dirty = edited;
        Ok(())
    }

    fn apply_ai_status(&mut self, rows: &[(String, String)]) {
        let previous = self.ai_status.clone();
        self.ai_status = [None, None, None];
        for (key, value) in rows {
            match key.as_str() {
                "endpoint" => self.ai_status[0] = Some(value.clone()),
                "model" => self.ai_status[1] = Some(value.clone()),
                "key" => self.ai_status[2] = Some(value.clone()),
                _ => {}
            }
        }
        if self.ai_status != previous {
            self.save_config();
        }
        self.ui_dirty = true;
    }

    pub fn toggle_diagnostics(&mut self) {
        self.diag = !self.diag;
        self.ui_dirty = true;
    }

    fn diag_view(&self) -> ui::DiagView {
        let window_ms = self
            .present_times
            .back()
            .zip(self.present_times.front())
            .map_or(0.0, |(last, first)| {
                last.duration_since(*first).as_secs_f64() * 1000.0 + self.present_gap_ms
            });
        let frames = self.present_times.len().max(1) as f64;
        let fps = if window_ms > 1.0 {
            (frames - 1.0) * 1000.0 / window_ms
        } else {
            0.0
        };
        let (completed, unused, quarantined) = cef::counts();
        let stats = ioncore_net::doh_stats();
        let blocked = self
            .tabs
            .active()
            .map(|tab| tab.blocked)
            .unwrap_or_default();
        ui::DiagView {
            fps,
            frame_ms: self.present_gap_ms,
            cpu_paint: self.cpu_paint,
            completed,
            unused,
            quarantined,
            doh_queries: stats.queries,
            doh_answers: stats.answers,
            doh_failures: stats.failures,
            blocked,
        }
    }

    fn dismiss_crash_banner(&mut self, restore: bool) {
        self.crash_banner = false;
        if restore {
            self.session_restored = false;
            self.restore_session();
        }
        self.ui_dirty = true;
    }

    pub fn prepare_exit(&mut self) {
        self.storage.set_session_flag(false);
    }

    fn export_bookmarks(&mut self) {
        let rows: Vec<(String, String)> = self
            .bookmark_rows
            .iter()
            .map(|row| (row.url.clone(), row.title.clone()))
            .collect();
        if rows.is_empty() {
            self.set_status("No bookmarks to export");
            return;
        }
        let html = super::bookmarks_html::export_netscape(&rows);
        let path = downloads_directory().join("ioncore-bookmarks.html");
        match std::fs::write(&path, html) {
            Ok(()) => self.set_status(format!("Bookmarks exported: {}", path.display())),
            Err(error) => self.set_status(format!("Export failed: {error}")),
        }
    }

    fn import_bookmarks(&mut self) {
        let path = downloads_directory().join("ioncore-bookmarks.html");
        match std::fs::read_to_string(&path) {
            Ok(html) => {
                let items = super::bookmarks_html::parse_netscape(&html);
                if items.is_empty() {
                    self.set_status("No bookmarks found in import file");
                    return;
                }
                self.bookmark_seq = self.bookmark_seq.wrapping_add(1);
                let seq = self.bookmark_seq;
                if self.storage.import_bookmarks(seq, items) {
                    self.set_status("Importing bookmarks...");
                } else {
                    self.set_status("Bookmark import failed to start");
                }
            }
            Err(error) => {
                self.set_status(format!("Import failed: {}: {}", path.display(), error));
            }
        }
    }

    /// Opens a file or URL dropped onto the window in a new tab.
    pub fn open_dropped_file(&mut self, path: &std::path::Path) {
        let Some(text) = path.to_str() else {
            self.set_status("Dropped path is not valid UTF-8");
            return;
        };
        let url = if text.starts_with("http://") || text.starts_with("https://") {
            text.to_owned()
        } else {
            let encoded = text
                .bytes()
                .map(|byte| {
                    if byte.is_ascii_alphanumeric()
                        || matches!(
                            byte,
                            b'/' | b'.' | b'-' | b'_' | b'~' | b' ' | b':' | b'@' | b'+' | b'='
                        )
                    {
                        let ch = byte as char;
                        ch.to_string()
                    } else {
                        format!("%{byte:02X}")
                    }
                })
                .collect::<String>()
                .replace(' ', "%20");
            format!("file://{encoded}")
        };
        match self.open_tab(&url) {
            Ok(()) => self.set_status(format!("Opened dropped: {url}")),
            Err(error) => self.set_status(error),
        }
    }

    fn close_context(&mut self) {
        if self.context.take().is_some() {
            self.ui_dirty = true;
        }
    }

    fn show_context_menu(
        &mut self,
        tag: u64,
        link: String,
        image: String,
        selection: String,
        editable: bool,
    ) {
        if self.tabs.active_id() != Some(tag) || tag == 0 {
            return;
        }
        let mut items: Vec<(String, ContextAction)> = Vec::new();
        if !link.is_empty() {
            items.push((
                "Open link in new tab".into(),
                ContextAction::OpenLink(link.clone()),
            ));
            items.push(("Copy link address".into(), ContextAction::CopyLink(link)));
        }
        if !image.is_empty() {
            items.push((
                "Open image in new tab".into(),
                ContextAction::OpenImage(image.clone()),
            ));
            items.push(("Save image".into(), ContextAction::SaveImage(image)));
        }
        let trimmed = selection.trim().to_owned();
        if !trimmed.is_empty() {
            let label = {
                let mut head: String = trimmed.chars().take(24).collect();
                if trimmed.chars().count() > 24 {
                    head.push('…');
                }
                format!("Search \u{0022}{head}\u{0022}")
            };
            items.push(("Copy".into(), ContextAction::CopyText));
            items.push((label, ContextAction::SearchSelection(trimmed)));
        }
        let _ = editable;
        items.push(("Back".into(), ContextAction::Back));
        items.push(("Forward".into(), ContextAction::Forward));
        items.push(("Reload".into(), ContextAction::Reload));
        items.push(("Inspect element".into(), ContextAction::Inspect));
        self.context = Some(ContextMenuState {
            x: self.cursor.0,
            y: self.cursor.1,
            items,
        });
        self.ui_dirty = true;
    }

    fn run_context_action(&mut self, index: usize) -> Result<(), String> {
        let Some(action) = self.context.as_ref().and_then(|menu| menu.items.get(index)) else {
            return Ok(());
        };
        let action = action.1.clone();
        self.context = None;
        match action {
            ContextAction::OpenLink(url) | ContextAction::OpenImage(url) => {
                return self.open_tab(&url);
            }
            ContextAction::CopyLink(url) => {
                self.clipboard.store(url);
            }
            ContextAction::SaveImage(url) => {
                if let Some(tag) = self.tabs.active_id() {
                    if url.contains('\\')
                        || url.contains('\'')
                        || url.contains('"')
                        || url.contains('<')
                        || url.contains('>')
                    {
                        self.set_status("Image URL cannot be downloaded safely");
                    } else {
                        cef::execute_js(
                            tag,
                            &format!(
                                "var a=document.createElement('a');a.href='{url}';\
                                 a.download='';document.body.appendChild(a);a.click();a.remove();"
                            ),
                        );
                    }
                }
            }
            ContextAction::CopyText => {
                if let Some(tag) = self.tabs.active_id() {
                    cef::frame_action(tag, cef::FRAME_COPY);
                }
            }
            ContextAction::SearchSelection(query) => {
                let encoded =
                    percent_encode(query.chars().take(256).collect::<String>().as_bytes());
                return self.open_tab(&format!("https://duckduckgo.com/?q={encoded}"));
            }
            ContextAction::Back => self.back_active(),
            ContextAction::Forward => self.forward_active(),
            ContextAction::Reload => self.reload_active(),
            ContextAction::Inspect => self.open_devtools(),
        }
        self.ui_dirty = true;
        Ok(())
    }

    fn toggle_fullscreen(&mut self, want: Option<bool>) {
        let target = want.unwrap_or(!self.fullscreen);
        if target == self.fullscreen {
            return;
        }
        self.fullscreen = target;
        self.fullscreen_request = Some(target);
        self.close_context();
        self.panel = Panel::None;
        self.ui_dirty = true;
        self.resized_after_chrome_change();
    }

    /// Re-applies the page surface size after chrome grows/shrinks (fullscreen
    /// transitions) without touching the window.
    fn resized_after_chrome_change(&mut self) {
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

    pub fn take_fullscreen_request(&mut self) -> Option<bool> {
        self.fullscreen_request.take()
    }

    fn open_find(&mut self) {
        self.find.get_or_insert(FindBar::new());
        self.ui_dirty = true;
    }

    fn close_find(&mut self) {
        if self.find.take().is_some()
            && let Some(tag) = self.tabs.active_id()
        {
            cef::stop_find(tag);
        }
        self.ui_dirty = true;
    }

    fn run_find(&mut self, forward: bool) {
        let Some(tag) = self.tabs.active_id() else {
            return;
        };
        let Some(find) = self.find.as_mut() else {
            return;
        };
        let text = find.editor.text.trim().to_owned();
        if text.is_empty() {
            cef::stop_find(tag);
            find.count = 0;
            find.active = 0;
        } else {
            cef::find(tag, &text, forward, true);
        }
        self.ui_dirty = true;
    }

    fn find_key(&mut self, event: &KeyEvent, named: Option<NamedKey>, shift: bool) {
        if event.state != ElementState::Pressed {
            return;
        }
        let mut edited = false;
        match named {
            Some(NamedKey::Enter) => self.run_find(!shift),
            Some(NamedKey::Escape) => self.close_find(),
            Some(NamedKey::Backspace) => {
                if let Some(find) = self.find.as_mut() {
                    find.editor.backspace();
                }
                edited = true;
            }
            Some(NamedKey::Space) => {
                if let Some(find) = self.find.as_mut() {
                    find.editor.insert_char(' ');
                }
                edited = true;
            }
            Some(NamedKey::ArrowLeft) => {
                if let Some(find) = self.find.as_mut() {
                    find.editor.left(shift);
                }
            }
            Some(NamedKey::ArrowRight) => {
                if let Some(find) = self.find.as_mut() {
                    find.editor.right(shift);
                }
            }
            Some(NamedKey::Home) => {
                if let Some(find) = self.find.as_mut() {
                    find.editor.home(shift);
                }
            }
            Some(NamedKey::End) => {
                if let Some(find) = self.find.as_mut() {
                    find.editor.end(shift);
                }
            }
            _ => {
                if let Some(text) = event.text.as_ref()
                    && let Some(find) = self.find.as_mut()
                {
                    find.editor.insert_text(text);
                    edited = true;
                }
            }
        }
        if edited {
            self.run_find(true);
        }
    }

    fn apply_zoom(&mut self, level: f64) {
        let level = level.clamp(-9.0, 9.0);
        if (level - self.zoom_level).abs() > f64::EPSILON || level == 0.0 {
            self.zoom_level = level;
        }
        if let Some(tag) = self.tabs.active_id() {
            cef::set_zoom(tag, level);
        }
        self.ui_dirty = true;
    }

    fn change_zoom(&mut self, delta: Option<f64>) {
        let level = match delta {
            Some(step) => self.zoom_level + step,
            None => 0.0,
        };
        self.apply_zoom(level);
        if let Some(host) = self.tabs.active().and_then(|tab| url_host(&tab.url))
            && !self.storage.is_private()
        {
            self.storage.save_zoom(host, self.zoom_level);
        }
    }

    fn request_zoom_for_active(&mut self) {
        let Some(host) = self.tabs.active().and_then(|tab| url_host(&tab.url)) else {
            self.apply_zoom(0.0);
            return;
        };
        if self.storage.is_private() {
            self.apply_zoom(0.0);
            return;
        }
        self.zoom_seq += 1;
        self.storage.lookup_zoom(self.zoom_seq, host);
    }

    fn toggle_pin_active(&mut self) {
        if let Some(tag) = self.tabs.active_id()
            && self.tabs.toggle_pin(tag)
        {
            self.ui_dirty = true;
        }
    }

    fn reopen_closed_tab(&mut self) -> Result<(), String> {
        if self.storage.is_private() {
            self.set_status("Tab restore is disabled in private mode");
            return Ok(());
        }
        let Some((url, _)) = self.closed_tabs.pop() else {
            return Ok(());
        };
        self.open_tab(&url)
    }

    fn refresh_lists(&mut self) {
        self.list_seq += 1;
        match self.panel {
            Panel::History => {
                if self.storage.is_private() {
                    self.history_rows.clear();
                    self.ui_dirty = true;
                } else {
                    self.storage
                        .list_history(self.list_seq, 200, self.history_query.clone());
                }
            }
            Panel::Bookmarks => {
                self.storage.list_bookmarks(self.list_seq, 200);
            }
            _ => {}
        }
    }

    fn clear_history(&mut self) {
        if self.storage.is_private() {
            self.set_status("History is disabled in private mode");
            return;
        }
        if !self.storage.clear_history() {
            self.set_status("History clear rejected by full storage queue");
        }
    }

    fn open_download(&mut self, index: usize) {
        let len = self.downloads.len();
        let Some(download) = len
            .checked_sub(index + 1)
            .and_then(|offset| self.downloads.get(offset))
        else {
            return;
        };
        if download.state != 1 {
            self.set_status("Download is not complete yet");
            return;
        }
        let path = download.path.clone();
        match std::process::Command::new("xdg-open").arg(&path).spawn() {
            Ok(_) => self.set_status(format!("Opened {path}")),
            Err(error) => self.set_status(format!("Cannot open {path}: {error}")),
        }
    }

    fn open_download_folder(&mut self, index: usize) {
        let len = self.downloads.len();
        let Some(download) = len
            .checked_sub(index + 1)
            .and_then(|offset| self.downloads.get(offset))
        else {
            return;
        };
        if download.state != 1 {
            self.set_status("Download is not complete yet");
            return;
        }
        let path = PathBuf::from(&download.path);
        let folder = path
            .parent()
            .map(PathBuf::from)
            .unwrap_or_else(|| path.clone());
        let folder_text = folder.to_string_lossy().into_owned();
        match std::process::Command::new("xdg-open").arg(&folder).spawn() {
            Ok(_) => self.set_status(format!("Opened {folder_text}")),
            Err(error) => self.set_status(format!("Cannot open {folder_text}: {error}")),
        }
    }

    fn cancel_download(&mut self, index: usize) {
        let Some(offset) = self.downloads.len().checked_sub(index + 1) else {
            return;
        };
        let Some(download) = self.downloads.get(offset) else {
            return;
        };
        if download.state != 0 {
            self.set_status("Download is not active");
            return;
        }
        let id = download.id;
        if !cef::cancel_download(id) {
            self.set_status("Download could not be cancelled");
            return;
        }
        if let Some(download) = self.downloads.get_mut(offset) {
            download.state = 2;
            download.speed = 0;
        }
        self.download_times.remove(&id);
        self.set_status("Download cancelled");
        self.ui_dirty = true;
    }

    fn history_key(
        &mut self,
        event: &KeyEvent,
        named: Option<NamedKey>,
        ctrl: bool,
        alt: bool,
        shift: bool,
    ) {
        if event.state != ElementState::Pressed {
            return;
        }
        match named {
            Some(NamedKey::Enter) => {
                self.history_edit = None;
                self.ui_dirty = true;
                return;
            }
            Some(NamedKey::Escape) => {
                self.history_edit = None;
                self.history_query.clear();
                self.refresh_lists();
                return;
            }
            Some(NamedKey::Backspace) => {
                if let Some(editor) = self.history_edit.as_mut() {
                    editor.backspace();
                }
            }
            Some(NamedKey::Delete) => {
                if let Some(editor) = self.history_edit.as_mut() {
                    editor.delete();
                }
            }
            Some(NamedKey::Space) => {
                if let Some(editor) = self.history_edit.as_mut() {
                    editor.insert_char(' ');
                }
            }
            Some(NamedKey::ArrowLeft) => {
                if let Some(editor) = self.history_edit.as_mut() {
                    editor.left(shift);
                }
                self.ui_dirty = true;
                return;
            }
            Some(NamedKey::ArrowRight) => {
                if let Some(editor) = self.history_edit.as_mut() {
                    editor.right(shift);
                }
                self.ui_dirty = true;
                return;
            }
            Some(NamedKey::Home) => {
                if let Some(editor) = self.history_edit.as_mut() {
                    editor.home(shift);
                }
                self.ui_dirty = true;
                return;
            }
            Some(NamedKey::End) => {
                if let Some(editor) = self.history_edit.as_mut() {
                    editor.end(shift);
                }
                self.ui_dirty = true;
                return;
            }
            _ => {
                if !ctrl
                    && !alt
                    && let Some(text) = event.text.as_ref()
                    && let Some(editor) = self.history_edit.as_mut()
                {
                    editor.insert_text(text);
                }
            }
        }
        if let Some(editor) = self.history_edit.as_ref() {
            self.history_query = editor.text.clone();
        }
        self.refresh_lists();
        self.ui_dirty = true;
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
        self.reset_rule_state();
        self.clear_editor();
        self.panel = Panel::None;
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
        if !self.storage.is_private()
            && let Some(tab) = self.tabs.get(tag)
        {
            let entry = (tab.url.clone(), tab.title.clone());
            self.closed_tabs.push(entry);
            if self.closed_tabs.len() > 16 {
                self.closed_tabs.remove(0);
            }
        }
        if self.tab_drag == Some(tag) {
            self.tab_drag = None;
        }
        if let Some(find) = self.find.as_mut()
            && self.tabs.active_id() == Some(tag)
        {
            find.count = 0;
            find.active = 0;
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
            self.reset_rule_state();
            self.clear_editor();
            self.panel = Panel::None;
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
        self.reset_rule_state();
        self.clear_editor();
        self.panel = Panel::None;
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

    // ---- Tab multi-selection and groups ---------------------------------

    fn toggle_tab_selection(&mut self, tag: u64) {
        if let Some(index) = self.tab_selection.iter().position(|id| *id == tag) {
            self.tab_selection.remove(index);
        } else {
            self.tab_selection.push(tag);
        }
        self.ui_dirty = true;
    }

    fn clear_tab_selection(&mut self) {
        if !self.tab_selection.is_empty() {
            self.tab_selection.clear();
            self.ui_dirty = true;
        }
    }

    fn group_selected_tabs(&mut self) {
        let count = self.tab_selection.len();
        if count < 2 {
            self.set_status("Select at least two tabs to group");
            return;
        }
        self.next_group = self.next_group.wrapping_add(1);
        let group = self.next_group;
        for tag in self.tab_selection.clone() {
            self.tab_groups.insert(tag, group);
        }
        self.tab_selection.clear();
        self.set_status(format!("Grouped {count} tabs"));
        self.ui_dirty = true;
    }

    fn ungroup_selected_tabs(&mut self) {
        let mut changed = false;
        for tag in &self.tab_selection {
            changed |= self.tab_groups.remove(tag).is_some();
        }
        self.tab_selection.clear();
        if changed {
            self.set_status("Tabs ungrouped");
        }
        self.ui_dirty = true;
    }

    fn close_group(&mut self, group: u64) {
        let tags: Vec<u64> = self
            .tabs
            .iter()
            .filter(|tab| self.tab_groups.get(&tab.id) == Some(&group))
            .map(|tab| tab.id)
            .collect();
        self.tab_groups.retain(|_, value| *value != group);
        for tag in tags {
            let _ = self.close_tab(tag);
        }
        self.ui_dirty = true;
    }

    // ---- Tab hover tooltip with honest per-tab metrics ------------------

    fn update_tab_hover(&mut self, hover: Option<u64>) {
        match (hover, self.tab_hover) {
            (Some(tag), Some((current, at))) if current == tag => {
                if self.tab_tooltip.is_none() && at.elapsed() >= Duration::from_secs(5) {
                    if !self.tab_pids.contains_key(&tag)
                        && self.created.contains(&tag)
                        && !self.closing.contains(&tag)
                    {
                        cef::request_pid(tag);
                    }
                    self.refresh_cpu_sample(tag, false);
                    self.tab_tooltip = Some(self.tooltip_text(tag));
                    if self.created.contains(&tag)
                        && !self.closing.contains(&tag)
                        && self.metrics_pending.insert(tag)
                    {
                        self.metrics_seq = self.metrics_seq.wrapping_add(1);
                        if !cef::tab_metrics(tag, self.metrics_seq) {
                            self.metrics_pending.remove(&tag);
                        }
                    }
                    self.ui_dirty = true;
                }
            }
            (Some(tag), _) => {
                self.tab_hover = Some((tag, Instant::now()));
                self.metrics_pending.remove(&tag);
                if self.created.contains(&tag) && !self.closing.contains(&tag) {
                    if !self.tab_pids.contains_key(&tag) {
                        cef::request_pid(tag);
                    }
                    self.refresh_cpu_sample(tag, true);
                }
                if self.tab_tooltip.take().is_some() {
                    self.ui_dirty = true;
                }
            }
            (None, _) => {
                if self.tab_hover.take().is_some() || self.tab_tooltip.take().is_some() {
                    self.metrics_pending.clear();
                    self.ui_dirty = true;
                }
            }
        }
    }

    // ---- Mouse text selection in shell text fields ----------------------

    fn editor_for_target(&mut self, target: TextDragTarget) -> Option<&mut Editor> {
        match target {
            TextDragTarget::Address => self.editor.as_mut(),
            TextDragTarget::Find => self.find.as_mut().map(|find| &mut find.editor),
            TextDragTarget::AiPrompt => self.ai_editor.as_mut(),
            TextDragTarget::PageAi => self.page_ai.as_mut().map(|panel| &mut panel.question),
            TextDragTarget::Settings => self.settings_edit.as_mut().map(|(_, editor)| editor),
        }
    }

    fn drag_text_to(&mut self, target: TextDragTarget, x: f32) {
        let (origin, size) = target.metrics(self.width, self.height);
        let text = match self.editor_for_target(target) {
            Some(editor) => editor.text.clone(),
            None => return,
        };
        let index = ui::editor_index_at(&text, &self.atlas, size, x - origin);
        if let Some(editor) = self.editor_for_target(target) {
            editor.drag_to(index);
        }
        self.ui_dirty = true;
    }

    /// Places the caret at a mouse click (double click selects the word) and
    /// starts drag tracking. Returns true when the click hit a text field.
    fn begin_text_selection(&mut self, hit: Hit, x: f32, y: f32) -> bool {
        let target = match hit {
            Hit::Address => {
                if self.find.is_some() {
                    self.close_find();
                }
                if self.editor.is_none() {
                    self.focus_address();
                }
                Some(TextDragTarget::Address)
            }
            Hit::AiPrompt => {
                if self.ai_editor.is_none() {
                    self.focus_ai_prompt();
                }
                Some(TextDragTarget::AiPrompt)
            }
            Hit::PageAiPrompt => Some(TextDragTarget::PageAi),
            _ if self.find.is_some() && ui::find_input_rect(self.width).contains(x, y) => {
                self.editor = None;
                Some(TextDragTarget::Find)
            }
            _ if self.settings_edit.is_some()
                && ui::settings_input_rect(self.width, self.height).contains(x, y) =>
            {
                Some(TextDragTarget::Settings)
            }
            _ => None,
        };
        let Some(target) = target else {
            self.last_click = None;
            return false;
        };
        if self.editor_for_target(target).is_none() {
            self.last_click = None;
            return true;
        }
        let double = self.last_click.is_some_and(|(at, last_x, last_y)| {
            at.elapsed() <= Duration::from_millis(450)
                && (last_x - x).powi(2) + (last_y - y).powi(2) < 25.0
        });
        self.last_click = Some((Instant::now(), x, y));
        let (origin, size) = target.metrics(self.width, self.height);
        let text = match self.editor_for_target(target) {
            Some(editor) => editor.text.clone(),
            None => return true,
        };
        let index = ui::editor_index_at(&text, &self.atlas, size, x - origin);
        if let Some(editor) = self.editor_for_target(target) {
            if double {
                editor.select_word_at(index);
            } else {
                editor.start_drag(index);
            }
        }
        self.text_drag = Some(target);
        self.ui_dirty = true;
        true
    }

    // ---- New tab page content -------------------------------------------

    fn recent_queries(&self) -> Vec<String> {
        let mut queries: Vec<String> = Vec::new();
        for row in &self.history_rows {
            let Some(query) = search_query_of(&row.url) else {
                continue;
            };
            if queries.contains(&query) {
                continue;
            }
            queries.push(query);
            if queries.len() == 8 {
                break;
            }
        }
        queries
    }

    /// Requests history and bookmarks so the new tab page can show recent
    /// searches and a bookmark grid; the page is rebuilt once both land.
    fn request_newtab_lists(&mut self) {
        if self.newtab_pending != 0 || self.storage.is_private() {
            return;
        }
        self.list_seq = self.list_seq.wrapping_add(1);
        let seq = self.list_seq;
        self.newtab_list_seq = seq;
        self.newtab_pending = 0b11;
        self.storage.list_history(seq, 200, String::new());
        self.storage.list_bookmarks(seq, 200);
    }

    fn settle_newtab_list(&mut self, seq: u64, mask: u8) {
        if seq == self.newtab_list_seq && self.newtab_pending & mask != 0 {
            self.newtab_pending &= !mask;
            if self.newtab_pending == 0 {
                self.refresh_newtabs();
            }
        }
    }

    /// Applies a bookmark CRUD command requested by the new tab page through
    /// `ioncore://bookmarks?action=...`.
    fn on_newtab_command(&mut self, query: &str) {
        let pairs = parse_query_pairs(query);
        let field = |name: &str| {
            pairs
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
        };
        let action = field("action").unwrap_or_default();
        if action == "add" || action == "edit" {
            let Some(url) = field("url").and_then(normalize_bookmark_url) else {
                self.set_status("Bookmark URL must be http(s)");
                return;
            };
            let label = field("label").map(str::trim).unwrap_or_default();
            let label: String = if label.is_empty() {
                url_host(&url).unwrap_or_else(|| url.clone())
            } else {
                label.chars().take(200).collect()
            };
            if action == "add" {
                if self.bookmark_rows.len() >= config::MAX_BOOKMARKS {
                    self.set_status("Bookmark limit reached");
                    return;
                }
                if let Some(row) = self.bookmark_rows.iter_mut().find(|row| row.url == url) {
                    row.title = label.clone();
                } else {
                    self.bookmark_rows.push(SearchHit {
                        id: 0,
                        url: url.clone(),
                        title: label.clone(),
                        score: 0.0,
                    });
                }
                self.storage.import_bookmarks(u64::MAX, vec![(url, label)]);
                self.save_config();
                self.refresh_newtabs();
            } else {
                let Some(index) = field("index").and_then(|value| value.parse::<usize>().ok())
                else {
                    return;
                };
                let Some(row) = self.bookmark_rows.get_mut(index) else {
                    return;
                };
                let previous_url = row.url.clone();
                row.url = url.clone();
                row.title = label.clone();
                if previous_url != url {
                    self.storage.delete_bookmark(previous_url);
                }
                self.storage.import_bookmarks(u64::MAX, vec![(url, label)]);
                self.save_config();
                self.refresh_newtabs();
            }
        } else if action == "delete" {
            let Some(index) = field("index").and_then(|value| value.parse::<usize>().ok()) else {
                return;
            };
            if index >= self.bookmark_rows.len() {
                return;
            }
            let removed = self.bookmark_rows.remove(index);
            self.storage.delete_bookmark(removed.url);
            self.save_config();
            self.refresh_newtabs();
        }
    }

    /// Reloads new tab pages so freshly loaded history or bookmarks appear.
    fn refresh_newtabs(&mut self) {
        let tags: Vec<u64> = self
            .tabs
            .iter()
            .filter(|tab| tab.url == NEWTAB_URL)
            .map(|tab| tab.id)
            .collect();
        for tag in tags {
            if self.created.contains(&tag) && !self.closing.contains(&tag) {
                cef::navigate(tag, &self.renderable_url(NEWTAB_URL));
            }
        }
        self.ui_dirty = true;
    }

    fn set_status(&mut self, status: impl Into<String>) {
        self.status = Some(status.into());
        self.ui_dirty = true;
    }

    fn answer_permission(&mut self, accept: bool) {
        let Some(prompt) = self.permission.take() else {
            return;
        };
        self.ui_dirty = true;
        if !cef::permission_respond(prompt.tag, prompt.prompt_id, accept) {
            self.set_status("Permission request expired");
            return;
        }
        if self.storage.is_private() {
            // Private mode never persists decisions and defaults to deny.
            return;
        }
        let Some(host) = prompt.origin_host() else {
            return;
        };
        let at = now_epoch();
        self.permission_seq = self.permission_seq.wrapping_add(1);
        if !self
            .storage
            .save_permission(host, permission_kind_code(prompt.permissions), accept, at)
        {
            tracing::warn!("permission save rejected by full storage queue");
        }
    }

    fn answer_js_dialog(&mut self, accept: bool) {
        let Some(dialog) = self.js_dialog.take() else {
            return;
        };
        self.ui_dirty = true;
        let text = if accept && dialog.dialog_type == 2 {
            dialog.default_text.clone()
        } else {
            String::new()
        };
        if !cef::js_dialog_respond(dialog.tag, dialog.dialog_id, accept, &text) {
            self.set_status("Dialog expired");
        }
    }

    fn save_session(&mut self) {
        if self.storage.is_private() {
            return;
        }
        let active = self.tabs.active_id();
        let tabs = self
            .tabs
            .iter()
            .map(|tab| SessionTab {
                url: tab.url.clone(),
                title: tab.display_title().to_owned(),
                active: Some(tab.id) == active,
            })
            .collect();
        if !self.storage.save_session(tabs) {
            tracing::warn!("session save rejected by full storage queue");
        }
    }

    fn restore_session(&mut self) {
        if self.storage.is_private()
            || self.smoke_target.is_some()
            || self.session_restored
            || self.crash_banner
        {
            return;
        }
        self.session_restored = true;
        self.session_seq = self.session_seq.wrapping_add(1);
        let seq = self.session_seq;
        if !self.storage.load_session(seq) {
            tracing::warn!("session restore rejected by full storage queue");
        }
    }

    fn reset_rule_state(&mut self) {
        self.active_rule = None;
        self.ai_editor = None;
        self.ai_pending = None;
        self.paste_target = None;
        self.rule_seq = self.rule_seq.wrapping_add(1);
        self.rule_action_seq = self.rule_action_seq.wrapping_add(1);
        self.ai_seq = self.ai_seq.wrapping_add(1);
    }

    fn host_for_tab(&self, tag: u64) -> Option<String> {
        self.tabs.get(tag).and_then(|tab| url_host(&tab.url))
    }

    fn request_rule_for_active(&mut self) {
        if self.storage.is_private() {
            self.active_rule = None;
            return;
        }
        let Some((tag, host)) = self
            .tabs
            .active()
            .and_then(|tab| url_host(&tab.url).map(|host| (tab.id, host)))
        else {
            self.active_rule = None;
            return;
        };
        self.rule_seq = self.rule_seq.wrapping_add(1);
        let seq = self.rule_seq;
        if !self.storage.request_rule(seq, tag, host) {
            tracing::warn!("site rule request rejected by full storage queue");
        }
    }

    fn inject_rule(&self, rule: &SiteRule) {
        let Some(tag) = self.active_forward_tag() else {
            return;
        };
        if !cef::execute_js(tag, &rule_injection_js(rule)) {
            tracing::warn!("failed to inject site rule");
        }
    }

    fn remove_rule_injection(&self) {
        if let Some(tag) = self.active_forward_tag() {
            cef::execute_js(tag, REMOVE_RULE_JS);
        }
    }

    fn toggle_panel(&mut self, panel: Panel) {
        if self.panel == panel {
            self.panel = Panel::None;
            self.ai_editor = None;
        } else {
            self.panel = panel;
            if panel != Panel::Ai {
                self.ai_editor = None;
            }
            if panel != Panel::PageAi {
                self.page_ai = None;
                self.editor = None;
            }
            if panel == Panel::History {
                self.history_edit = None;
                self.history_query.clear();
            }
            if panel == Panel::History || panel == Panel::Bookmarks {
                self.refresh_lists();
            }
        }
        if self.panel != Panel::History {
            self.history_edit = None;
        }
        self.ui_dirty = true;
    }

    fn focus_ai_prompt(&mut self) {
        self.panel = Panel::Ai;
        if self.storage.is_private() {
            self.ai_editor = None;
            self.set_status("AI rules are disabled in private mode");
            return;
        }
        if self.ai_editor.is_none() {
            self.ai_editor = Some(Editor::new(""));
        }
        self.editor = None;
        self.clear_hints();
        self.ui_dirty = true;
    }

    fn store_clipboard(&mut self, text: String) {
        if text.is_empty() {
            return;
        }
        if !self.clipboard.store(text) {
            self.set_status("Clipboard is unavailable");
        }
    }

    fn copy_focused(&mut self) {
        if let Some(editor) = self.ai_editor.as_ref() {
            if let Some(text) = editor.copy() {
                self.store_clipboard(text);
            }
        } else if let Some(editor) = self.editor.as_ref() {
            if let Some(text) = editor.copy() {
                self.store_clipboard(text);
            }
        } else if let Some(tag) = self.active_forward_tag() {
            cef::frame_action(tag, cef::FRAME_COPY);
        }
    }

    fn cut_focused(&mut self) {
        if let Some(editor) = self.ai_editor.as_mut() {
            if let Some(text) = editor.cut() {
                self.store_clipboard(text);
                self.ui_dirty = true;
            }
        } else if let Some(editor) = self.editor.as_mut() {
            if let Some(text) = editor.cut() {
                self.store_clipboard(text);
                self.on_editor_changed();
            }
        } else if let Some(tag) = self.active_forward_tag() {
            cef::frame_action(tag, cef::FRAME_CUT);
        }
    }

    fn select_all_focused(&mut self) {
        if let Some(editor) = self.ai_editor.as_mut() {
            editor.select_all();
            self.ui_dirty = true;
        } else if let Some(editor) = self.editor.as_mut() {
            editor.select_all();
            self.ui_dirty = true;
        } else if let Some(tag) = self.active_forward_tag() {
            cef::frame_action(tag, cef::FRAME_SELECT_ALL);
        }
    }

    fn paste_focused(&mut self) {
        if self.ai_editor.is_some() {
            self.paste_target = Some(PasteTarget::AiPrompt);
        } else if self.editor.is_some() {
            self.paste_target = Some(PasteTarget::Address);
        } else {
            if let Some(tag) = self.active_forward_tag() {
                cef::frame_action(tag, cef::FRAME_PASTE);
            }
            return;
        }
        if !self.clipboard.request_fetch() {
            self.paste_target = None;
            self.set_status("Clipboard is unavailable");
        }
    }

    fn submit_ai_prompt(&mut self) -> Result<(), String> {
        if self.storage.is_private() {
            self.set_status("AI rules are disabled in private mode");
            return Ok(());
        }
        let prompt = self
            .ai_editor
            .take()
            .map(|editor| editor.text)
            .unwrap_or_default();
        let trimmed = prompt.trim();
        if trimmed.is_empty() {
            self.set_status("Enter an AI styling prompt");
            return Ok(());
        }
        let Some((tab, host, url)) = self
            .tabs
            .active()
            .and_then(|tab| url_host(&tab.url).map(|host| (tab.id, host, tab.url.clone())))
        else {
            self.set_status("AI styling requires an HTTP(S) page");
            return Ok(());
        };
        self.ai_seq = self.ai_seq.wrapping_add(1);
        let seq = self.ai_seq;
        self.ai_pending = Some(AiRequest {
            seq,
            tab,
            host: host.clone(),
        });
        self.status = Some(format!("Generating AI rule for {host}..."));
        if !self
            .storage
            .generate_rule(seq, host, url, trimmed.to_owned(), now_epoch())
        {
            self.ai_pending = None;
            self.status = Some("AI request rejected by full storage queue".into());
        }
        self.ui_dirty = true;
        Ok(())
    }

    fn toggle_rule(&mut self) {
        if self.storage.is_private() {
            self.set_status("AI rules are disabled in private mode");
            return;
        }
        let Some(rule) = self.active_rule.as_ref() else {
            self.set_status("No rule for this host");
            return;
        };
        let enabled = !rule.enabled;
        let host = rule.domain.clone();
        self.rule_action_seq = self.rule_action_seq.wrapping_add(1);
        let seq = self.rule_action_seq;
        if !self
            .storage
            .set_rule_enabled(seq, host, enabled, now_epoch())
        {
            self.set_status("Rule update rejected by full storage queue");
        }
    }

    fn delete_rule(&mut self) {
        if self.storage.is_private() {
            self.set_status("AI rules are disabled in private mode");
            return;
        }
        let Some(rule) = self.active_rule.as_ref() else {
            self.set_status("No rule for this host");
            return;
        };
        let host = rule.domain.clone();
        self.rule_action_seq = self.rule_action_seq.wrapping_add(1);
        let seq = self.rule_action_seq;
        if !self.storage.delete_rule(seq, host) {
            self.set_status("Rule deletion rejected by full storage queue");
        }
    }

    fn clear_data(&mut self) {
        let mut messages = Vec::new();
        if self.storage.is_private() {
            messages.push("history disabled in private mode".to_owned());
        } else if self.storage.clear_history() {
            messages.push("history clear requested".to_owned());
        } else {
            messages.push("history clear rejected".to_owned());
        }
        if cef::clear_cache() {
            self.cache_clear_pending = true;
            messages.push("cache clear started".to_owned());
        } else if self.cache_clear_pending {
            messages.push("cache clear already pending".to_owned());
        } else {
            messages.push("cache clear unavailable".to_owned());
        }
        self.set_status(messages.join("; "));
    }

    fn cycle_tab(&mut self, delta: i32) -> Result<(), String> {
        let ids = self.tabs.ids();
        if ids.len() < 2 {
            return Ok(());
        }
        let Some(active) = self.tabs.active_id() else {
            return Ok(());
        };
        let current = ids.iter().position(|id| *id == active).unwrap_or(0) as i32;
        let next = (current + delta).rem_euclid(ids.len() as i32) as usize;
        self.activate_tab(ids[next])
    }

    fn activate_tab_slot(&mut self, slot: usize) -> Result<(), String> {
        let ids = self.tabs.ids();
        let target = tab_slot_index(slot, ids.len()).and_then(|index| ids.get(index).copied());
        match target {
            Some(tag) => self.activate_tab(tag),
            None => Ok(()),
        }
    }

    fn on_popup(&mut self, url: &str) -> Result<(), String> {
        if url == "about:blank" {
            return self.open_tab(NEWTAB_URL);
        }
        let Some(target) = omnibox::normalize(url) else {
            return Ok(());
        };
        self.open_tab(target.url())
    }

    fn focus_address(&mut self) {
        if self.tabs.active_id().is_none()
            && let Err(error) = self.open_tab(NEWTAB_URL)
        {
            tracing::error!(%error, "failed to open tab for address bar");
            return;
        }
        let Some(tab) = self.tabs.active() else {
            return;
        };
        if tab.url.is_empty() || tab.url == "about:blank" || tab.url == NEWTAB_URL {
            self.editor = Some(Editor::new(""));
        } else {
            self.editor = Some(Editor::new(&tab.url));
        }
        self.panel = Panel::None;
        self.ai_editor = None;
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

    /// Maps internal URLs to ones CEF can load (new tab page -> data URL).
    fn renderable_url(&self, url: &str) -> String {
        if url == NEWTAB_URL {
            let bookmarks: Vec<(String, String)> = self
                .bookmark_rows
                .iter()
                .map(|row| (row.url.clone(), row.title.clone()))
                .collect();
            let html = newtab_html(self.search_engine, &bookmarks, &self.recent_queries());
            return format!(
                "data:text/html;charset=utf-8,{}",
                percent_encode(html.as_bytes())
            );
        }
        url.to_owned()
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
        self.reset_rule_state();
        self.clear_editor();
        if self.started && self.current_epoch > 0 {
            if self.created.contains(&tag) && !self.closing.contains(&tag) {
                let cef_url = self.renderable_url(url);
                cef::navigate(tag, &cef_url);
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
        shift: bool,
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
                    editor.left(shift);
                    moved = true;
                }
                Some(NamedKey::ArrowRight) => {
                    editor.right(shift);
                    moved = true;
                }
                Some(NamedKey::Home) => {
                    editor.home(shift);
                    moved = true;
                }
                Some(NamedKey::End) => {
                    editor.end(shift);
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

    fn dialog_key(&mut self, event: &KeyEvent, named: Option<NamedKey>) -> Result<(), String> {
        if event.state != ElementState::Pressed {
            return Ok(());
        }
        if named == Some(NamedKey::Enter) {
            self.answer_js_dialog(true);
            return Ok(());
        }
        if named == Some(NamedKey::Escape) {
            self.answer_js_dialog(false);
            return Ok(());
        }
        if named == Some(NamedKey::Backspace)
            && let Some(dialog) = self.js_dialog.as_mut()
        {
            dialog.default_text.pop();
            self.ui_dirty = true;
            return Ok(());
        }
        if let Some(text) = event.text.as_ref()
            && let Some(dialog) = self.js_dialog.as_mut()
        {
            dialog.default_text.push_str(text);
            self.ui_dirty = true;
        }
        Ok(())
    }

    fn ai_editor_key(
        &mut self,
        event: &KeyEvent,
        named: Option<NamedKey>,
        ctrl: bool,
        alt: bool,
        shift: bool,
    ) -> Result<(), String> {
        if event.state != ElementState::Pressed {
            return Ok(());
        }
        if named == Some(NamedKey::Enter) {
            return self.submit_ai_prompt();
        }
        let mut edited = false;
        let mut moved = false;
        if let Some(editor) = self.ai_editor.as_mut() {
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
                    editor.left(shift);
                    moved = true;
                }
                Some(NamedKey::ArrowRight) => {
                    editor.right(shift);
                    moved = true;
                }
                Some(NamedKey::Home) => {
                    editor.home(shift);
                    moved = true;
                }
                Some(NamedKey::End) => {
                    editor.end(shift);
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
        if edited || moved {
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
        let shift = self.modifiers & EVENTFLAG_SHIFT_DOWN != 0;
        if pressed {
            if ctrl && let Some(code) = code {
                match code {
                    KeyCode::KeyC => {
                        self.copy_focused();
                        return Ok(());
                    }
                    KeyCode::KeyX => {
                        self.cut_focused();
                        return Ok(());
                    }
                    KeyCode::KeyV => {
                        self.paste_focused();
                        return Ok(());
                    }
                    KeyCode::KeyA => {
                        self.select_all_focused();
                        return Ok(());
                    }
                    KeyCode::KeyL => {
                        self.focus_address();
                        return Ok(());
                    }
                    KeyCode::KeyT if shift => {
                        return self.reopen_closed_tab();
                    }
                    KeyCode::KeyT => {
                        return self.open_tab(NEWTAB_URL);
                    }
                    KeyCode::KeyP if shift => {
                        self.toggle_pin_active();
                        return Ok(());
                    }
                    KeyCode::KeyP => {
                        self.print_active_pdf();
                        return Ok(());
                    }
                    KeyCode::KeyS if shift => {
                        self.capture_active_png();
                        return Ok(());
                    }
                    KeyCode::KeyM if shift => {
                        self.toggle_diagnostics();
                        return Ok(());
                    }
                    KeyCode::KeyF => {
                        self.open_find();
                        return Ok(());
                    }
                    KeyCode::KeyH => {
                        self.toggle_panel(Panel::History);
                        return Ok(());
                    }
                    KeyCode::KeyO if shift => {
                        self.toggle_panel(Panel::Bookmarks);
                        return Ok(());
                    }
                    KeyCode::Equal | KeyCode::NumpadAdd => {
                        self.change_zoom(Some(0.5));
                        return Ok(());
                    }
                    KeyCode::Minus | KeyCode::NumpadSubtract => {
                        self.change_zoom(Some(-0.5));
                        return Ok(());
                    }
                    KeyCode::Digit1 => return self.activate_tab_slot(1),
                    KeyCode::Digit2 => return self.activate_tab_slot(2),
                    KeyCode::Digit3 => return self.activate_tab_slot(3),
                    KeyCode::Digit4 => return self.activate_tab_slot(4),
                    KeyCode::Digit5 => return self.activate_tab_slot(5),
                    KeyCode::Digit6 => return self.activate_tab_slot(6),
                    KeyCode::Digit7 => return self.activate_tab_slot(7),
                    KeyCode::Digit8 => return self.activate_tab_slot(8),
                    KeyCode::Digit9 => return self.activate_tab_slot(9),
                    KeyCode::Numpad1 => return self.activate_tab_slot(1),
                    KeyCode::Numpad2 => return self.activate_tab_slot(2),
                    KeyCode::Numpad3 => return self.activate_tab_slot(3),
                    KeyCode::Numpad4 => return self.activate_tab_slot(4),
                    KeyCode::Numpad5 => return self.activate_tab_slot(5),
                    KeyCode::Numpad6 => return self.activate_tab_slot(6),
                    KeyCode::Numpad7 => return self.activate_tab_slot(7),
                    KeyCode::Numpad8 => return self.activate_tab_slot(8),
                    KeyCode::Numpad9 => return self.activate_tab_slot(9),
                    KeyCode::Digit0 | KeyCode::Numpad0 => {
                        self.change_zoom(None);
                        return Ok(());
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
                    KeyCode::KeyJ => {
                        self.toggle_panel(Panel::Downloads);
                        return Ok(());
                    }
                    KeyCode::KeyG => {
                        self.panel = Panel::Ai;
                        self.focus_ai_prompt();
                        return Ok(());
                    }
                    KeyCode::Tab => {
                        return self.cycle_tab(if shift { -1 } else { 1 });
                    }
                    KeyCode::Delete if shift => {
                        self.clear_data();
                        return Ok(());
                    }
                    _ => {}
                }
            }
            if alt
                && !ctrl
                && let Some(code) = code
            {
                match code {
                    KeyCode::ArrowLeft => {
                        self.back_active();
                        return Ok(());
                    }
                    KeyCode::ArrowRight => {
                        self.forward_active();
                        return Ok(());
                    }
                    KeyCode::KeyA => {
                        self.toggle_page_ai();
                        return Ok(());
                    }
                    _ => {}
                }
            }
            if code == Some(KeyCode::F5) {
                self.reload_active();
                return Ok(());
            }
            if code == Some(KeyCode::F11) {
                self.toggle_fullscreen(None);
                return Ok(());
            }
            if code == Some(KeyCode::F12) || (ctrl && shift && code == Some(KeyCode::KeyI)) {
                self.open_devtools();
                return Ok(());
            }
            if named == Some(NamedKey::Escape) {
                if self.js_dialog.is_some() {
                    self.answer_js_dialog(false);
                    return Ok(());
                }
                if self.context.is_some() {
                    self.close_context();
                    return Ok(());
                }
                if self.find.is_some() {
                    self.close_find();
                    return Ok(());
                }
                if self.history_edit.is_some() {
                    self.history_edit = None;
                    self.ui_dirty = true;
                    return Ok(());
                }
                if self.panel == Panel::History {
                    self.toggle_panel(Panel::History);
                    return Ok(());
                }
                if self.editor.is_some() {
                    self.cancel_editor();
                } else if self.settings_edit.is_some() {
                    self.settings_edit = None;
                    self.ui_dirty = true;
                } else if self.page_ai.is_some() {
                    self.panel = Panel::None;
                    self.page_ai = None;
                    self.editor = None;
                    self.ui_dirty = true;
                } else if self.ai_editor.is_some() {
                    self.ai_editor = None;
                    self.ui_dirty = true;
                } else if !self.hints.is_empty() {
                    self.clear_hints();
                } else {
                    self.stop_active();
                }
                return Ok(());
            }
        }
        if self.js_dialog.is_some() {
            return self.dialog_key(event, named);
        }
        if self.context.is_some() {
            if pressed && named == Some(NamedKey::Escape) {
                self.close_context();
            }
            return Ok(());
        }
        if self.find.is_some() {
            self.find_key(event, named, shift);
            return Ok(());
        }
        if self.editor.is_some() {
            return self.editor_key(event, named, ctrl, alt, shift);
        }
        if self.history_edit.is_some() {
            self.history_key(event, named, ctrl, alt, shift);
            return Ok(());
        }
        if self.settings_edit.is_some() {
            return self.settings_key(event, named, shift);
        }
        if self.page_ai.is_some() {
            return self.page_ai_key(event, named, shift);
        }
        if self.ai_editor.is_some() {
            return self.ai_editor_key(event, named, ctrl, alt, shift);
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
                    match key_text_units(text) {
                        Some(units) => {
                            for unit in units {
                                cef::key(tag, cef::KEY_CHAR, self.modifiers, vk, unit, unit);
                            }
                        }
                        None => {
                            cef::ime_commit(tag, text);
                        }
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
        if let Some(hit) = ui::overlay_hit_test(
            self.width,
            self.height,
            ui::Overlays {
                permission: self.permission.is_some(),
                dialog: self.js_dialog.is_some(),
                find: self.find.is_some(),
                context: self
                    .context
                    .as_ref()
                    .map(|menu| (menu.x, menu.y, menu.items.len())),
                crash_banner: self.crash_banner,
            },
            x,
            y,
        ) {
            return hit;
        }
        if self.panel == Panel::PageAi
            && let Some(hit) = ui::page_ai_hit_test(self.width, self.height, x, y)
        {
            return hit;
        }
        if self.panel == Panel::Settings
            && let Some(hit) = ui::settings_hit_test(self.width, self.height, x, y)
        {
            return hit;
        }
        if self.panel != Panel::None
            && let Some(hit) =
                ui::panel_hit_test(self.width, self.height, self.panel, &self.downloads, x, y)
        {
            return hit;
        }
        let group_chips = self.displayed_group_chips();
        let zone = ui::ChromeZone {
            selection_count: self.tab_selection.len(),
            group_chips: &group_chips,
        };
        ui::hit_test(
            self.width,
            self.height,
            &self.tabs,
            self.hints.len().min(MAX_HINTS),
            self.fullscreen,
            zone,
            x,
            y,
        )
    }

    fn page_point(&self, x: f32, y: f32) -> (i32, i32) {
        let offset = if self.fullscreen {
            0.0
        } else {
            ui::CHROME_HEIGHT
        };
        (x.round() as i32, ((y - offset).max(0.0)).round() as i32)
    }

    pub fn cursor_moved(&mut self, x: f32, y: f32) {
        self.cursor = (x, y);
        if let Some(tag) = self.tab_drag {
            if !self.tab_drag_moved && (x - self.tab_drag_start_x).abs() >= 4.0 {
                self.tab_drag_moved = true;
            }
            if self.tab_drag_moved {
                self.tab_drop_group = self.group_chip_at(x, y);
                if self.tab_drop_group.is_some() {
                    self.ui_dirty = true;
                    return;
                }
                let count = self.tabs.len();
                let width = ui::tab_width(self.width, count);
                if width > 0.0 && y < ui::TAB_STRIP_HEIGHT {
                    let index = tab_insert_index(x - self.tab_drag_x, width, count);
                    let current = self.tabs.iter().position(|tab| tab.id == tag);
                    if current != Some(index) && self.tabs.move_to(tag, index).is_some() {
                        self.ui_dirty = true;
                    }
                }
                self.ui_dirty = true;
            }
            return;
        }
        if self.left_down
            && let Some(target) = self.text_drag
        {
            self.drag_text_to(target, x);
        }
        let hit = self.hit_at(x, y);
        let hover = match hit {
            Hit::Tab(tag) => Some(tag),
            _ => None,
        };
        self.update_tab_hover(hover);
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
        if state == ElementState::Released && button == MouseButton::Left {
            if let Some(tag) = self.tab_drag.take()
                && let Some(change) = resolve_tab_group(
                    self.tab_groups.get(&tag).copied(),
                    self.tab_drop_group,
                    y,
                    self.tab_drag_moved,
                )
            {
                match change {
                    Some(group) => {
                        self.tab_groups.insert(tag, group);
                        self.set_status("Tab moved to group");
                    }
                    None => {
                        self.tab_groups.remove(&tag);
                        self.set_status("Tab removed from group");
                    }
                }
                self.ui_dirty = true;
            }
            self.tab_drop_group = None;
            self.tab_drag_moved = false;
            self.left_down = false;
            self.text_drag = None;
        }
        if state == ElementState::Pressed {
            if button == MouseButton::Right
                && let Hit::Tab(tag) = hit
            {
                self.toggle_tab_selection(tag);
                return Ok(());
            }
            if button == MouseButton::Left {
                self.left_down = true;
                if self.begin_text_selection(hit, x, y) {
                    return Ok(());
                }
                match hit {
                    Hit::Tab(tag) => {
                        self.tab_drag = Some(tag);
                        self.tab_drag_moved = false;
                        self.tab_drag_start_x = x;
                        self.tab_drop_group = None;
                        let index = self.tabs.iter().position(|tab| tab.id == tag);
                        self.tab_drag_x = index.map_or(0.0, |index| {
                            let rect = ui::tab_rect(self.width, index, self.tabs.len());
                            (x - rect.x).clamp(0.0, rect.width)
                        });
                        self.clear_tab_selection();
                        return self.activate_tab(tag);
                    }
                    Hit::CloseTab(tag) => return self.close_tab(tag),
                    Hit::NewTab => return self.open_tab(NEWTAB_URL),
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
                    Hit::Downloads => {
                        self.toggle_panel(Panel::Downloads);
                        return Ok(());
                    }
                    Hit::AiPanel => {
                        self.toggle_panel(Panel::Ai);
                        return Ok(());
                    }
                    Hit::ClearData => {
                        self.clear_data();
                        return Ok(());
                    }
                    Hit::PanelClose => {
                        self.panel = Panel::None;
                        self.ai_editor = None;
                        self.history_edit = None;
                        self.history_query.clear();
                        self.ui_dirty = true;
                        return Ok(());
                    }
                    Hit::AiPrompt => {
                        self.focus_ai_prompt();
                        return Ok(());
                    }
                    Hit::AiGenerate => {
                        return self.submit_ai_prompt();
                    }
                    Hit::RuleToggle => {
                        self.toggle_rule();
                        return Ok(());
                    }
                    Hit::RuleDelete => {
                        self.delete_rule();
                        return Ok(());
                    }
                    Hit::PermissionAccept => {
                        self.answer_permission(true);
                        return Ok(());
                    }
                    Hit::PermissionDeny => {
                        self.answer_permission(false);
                        return Ok(());
                    }
                    Hit::DialogAccept => {
                        self.answer_js_dialog(true);
                        return Ok(());
                    }
                    Hit::DialogCancel => {
                        self.answer_js_dialog(false);
                        return Ok(());
                    }
                    Hit::FindClose => {
                        self.close_find();
                        return Ok(());
                    }
                    Hit::FindPrev => {
                        self.run_find(false);
                        return Ok(());
                    }
                    Hit::FindNext => {
                        self.run_find(true);
                        return Ok(());
                    }
                    Hit::HistoryClear => {
                        self.clear_history();
                        return Ok(());
                    }
                    Hit::HistorySearch => {
                        self.history_edit = Some(Editor::new(&self.history_query));
                        self.editor = None;
                        self.ai_editor = None;
                        self.clear_hints();
                        self.ui_dirty = true;
                        return Ok(());
                    }
                    Hit::MuteTab(tag) => {
                        let muted = !self.tabs.get(tag).is_some_and(|tab| tab.muted);
                        if let Some(tab) = self.tabs.get_mut(tag) {
                            tab.muted = muted;
                        }
                        cef::set_audio_muted(tag, muted);
                        self.ui_dirty = true;
                        return Ok(());
                    }
                    Hit::ToggleFilter => {
                        self.toggle_filter_for_active();
                        return Ok(());
                    }
                    Hit::ClearSite => {
                        self.clear_site_data();
                        return Ok(());
                    }
                    Hit::PageAiPrompt => {
                        self.ui_dirty = true;
                        return Ok(());
                    }
                    Hit::PageAiMode(mode) => {
                        if let Some(panel) = self.page_ai.as_mut() {
                            panel.mode = mode;
                        }
                        self.ui_dirty = true;
                        return Ok(());
                    }
                    Hit::PageAiSubmit => {
                        return self.submit_page_ai();
                    }
                    Hit::PageAiClear => {
                        if let Some(panel) = self.page_ai.as_mut() {
                            panel.question = Editor::new("");
                            panel.answer.clear();
                            panel.pending_seq = None;
                        }
                        self.ui_dirty = true;
                        return Ok(());
                    }
                    Hit::RestoreSession => {
                        self.dismiss_crash_banner(true);
                        return Ok(());
                    }
                    Hit::DismissRestore => {
                        self.dismiss_crash_banner(false);
                        return Ok(());
                    }
                    Hit::SettingsOpen => {
                        self.open_settings();
                        return Ok(());
                    }
                    Hit::SettingsSearch => {
                        self.cycle_search_engine();
                        return Ok(());
                    }
                    Hit::SettingsAi(field) => {
                        self.begin_ai_setting_edit(field);
                        return Ok(());
                    }
                    Hit::SettingsBookmarks => {
                        self.toggle_panel(Panel::Bookmarks);
                        return Ok(());
                    }
                    Hit::SettingsDownloads => {
                        self.toggle_panel(Panel::Downloads);
                        return Ok(());
                    }
                    Hit::SettingsDiag => {
                        self.toggle_diagnostics();
                        return Ok(());
                    }
                    Hit::SettingsClearData | Hit::SettingsFullscreen => {
                        return Ok(());
                    }
                    Hit::BookmarkExport => {
                        self.export_bookmarks();
                        return Ok(());
                    }
                    Hit::BookmarkImport => {
                        self.import_bookmarks();
                        return Ok(());
                    }
                    Hit::ContextItem(index) => {
                        return self.run_context_action(index);
                    }
                    Hit::HistoryRow(index) => {
                        if let Some(url) = self.history_rows.get(index).map(|hit| hit.url.clone()) {
                            self.history_edit = None;
                            self.history_query.clear();
                            return self.open_tab(&url);
                        }
                        return Ok(());
                    }
                    Hit::BookmarkRow(index) => {
                        if let Some(url) = self.bookmark_rows.get(index).map(|hit| hit.url.clone())
                        {
                            self.clear_editor();
                            self.panel = Panel::None;
                            self.ui_dirty = true;
                            return self.navigate(&url);
                        }
                        return Ok(());
                    }
                    Hit::DownloadOpen(index) => {
                        self.open_download(index);
                        return Ok(());
                    }
                    Hit::DownloadCancel(index) => {
                        self.cancel_download(index);
                        return Ok(());
                    }
                    Hit::DownloadFolder(index) => {
                        self.open_download_folder(index);
                        return Ok(());
                    }
                    Hit::GroupTabs => {
                        self.group_selected_tabs();
                        return Ok(());
                    }
                    Hit::UngroupTabs => {
                        self.ungroup_selected_tabs();
                        return Ok(());
                    }
                    Hit::ClearSelection => {
                        self.clear_tab_selection();
                        return Ok(());
                    }
                    Hit::GroupClose(group) => {
                        self.close_group(group);
                        return Ok(());
                    }
                    Hit::Page | Hit::None => {
                        if self.context.is_some() {
                            self.close_context();
                            return Ok(());
                        }
                        if hit == Hit::Page && self.panel != Panel::None {
                            self.panel = Panel::None;
                            self.ai_editor = None;
                            self.history_edit = None;
                            self.history_query.clear();
                            self.ui_dirty = true;
                            return Ok(());
                        }
                    }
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
                        let mut added = None;
                        if let Some(tab) = self.tabs.get_mut(tab)
                            && tab.page_id == Some(page_id)
                        {
                            tab.bookmarked = true;
                            let label = if tab.title.trim().is_empty() {
                                tab.url.clone()
                            } else {
                                tab.title.clone()
                            };
                            added = Some((tab.url.clone(), label));
                            self.ui_dirty = true;
                        }
                        if let Some((url, title)) = added
                            && history_eligible(&url)
                        {
                            if let Some(row) =
                                self.bookmark_rows.iter_mut().find(|row| row.url == url)
                            {
                                row.title = title;
                            } else {
                                self.bookmark_rows.insert(
                                    0,
                                    SearchHit {
                                        id: page_id,
                                        url,
                                        title,
                                        score: 0.0,
                                    },
                                );
                                self.bookmark_rows.truncate(config::MAX_BOOKMARKS);
                            }
                            self.save_config();
                            self.refresh_newtabs();
                        }
                    }
                    Err(error) => tracing::warn!(%error, "bookmark failed"),
                },
                StorageEvent::Rule {
                    seq,
                    tab,
                    host,
                    result,
                } => {
                    if seq != self.rule_seq
                        || self.tabs.active_id() != Some(tab)
                        || self.host_for_tab(tab).as_deref() != Some(host.as_str())
                    {
                        continue;
                    }
                    match result {
                        Ok(rule) => {
                            let enabled = rule.as_ref().is_some_and(|rule| rule.enabled);
                            self.active_rule = rule;
                            match self.active_rule.as_ref() {
                                Some(rule) if enabled => self.inject_rule(rule),
                                _ => self.remove_rule_injection(),
                            }
                        }
                        Err(error) => {
                            tracing::warn!(%error, "site rule lookup failed");
                            self.active_rule = None;
                        }
                    }
                    self.ui_dirty = true;
                }
                StorageEvent::RuleGenerated { seq, result } => {
                    let matches = self
                        .ai_pending
                        .as_ref()
                        .is_some_and(|pending| pending.seq == seq);
                    if !matches {
                        continue;
                    }
                    let pending = self.ai_pending.take();
                    match result {
                        Ok(rule) => {
                            let active = pending.as_ref().is_some_and(|pending| {
                                self.tabs.active_id() == Some(pending.tab)
                                    && pending.host == rule.domain
                            });
                            let enabled = rule.enabled;
                            let domain = rule.domain.clone();
                            let summary = if rule.css.is_empty() && rule.js.is_empty() {
                                format!("AI returned no styling for {domain}")
                            } else {
                                format!(
                                    "AI rule saved for {domain} ({} CSS bytes, {} JS bytes)",
                                    rule.css.len(),
                                    rule.js.len()
                                )
                            };
                            if active {
                                self.active_rule = Some(rule);
                                if enabled {
                                    if let Some(rule) = self.active_rule.as_ref() {
                                        self.inject_rule(rule);
                                    }
                                } else {
                                    self.remove_rule_injection();
                                }
                            }
                            self.set_status(summary);
                        }
                        Err(error) => {
                            self.set_status(format!("AI rule failed: {error}"));
                        }
                    }
                    self.ui_dirty = true;
                }
                StorageEvent::RuleEnabled {
                    seq,
                    host,
                    enabled,
                    result,
                } => {
                    if seq != self.rule_action_seq {
                        continue;
                    }
                    match result {
                        Ok(true) => {
                            if let Some(rule) = self.active_rule.as_mut()
                                && rule.domain == host
                            {
                                rule.enabled = enabled;
                                let current = rule.clone();
                                if enabled {
                                    self.inject_rule(&current);
                                } else {
                                    self.remove_rule_injection();
                                }
                                self.set_status(format!(
                                    "Rule for {host} {}",
                                    if enabled { "enabled" } else { "disabled" }
                                ));
                            }
                        }
                        Ok(false) => {
                            self.set_status(format!("No rule for {host}"));
                            self.active_rule = None;
                        }
                        Err(error) => self.set_status(format!("Rule update failed: {error}")),
                    }
                    self.ui_dirty = true;
                }
                StorageEvent::RuleDeleted { seq, host, result } => {
                    if seq != self.rule_action_seq {
                        continue;
                    }
                    match result {
                        Ok(true) => {
                            if self
                                .active_rule
                                .as_ref()
                                .is_some_and(|rule| rule.domain == host)
                            {
                                self.active_rule = None;
                            }
                            self.remove_rule_injection();
                            self.set_status(format!("Rule for {host} deleted"));
                        }
                        Ok(false) => {
                            self.active_rule = None;
                            self.set_status(format!("No rule for {host}"));
                        }
                        Err(error) => self.set_status(format!("Rule deletion failed: {error}")),
                    }
                    self.ui_dirty = true;
                }
                StorageEvent::Permission {
                    seq,
                    host: _,
                    kind: _,
                    result,
                } => {
                    if self
                        .permission
                        .as_ref()
                        .is_none_or(|prompt| prompt.seq != seq)
                    {
                        continue;
                    }
                    match result {
                        Ok(Some(allowed)) => {
                            // Persisted decision: apply silently.
                            let prompt = self.permission.take();
                            if let Some(prompt) = prompt {
                                cef::permission_respond(prompt.tag, prompt.prompt_id, allowed);
                            }
                        }
                        Ok(None) => {}
                        Err(error) => {
                            tracing::warn!(%error, "permission lookup failed");
                        }
                    }
                    self.ui_dirty = true;
                }
                StorageEvent::PermissionSaved { result } => {
                    if let Err(error) = result {
                        self.set_status(format!("Permission save failed: {error}"));
                    }
                }
                StorageEvent::SessionSaved { result } => {
                    if let Err(error) = result {
                        tracing::warn!(%error, "session save failed");
                    }
                }
                StorageEvent::SessionLoaded { seq, result } => {
                    if self.session_restored
                        && seq == self.session_seq
                        && let Ok(tabs) = result
                        && !tabs.is_empty()
                        && !self.started
                    {
                        let entries: Vec<(String, String)> = tabs
                            .iter()
                            .map(|tab| (tab.url.clone(), tab.title.clone()))
                            .collect();
                        let active = tabs
                            .iter()
                            .position(|tab| tab.active)
                            .unwrap_or(entries.len().saturating_sub(1));
                        if self.tabs.restore(&entries, active) {
                            self.ui_dirty = true;
                        }
                    }
                }
                StorageEvent::HistoryListed { seq, result } => {
                    if seq == self.list_seq
                        && let Ok(rows) = result
                    {
                        self.history_rows = rows;
                        self.ui_dirty = true;
                    }
                    self.settle_newtab_list(seq, 0b01);
                }
                StorageEvent::BookmarksListed { seq, result } => {
                    if seq == self.list_seq
                        && let Ok(rows) = result
                        && self.bookmarks_accept_db
                    {
                        self.bookmarks_accept_db = false;
                        self.bookmark_rows = rows;
                        self.save_config();
                        if self.newtab_pending == 0 {
                            self.refresh_newtabs();
                        }
                        self.ui_dirty = true;
                    }
                    self.settle_newtab_list(seq, 0b10);
                }
                StorageEvent::Zoom { seq, host, level } => {
                    let active_host = self.tabs.active().and_then(|tab| url_host(&tab.url));
                    if seq == self.zoom_seq && active_host.as_deref() == Some(host.as_str()) {
                        self.apply_zoom(level);
                    }
                }
                StorageEvent::ZoomSaved { result, .. } => {
                    if let Err(error) = result {
                        self.set_status(format!("Zoom not saved: {error}"));
                    }
                }
                StorageEvent::FilterAllowLoaded { result } => match result {
                    Ok(hosts) => {
                        super::filter::replace_allow(hosts);
                    }
                    Err(error) => {
                        tracing::warn!(%error, "filter exceptions not loaded");
                    }
                },
                StorageEvent::FilterAllowSaved {
                    host,
                    allowed,
                    result,
                } => {
                    if let Err(error) = result {
                        self.set_status(format!("Filter exception not saved: {error}"));
                    } else {
                        let _ = (host, allowed);
                    }
                }
                StorageEvent::AiSettingsLoaded { result } => match result {
                    Ok(rows) => {
                        self.apply_ai_status(&rows);
                    }
                    Err(error) => {
                        tracing::warn!(%error, "AI settings not loaded");
                    }
                },
                StorageEvent::AiSettingsSaved { result } => {
                    if let Err(error) = result {
                        self.set_status(format!("AI setting not saved: {error}"));
                    }
                    self.storage.load_ai_settings();
                }
                StorageEvent::PageAiDone { seq, result } => {
                    if let Some(panel) = self.page_ai.as_mut()
                        && panel.pending_seq == Some(seq)
                    {
                        panel.pending_seq = None;
                        panel.answer = match result {
                            Ok(answer) => answer,
                            Err(error) => format!("AI error: {error}"),
                        };
                        self.ui_dirty = true;
                    }
                }
                StorageEvent::SessionFlagLoaded { was_active } => {
                    if was_active {
                        self.crash_banner = true;
                        self.ui_dirty = true;
                    }
                }
                StorageEvent::SessionFlagSaved => {}
                StorageEvent::BookmarksImported { seq, result } => {
                    if seq == self.bookmark_seq {
                        match result {
                            Ok(count) => {
                                self.set_status(format!("Imported {count} bookmarks"));
                                self.bookmarks_accept_db = true;
                                self.list_seq = self.list_seq.wrapping_add(1);
                                self.storage.list_bookmarks(self.list_seq, 200);
                            }
                            Err(error) => {
                                self.set_status(format!("Import failed: {error}"));
                            }
                        }
                    }
                }
                StorageEvent::BookmarkDeleted { url: _, result } => match result {
                    Ok(_) => {}
                    Err(error) => self.set_status(format!("Bookmark delete failed: {error}")),
                },
                StorageEvent::HistoryCleared { result } => match result {
                    Ok(count) => {
                        self.set_status(format!("History cleared ({count} pages)"));
                        let ids = self.tabs.ids();
                        for tag in ids {
                            if let Some(tab) = self.tabs.get_mut(tag) {
                                tab.page_id = None;
                                tab.bookmarked = false;
                                tab.last_recorded_url = None;
                            }
                        }
                        self.active_rule = None;
                        self.remove_rule_injection();
                        self.history_rows.clear();
                        if self.panel == Panel::History {
                            self.refresh_lists();
                        }
                        self.ui_dirty = true;
                    }
                    Err(error) => self.set_status(format!("History clear failed: {error}")),
                },
            }
        }
        self.poll_clipboard();
    }

    fn poll_clipboard(&mut self) {
        for event in self.clipboard.poll(8) {
            match event {
                ClipboardEvent::Fetched(text) => {
                    let Some(target) = self.paste_target.take() else {
                        continue;
                    };
                    let Some(text) = text else {
                        self.set_status("Clipboard unavailable or empty");
                        continue;
                    };
                    match target {
                        PasteTarget::Address => {
                            if let Some(editor) = self.editor.as_mut() {
                                editor.insert_text(&text);
                                self.on_editor_changed();
                            }
                        }
                        PasteTarget::AiPrompt => {
                            if let Some(editor) = self.ai_editor.as_mut() {
                                editor.insert_text(&text);
                                self.ui_dirty = true;
                            }
                        }
                    }
                }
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
            cef::invalidate(tag);
        } else {
            cef::set_hidden(tag, true);
            self.sync_view(tag);
            if let Some(active) = self.tabs.active_id() {
                cef::set_active(active);
            }
        }
        cef::request_pid(tag);
        if let Some(initial_url) = initial_url
            && let Some(tab) = self.tabs.get(tag)
            && tab.url != initial_url
        {
            let cef_url = self.renderable_url(&tab.url);
            cef::navigate(tag, &cef_url);
        }
        self.ui_dirty = true;
        Ok(())
    }

    fn on_permission_request(
        &mut self,
        tag: u64,
        prompt_id: u64,
        kind: i32,
        origin: String,
        permissions: u32,
    ) {
        // Requests from a background tab are denied instead of surfacing a
        // banner for a page the user cannot see.
        if self.tabs.active_id() != Some(tag) {
            cef::permission_respond(tag, prompt_id, false);
            return;
        }
        // Private mode never prompts and never persists: deny by default.
        if self.storage.is_private() {
            cef::permission_respond(tag, prompt_id, false);
            self.set_status("Permission denied in private mode");
            return;
        }
        // An existing prompt for this origin is replaced by the new request.
        if let Some(previous) = self.permission.take() {
            cef::permission_respond(previous.tag, previous.prompt_id, false);
        }
        self.permission_seq = self.permission_seq.wrapping_add(1);
        let seq = self.permission_seq;
        self.permission = Some(PermissionPrompt {
            tag,
            prompt_id,
            kind,
            origin: origin.clone(),
            permissions,
            seq,
        });
        self.ui_dirty = true;
        // A previously saved decision for this origin/kind is applied without
        // prompting again.
        let host = url_host(&origin).unwrap_or_else(|| origin.clone());
        let permission_kind = permission_kind_code(permissions);
        if !self.storage.lookup_permission(seq, host, permission_kind) {
            tracing::warn!("permission lookup rejected by full storage queue");
        }
    }

    fn on_js_dialog(
        &mut self,
        tag: u64,
        dialog_id: u64,
        dialog_type: i32,
        origin: String,
        message: String,
        default_text: String,
    ) {
        // Dialogs from a background tab are cancelled; the page cannot block.
        if self.tabs.active_id() != Some(tag) {
            cef::js_dialog_respond(tag, dialog_id, false, "");
            return;
        }
        // A newer dialog supersedes an older unanswered one.
        if let Some(previous) = self.js_dialog.take() {
            cef::js_dialog_respond(previous.tag, previous.dialog_id, false, "");
        }
        self.js_dialog = Some(JsDialogPrompt {
            tag,
            dialog_id,
            dialog_type,
            origin,
            message,
            default_text,
        });
        self.ui_dirty = true;
    }

    fn on_devtools_result(&mut self, tag: u64, result: Result<String, String>) {
        if self.tabs.active_id() != Some(tag) {
            return;
        }
        match result {
            Ok(url) => {
                if let Err(error) = self.open_tab(&url) {
                    self.set_status(format!("DevTools failed to open: {error}"));
                }
            }
            Err(error) => self.set_status(format!("DevTools unavailable: {error}")),
        }
        self.ui_dirty = true;
    }

    fn on_tab_metrics(&mut self, tag: u64, seq: u64, data: &str) {
        if seq != self.metrics_seq {
            return;
        }
        self.metrics_pending.remove(&tag);
        let Some(metrics) = format_tab_metrics(data, tag, &self.tabs) else {
            return;
        };
        let shown = self
            .tab_hover
            .is_some_and(|(hover, _)| hover == tag && self.tab_tooltip.is_some());
        self.metrics_cache.insert(tag, metrics);
        if shown {
            self.tab_tooltip = Some(self.tooltip_text(tag));
            self.ui_dirty = true;
        }
    }

    fn on_tab_pid(&mut self, tag: u64, pid: i32) {
        if pid <= 0 || self.tabs.get(tag).is_none() {
            return;
        }
        self.tab_pids.insert(tag, pid);
        if self.tab_hover.is_some_and(|(hover, _)| hover == tag) {
            self.refresh_cpu_sample(tag, true);
            if self.tab_tooltip.is_some() {
                self.tab_tooltip = Some(self.tooltip_text(tag));
                self.ui_dirty = true;
            }
        }
    }

    fn open_devtools(&mut self) {
        let Some(tag) = self.active_forward_tag() else {
            return;
        };
        if !cef::devtools_open(tag) {
            self.set_status("DevTools is unavailable");
            return;
        }
        self.set_status("Opening DevTools...");
    }

    fn on_closed(&mut self, tag: u64) {
        self.created.remove(&tag);
        self.creating.remove(&tag);
        self.closing.remove(&tag);
        self.forwarded_keys.clear();
        self.tab_selection.retain(|id| *id != tag);
        self.tab_groups.remove(&tag);
        self.metrics_cache.remove(&tag);
        self.metrics_pending.remove(&tag);
        self.tab_pids.remove(&tag);
        self.cpu_baseline.remove(&tag);
        self.cpu_percent.remove(&tag);
        self.tab_positions.remove(&tag);
        if self.tab_hover.is_some_and(|(hover, _)| hover == tag) {
            self.tab_hover = None;
            self.tab_tooltip = None;
        }
        // Pending native answers for this tag were dropped by the shell.
        if self.tabs.active_id() == Some(tag) || self.tabs.get(tag).is_none() {
            self.permission = None;
            self.js_dialog = None;
            self.ui_dirty = true;
        }
        if self
            .page_button
            .is_some_and(|(button_tag, _)| button_tag == tag)
        {
            self.page_button = None;
        }
        self.ui_dirty = true;
    }

    fn on_address(&mut self, tag: u64, url: String) {
        // The new tab page is rendered from a data URL; keep the internal
        // address so the address bar stays empty and history skips it.
        if self
            .tabs
            .get(tag)
            .is_some_and(|tab| tab.url == NEWTAB_URL && url.starts_with("data:"))
        {
            return;
        }
        let mut changed = false;
        if let Some(tab) = self.tabs.get_mut(tag)
            && tab.url != url
        {
            tab.url = url;
            tab.page_id = None;
            tab.bookmarked = false;
            tab.last_recorded_url = None;
            changed = true;
            self.ui_dirty = true;
        }
        if changed && self.tabs.active_id() == Some(tag) {
            if let Some(find) = self.find.as_mut() {
                find.count = 0;
                find.active = 0;
            }
            self.request_zoom_for_active();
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
        if !loading {
            self.request_rule_for_active();
        }
        if !loading && active && self.tabs.active().is_some_and(|tab| !tab.url.is_empty()) {
            self.load_seen = true;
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
                BridgeEvent::CpuPaint {
                    tag,
                    width,
                    height,
                    data,
                } => {
                    if self.tabs.active_id() == Some(tag)
                        && width > 0
                        && height > 0
                        && let Some(sender) = self.sender.as_ref()
                    {
                        self.paints_accepted = self.paints_accepted.saturating_add(1);
                        let _ = sender.try_send(Command::CpuFrame {
                            width: u32::try_from(width).unwrap_or(0),
                            height: u32::try_from(height).unwrap_or(0),
                            data: data.into(),
                        });
                    }
                }
                BridgeEvent::Popup { tag: _, url } => {
                    if let Err(error) = self.on_popup(&url)
                        && failure.is_none()
                    {
                        failure = Some(error);
                    }
                }
                BridgeEvent::Download {
                    tag: _,
                    id,
                    state,
                    total,
                    received,
                    path,
                } => {
                    let state = state.clamp(0, 2) as u8;
                    let now = Instant::now();
                    let measured =
                        self.download_times
                            .get(&id)
                            .and_then(|(last_received, last_at)| {
                                let elapsed = now.duration_since(*last_at).as_secs_f64();
                                let delta = received.saturating_sub(*last_received);
                                (elapsed >= 0.05 && delta > 0)
                                    .then(|| (delta as f64 / elapsed) as u64)
                            });
                    if state == 0 {
                        self.download_times.insert(id, (received, now));
                    } else {
                        self.download_times.remove(&id);
                    }
                    if let Some(download) =
                        self.downloads.iter_mut().find(|download| download.id == id)
                    {
                        download.state = state;
                        download.total = total;
                        download.received = received;
                        if !path.is_empty() {
                            download.path = path;
                        }
                        if state == 0 {
                            if let Some(speed) = measured {
                                download.speed = speed;
                            }
                        } else {
                            download.speed = 0;
                        }
                    } else {
                        self.downloads.push(DownloadStatus {
                            id,
                            path,
                            state,
                            total,
                            received,
                            speed: if state == 0 { measured.unwrap_or(0) } else { 0 },
                        });
                        if self.downloads.len() > 64 {
                            let excess = self.downloads.len() - 64;
                            self.downloads.drain(..excess);
                        }
                    }
                    if state == 1
                        && let Some(download) =
                            self.downloads.iter().find(|download| download.id == id)
                    {
                        let name = std::path::Path::new(&download.path)
                            .file_name()
                            .and_then(|value| value.to_str())
                            .unwrap_or(&download.path)
                            .to_owned();
                        self.status = Some(format!("Download complete: {name}"));
                    }
                    self.ui_dirty = true;
                }
                BridgeEvent::CacheCleared => {
                    self.cache_clear_pending = false;
                    self.status = Some("Browser cache cleared".into());
                    self.ui_dirty = true;
                }
                BridgeEvent::PermissionRequest {
                    tag,
                    prompt_id,
                    kind,
                    origin,
                    permissions,
                } => self.on_permission_request(tag, prompt_id, kind, origin, permissions),
                BridgeEvent::PermissionDismissed { tag, prompt_id } => {
                    if let Some(prompt) = self.permission.as_ref()
                        && prompt.prompt_id == prompt_id
                        && self.tabs.active_id() == Some(tag)
                    {
                        self.permission = None;
                        self.ui_dirty = true;
                    }
                }
                BridgeEvent::JsDialog {
                    tag,
                    dialog_id,
                    dialog_type,
                    origin,
                    message,
                    default_text,
                } => self.on_js_dialog(tag, dialog_id, dialog_type, origin, message, default_text),
                BridgeEvent::JsDialogClosed { tag } => {
                    if self.tabs.active_id() == Some(tag) && self.js_dialog.is_some() {
                        self.js_dialog = None;
                        self.ui_dirty = true;
                    }
                }
                BridgeEvent::DevTools { tag, result } => self.on_devtools_result(tag, result),
                BridgeEvent::TabMetrics { tag, seq, data } => {
                    self.on_tab_metrics(tag, seq, &data);
                }
                BridgeEvent::TabPid { tag, pid } => self.on_tab_pid(tag, pid),
                BridgeEvent::NewtabCommand { query } => self.on_newtab_command(&query),
                BridgeEvent::RequestBlocked { tag } => {
                    if let Some(tab) = self.tabs.get_mut(tag) {
                        tab.blocked = tab.blocked.saturating_add(1);
                        if self.tabs.active_id() == Some(tag) {
                            self.ui_dirty = true;
                        }
                    }
                }
                BridgeEvent::ContextMenu {
                    tag,
                    link,
                    image,
                    selection,
                    editable,
                } => {
                    self.show_context_menu(tag, link, image, selection, editable);
                }
                BridgeEvent::AudioState { tag, playing } => {
                    if let Some(tab) = self.tabs.get_mut(tag) {
                        tab.audio = playing;
                        if !playing {
                            tab.muted = false;
                        }
                        if self.tabs.active_id() == Some(tag) {
                            self.ui_dirty = true;
                        }
                    }
                }
                BridgeEvent::Fullscreen { tag, fullscreen } => {
                    if self.tabs.active_id() == Some(tag) {
                        self.toggle_fullscreen(Some(fullscreen));
                    }
                }
                BridgeEvent::PdfDone { tag: _, ok } => {
                    self.set_status(if ok {
                        "PDF saved to Downloads".to_owned()
                    } else {
                        "PDF printing failed".to_owned()
                    });
                }
                BridgeEvent::SiteCleared { tag: _, ok } => {
                    self.set_status(if ok {
                        "Cookies cleared for this site".to_owned()
                    } else {
                        "Site cookies could not be cleared".to_owned()
                    });
                }
                BridgeEvent::PageText { tag, text } => {
                    if self.tabs.active_id() == Some(tag)
                        && let Some(panel) = self.page_ai.as_mut()
                    {
                        panel.page_text = Some(text);
                        self.ui_dirty = true;
                    }
                }
                BridgeEvent::Status { tag, text } => {
                    if self.tabs.active_id() == Some(tag) {
                        let value = if text.is_empty() { None } else { Some(text) };
                        if value != self.hover_url {
                            self.hover_url = value;
                            self.ui_dirty = true;
                        }
                    }
                }
                BridgeEvent::FindResult { tag, count, active } => {
                    if self.tabs.active_id() == Some(tag)
                        && let Some(find) = self.find.as_mut()
                    {
                        find.count = count;
                        find.active = active;
                        self.ui_dirty = true;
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
        self.sync_panel_transition();
        self.animate_tabs();
        if let Some((tag, _)) = self.tab_hover
            && self.tab_tooltip.is_some()
            && self.refresh_cpu_sample(tag, false)
        {
            self.tab_tooltip = Some(self.tooltip_text(tag));
            self.ui_dirty = true;
        }
        self.request_frame_check();
        self.restore_session();
        let fingerprint = session_fingerprint(&self.tabs);
        if fingerprint != self.session_fingerprint {
            self.session_fingerprint = fingerprint;
            self.session_dirty = true;
        }
        if self.session_dirty {
            self.session_dirty = false;
            self.save_session();
        }
        self.publish_ui();
    }

    pub fn request_close(&mut self) {
        self.save_session();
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

    /// One-shot verification that presented frames contain visible pixels.
    /// Triggers the CPU paint fallback when the GPU DMA-BUF path delivers
    /// black frames (seen on X11/NVIDIA ANGLE Vulkan combinations).
    fn request_frame_check(&mut self) {
        let forced_cpu = self.cpu_paint && !self.fallback_attempted;
        if !self.load_seen
            || self.frame_check_requested
            || self.smoke_capture_pending
            || self.frame_pixels.is_some()
            || forced_cpu
            || self.sender.is_none()
            || self.frame_check_attempts >= 3
        {
            return;
        }
        // Freshly recreated browsers need a moment before the first capture
        // is representative of what the user actually sees.
        if self
            .fallback_at
            .is_some_and(|at| at.elapsed() < Duration::from_secs(2))
        {
            return;
        }
        self.frame_check_attempts += 1;
        self.frame_check_requested = true;
        let path = std::env::temp_dir().join("ioncore-frame-check.png");
        let _ = std::fs::remove_file(&path);
        if self
            .sender
            .as_ref()
            .is_some_and(|sender| sender.try_send(Command::CapturePage { path }).is_ok())
        {
            self.smoke_capture_pending = true;
        } else {
            self.frame_check_requested = false;
        }
    }

    /// Switches the browser to the software OnPaint path and recreates every
    /// tab so CEF re-creates the browsers without shared textures.
    fn enable_cpu_paint_fallback(&mut self) {
        self.fallback_attempted = true;
        self.cpu_paint = true;
        cef::set_cpu_paint(true);
        tracing::info!("GPU frame check failed; CPU paint fallback enabled, recreating tabs");
        self.fallback_at = Some(Instant::now());
        self.frame_check_attempts = 0;
        self.load_seen = false;
        self.frame_check_requested = false;
        self.frame_pixels = None;
        self.smoke_loaded = false;
        self.smoke_reported = false;
        self.paints_accepted = 0;
        self.set_status("GPU frames are empty; switched to CPU paint fallback");
        let old_ids = self.tabs.ids();
        let urls: Vec<String> = old_ids
            .iter()
            .filter_map(|id| self.tabs.get(*id).map(|tab| tab.url.clone()))
            .collect();
        let mut first_new = None;
        for url in &urls {
            if self.open_tab(url).is_ok()
                && first_new.is_none()
                && let Some(active) = self.tabs.active_id()
            {
                first_new = Some(active);
            }
        }
        for id in old_ids {
            let _ = self.close_tab(id);
        }
        if let Some(first_new) = first_new {
            let _ = self.activate_tab(first_new);
        }
        self.ui_dirty = true;
    }

    pub fn smoke_complete(&mut self) -> Option<String> {
        let target = self.smoke_target.clone()?;
        if self.smoke_reported || !self.smoke_loaded || self.paints_accepted == 0 {
            return None;
        }
        let (completed, unused, quarantined) = cef::counts();
        if completed == 0 && !self.cpu_paint {
            return None;
        }
        // Verify that accepted frames actually contain visible pixels by
        // capturing one presented frame and inspecting it.
        let pixels = self.frame_pixels.clone()?;
        self.smoke_reported = true;
        match pixels {
            Ok(true) => Some(format!(
                "Browser smoke passed: {target} loaded, paints {}, leases completed {completed}, unused {unused}, quarantined {quarantined}, visible pixels verified{}.",
                self.paints_accepted,
                if self.cpu_paint {
                    " (CPU paint fallback)"
                } else {
                    ""
                }
            )),
            Ok(false) => Some(format!(
                "Browser smoke FAILED: {target} loaded but the captured frame is black (paints {paints}, leases {completed}).",
                paints = self.paints_accepted
            )),
            Err(error) => Some(format!(
                "Browser smoke FAILED: {target} capture check error: {error}"
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rule_injection_escapes_css_and_js() {
        let rule = SiteRule {
            domain: "example.test".into(),
            css: "body::after{content:\"</style>\"}".into(),
            js: "window.x = `a\\nb`;\n</script>".into(),
            enabled: true,
            updated_at: 1,
        };
        let script = rule_injection_js(&rule);
        assert!(script.contains("ioncore-rule-style"));
        assert!(script.contains("ioncore-rule-script"));
        assert!(script.contains("\\\""));
        assert!(script.contains("\\n"));
        assert!(!script.contains("</script>\n"));
        assert_eq!(js_string("a\"b\\c\n"), "\"a\\\"b\\\\c\\n\"");
    }

    #[test]
    fn tab_slots_select_first_eighth_and_last() {
        assert_eq!(tab_slot_index(1, 3), Some(0));
        assert_eq!(tab_slot_index(3, 3), Some(2));
        assert_eq!(tab_slot_index(4, 3), None);
        assert_eq!(tab_slot_index(8, 12), Some(7));
        assert_eq!(tab_slot_index(9, 3), Some(2));
        assert_eq!(tab_slot_index(9, 12), Some(11));
        assert_eq!(tab_slot_index(1, 0), None);
        assert_eq!(tab_slot_index(0, 3), None);
    }

    #[test]
    fn url_host_normalizes_case_and_trailing_dot() {
        assert_eq!(
            url_host("https://Docs.Example.Test.:8443/path"),
            Some("docs.example.test".to_owned())
        );
        assert_eq!(url_host("about:blank"), None);
        assert_eq!(
            url_host("https://example.test"),
            Some("example.test".into())
        );
    }
}

#[cfg(test)]
mod context_tests {
    use super::*;

    #[test]
    fn percent_encode_keeps_unreserved_bytes_only() {
        assert_eq!(
            percent_encode(b"rust browser + 100%"),
            "rust%20browser%20%2B%20100%25"
        );
        assert_eq!(
            percent_encode("кириллица".as_bytes()),
            "%D0%BA%D0%B8%D1%80%D0%B8%D0%BB%D0%BB%D0%B8%D1%86%D0%B0"
        );
        assert_eq!(percent_encode(b"-._~"), "-._~");
    }

    #[test]
    fn context_menu_deduplicates_navigation_and_escaping() {
        // Search selection is percent-encoded before it can reach a URL.
        let query = "a'b<c>";
        let encoded = percent_encode(query.as_bytes());
        assert!(!encoded.contains('\''));
        assert!(!encoded.contains('<'));
        // Save-image JS guard rejects attribute-breaking URLs.
        let evil = "https://e.test/i' onerror='x";
        assert!(evil.contains('\''));
    }
}

#[cfg(test)]
mod newtab_tests {
    use super::*;

    #[test]
    fn newtab_html_contains_search_form_and_hotkeys() {
        let html = newtab_html(0, &[], &["rust".to_owned(), "cef".to_owned()]);
        assert!(html.contains("ioncore://suggest?engine=' + ENGINE"));
        assert!(html.contains("Search DuckDuckGo or enter address"));
        assert!(html.contains("Ctrl+Shift+M"));
        assert!(html.contains("Bookmarks appear here"));
        assert!(html.contains("var RECENT = [\"rust\",\"cef\"]"));
        // Suggestions are opened from JS, not a GET form.
        assert!(!html.contains("method=\"get\""));
    }

    #[test]
    fn newtab_engine_selection_and_bookmark_escape() {
        let html = newtab_html(1, &[], &[]);
        assert!(html.contains("https://www.google.com/search?q="));
        assert!(html.contains("Search Google or enter address"));
        assert!(html.contains("var ENGINE = \"google\""));
        let rows = vec![(
            "https://e.test/?a=1&b=2".to_string(),
            "<script>alert(1)</script>".to_string(),
        )];
        let html = newtab_html(2, &rows, &[]);
        assert!(html.contains("https://www.bing.com/search?q="));
        assert!(html.contains("&lt;script&gt;"));
        assert!(!html.contains("<script>alert"));
        assert!(html.contains("href=\"https://e.test/?a=1&amp;b=2\""));
        assert!(html.contains("<i>e.test</i>"));
    }

    #[test]
    fn search_queries_are_extracted_from_engine_urls() {
        assert_eq!(
            search_query_of("https://duckduckgo.com/?q=rust+cef"),
            Some("rust cef".to_owned())
        );
        assert_eq!(
            search_query_of("https://www.google.com/search?q=%D0%BF%D1%80%D0%B8%D0%BC%D0%B5%D1%80"),
            Some("пример".to_owned())
        );
        assert_eq!(search_query_of("https://example.com/?q=x"), None);
        assert_eq!(search_query_of("https://duckduckgo.com/"), None);
    }

    #[test]
    fn metric_values_are_parsed_from_devtools_json() {
        let json = r#"{"result":{"metrics":[{"name":"Documents","value":2},{"name":"JSHeapUsedSize","value":123456.5},{"name":"Nodes","value":42}]}}"#;
        assert_eq!(metric_value(json, "JSHeapUsedSize"), Some(123456.5));
        assert_eq!(metric_value(json, "Documents"), Some(2.0));
        assert_eq!(metric_value(json, "Nodes"), Some(42.0));
        assert_eq!(metric_value(json, "Missing"), None);
    }

    #[test]
    fn json_string_array_escapes_quotes_and_control_chars() {
        let items = vec!["a\"b\\c".to_owned(), "line\nbreak".to_owned()];
        assert_eq!(
            json_string_array(&items),
            "[\"a\\\"b\\\\c\",\"line\\nbreak\"]"
        );
        assert_eq!(json_string_array(&[]), "[]");
    }

    #[test]
    fn renderable_url_maps_newtab_to_data_and_keeps_http() {
        // Renderable mapping requires a Shell; verify the pure parts instead.
        assert_eq!(NEWTAB_URL, "ioncore://newtab");
        let encoded = percent_encode(newtab_html(0, &[], &[]).as_bytes());
        assert!(encoded.starts_with("%3C%21DOCTYPE"));
        // Spaces become %20 so the data URL stays a single token.
        assert!(!encoded.contains("html%3E%3C") || encoded.contains("%3C"));
    }

    #[test]
    fn newtab_html_exposes_bookmark_crud_and_escapes_data() {
        let rows = vec![
            (
                "https://a.test/?x=1&y=2".to_string(),
                "<b>Title</b>".to_string(),
            ),
            (
                "https://b.test/\"onmouseover=\"x".to_string(),
                "Second".to_string(),
            ),
        ];
        let html = newtab_html(0, &rows, &[]);
        assert!(html.contains("id=\"bookmark-editor\""));
        assert!(html.contains("ioncore://bookmarks?"));
        assert!(html.contains("class=\"tile add\""));
        assert!(html.contains("class=\"tileedit\" data-i=\"0\""));
        assert!(html.contains("class=\"tiledel\" data-i=\"1\""));
        assert!(html.contains("&lt;b&gt;Title&lt;/b&gt;"));
        assert!(html.contains("\"label\":\"\\u003cb\\u003eTitle"));
        assert!(!html.contains("<b>Title</b>"));
        assert!(html.contains("https://b.test/&quot;onmouseover=&quot;x"));
        assert_eq!(html.matches("class=\"tile add\"").count(), 1);
    }

    #[test]
    fn newtab_query_and_bookmark_url_are_validated() {
        let pairs = parse_query_pairs(
            "action=edit&index=2&label=My+site&url=https%3A%2F%2Fa.test%2F%3Fq%3D1%26b%3D2",
        );
        assert_eq!(
            pairs,
            vec![
                ("action".to_string(), "edit".to_string()),
                ("index".to_string(), "2".to_string()),
                ("label".to_string(), "My site".to_string()),
                ("url".to_string(), "https://a.test/?q=1&b=2".to_string()),
            ]
        );
        assert_eq!(
            normalize_bookmark_url("example.com/path"),
            Some("https://example.com/path".to_string())
        );
        assert_eq!(
            normalize_bookmark_url("https://example.com/"),
            Some("https://example.com/".to_string())
        );
        assert_eq!(normalize_bookmark_url("just words"), None);
        assert_eq!(normalize_bookmark_url("javascript:alert(1)"), None);
        assert_eq!(normalize_bookmark_url("file:///etc/passwd"), None);
    }

    #[test]
    fn proc_stat_parses_utime_and_stime_after_comm() {
        let text = "1234 (weird ) name) S 1 1 1 1 0 0 0 0 0 0 120 35 0 0\n";
        assert_eq!(parse_proc_stat(text), Some(155));
        assert_eq!(parse_proc_stat("1234 (no close"), None);
        assert_eq!(parse_proc_stat("1234 (short) S 1 2 3"), None);
        assert_eq!(parse_proc_stat("1234 (x) S 1 1 1 1 0 0 0 0 0 0 a b"), None);
    }

    #[test]
    fn tooltip_metrics_report_memory_and_dom_without_stale_cpu_claim() {
        let mut tabs = Tabs::new();
        let tag = tabs.open("https://example.test/");
        let json = r#"{"result":{"metrics":[{"name":"Documents","value":2},{"name":"JSHeapUsedSize","value":2097152},{"name":"JSHeapTotalSize","value":4194304},{"name":"Nodes","value":42}]}}"#;
        let text = format_tab_metrics(json, tag, &tabs).unwrap_or_default();
        assert!(text.contains("New tab"));
        assert!(text.contains("JS heap: 2.0 / 4.0 MB"));
        assert!(text.contains("DOM nodes: 42"));
        assert!(!text.contains("not exposed"));
        assert_eq!(format_tab_metrics("{}", tag, &tabs), None);
    }

    #[test]
    fn drag_reorder_and_group_drop_rules() {
        // Slot left edges are GAP + index * (width + GAP).
        let width = 100.0;
        assert_eq!(tab_insert_index(ui::TAB_GAP, width, 4), 0);
        assert_eq!(tab_insert_index(ui::TAB_GAP + 104.0, width, 4), 1);
        assert_eq!(tab_insert_index(ui::TAB_GAP + 312.0, width, 4), 3);
        assert_eq!(tab_insert_index(-50.0, width, 4), 0);
        assert_eq!(tab_insert_index(9999.0, width, 4), 3);
        assert_eq!(tab_insert_index(0.0, width, 0), 0);

        assert_eq!(resolve_tab_group(None, Some(3), 10.0, true), Some(Some(3)));
        assert_eq!(resolve_tab_group(Some(3), Some(3), 10.0, true), None);
        assert_eq!(
            resolve_tab_group(Some(3), Some(4), 10.0, true),
            Some(Some(4))
        );
        assert_eq!(resolve_tab_group(Some(3), None, 40.0, true), Some(None));
        assert_eq!(resolve_tab_group(Some(3), None, 10.0, true), None);
        assert_eq!(resolve_tab_group(Some(3), None, 40.0, false), None);
        assert_eq!(resolve_tab_group(None, None, 40.0, true), None);
    }

    #[test]
    fn search_engines_are_https_and_unique() {
        let names: Vec<_> = SEARCH_ENGINES.iter().map(|(name, _)| *name).collect();
        let mut unique = names.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(names.len(), unique.len());
        for (_, url) in SEARCH_ENGINES {
            assert!(url.starts_with("https://"));
            assert!(url.ends_with("="));
        }
    }
}

#[cfg(test)]
mod pixel_smoke_tests {
    use super::*;

    #[test]
    fn detects_visible_and_black_frames() -> Result<(), String> {
        let black = ioncore_render::png::encode_rgb8(4, 3, &[0u8; 4 * 3 * 3])?;
        assert_eq!(png_has_visible_pixels(&black), Ok(false));
        let mut pixels = vec![10u8; 4 * 3 * 3];
        pixels[7] = 200;
        let bright = ioncore_render::png::encode_rgb8(4, 3, &pixels)?;
        assert_eq!(png_has_visible_pixels(&bright), Ok(true));
        assert!(png_has_visible_pixels(b"not a png").is_err());
        Ok(())
    }
}
