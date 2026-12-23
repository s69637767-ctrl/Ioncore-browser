// C ABI between the Rust main window (`crates/ioncore`) and the CEF browser
// process. All functions must be called on the main/UI thread, which is also
// the CEF UI thread when external message pumping is enabled.
#ifndef IONCORE_CEF_SHELL_H_
#define IONCORE_CEF_SHELL_H_

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct ioncore_cef_callbacks {
  // Requests that the embedder wake the pump after |delay_ms| (negative means
  // immediately).
  void (*schedule_pump)(int64_t delay_ms);
  // All callbacks below run on the CEF UI thread (the Rust main thread).
  void (*on_after_created)(uint64_t tag, uint64_t browser_id);
  void (*on_before_close)(uint64_t tag);
  void (*on_address_change)(uint64_t tag, const char* url);
  void (*on_title_change)(uint64_t tag, const char* title);
  void (*on_loading_state)(uint64_t tag, int loading, int can_go_back,
                           int can_go_forward);
  // |info| points to a cef_accelerated_paint_info_t valid for this call only.
  // |type| is cef_paint_element_type_t (0 = PET_VIEW, 1 = PET_POPUP).
  void (*on_accelerated_paint)(uint64_t tag, int type, const void* info);
  // Software BGRA frame from OnPaint (CPU paint fallback).
  void (*on_cpu_paint)(uint64_t tag, const void* buffer, int width, int height);
  // A popup/new-tab target URL was intercepted from OnBeforePopup.
  void (*on_popup)(uint64_t tag, const char* url);
  // Download progress update. |state| is 0 active, 1 complete, 2 failed/canceled.
  void (*on_download_update)(uint64_t tag, uint64_t id, int state,
                             uint64_t total, uint64_t received,
                             const char* path);
  // Asynchronous browsing data/cache cleanup finished.
  void (*on_cache_cleared)(void);
  // Permission request for |tag| (origins are UTF-8). |kind| is 0 for media
  // access, 1 for a persistent permission prompt. |prompt_id| is echoed in
  // ioncore_cef_permission_respond.
  void (*on_permission_request)(uint64_t tag, uint64_t prompt_id, int kind,
                                const char* origin, uint32_t permissions);
  // A pending permission prompt was dismissed without a response.
  void (*on_permission_dismissed)(uint64_t tag, uint64_t prompt_id);
  // JavaScript dialog. |dialog_type| matches cef_jsdialog_type_t; strings are
  // UTF-8 and empty when absent.
  void (*on_js_dialog)(uint64_t tag, uint64_t dialog_id, int dialog_type,
                       const char* origin, const char* message,
                       const char* default_text);
  // The page reset or closed its dialog state.
  void (*on_js_dialog_closed)(uint64_t tag);
  // DevTools lookup finished. |url| is the frontend URL (empty on failure) and
  // |error| describes the failure when |url| is empty.
  void (*on_devtools_result)(uint64_t tag, const char* url, const char* error);
  // Find-in-page progress: |count| matches, |active| is the 1-based ordinal of
  // the selected match. |final| is set on the last update of a search pass.
  void (*on_find_result)(uint64_t tag, int count, int active, int final);
  // Synchronous tracker/ads decision for |host| on the IO thread:
  // non-zero cancels the request.
  int (*on_filter_check)(const char* host);
  // A request from this browser was blocked by the domain filter.
  void (*on_request_blocked)(uint64_t tag);
  // A context menu was requested; the native menu is suppressed. |selection|
  // is the trimmed selection text (may be empty, capped).
  void (*on_context_menu)(uint64_t tag, const char* link, const char* image,
                          const char* selection, int editable);
  // Audio started (|playing| is 1) or stopped on this browser.
  void (*on_audio_state)(uint64_t tag, int playing);
  // The page entered or left HTML5 fullscreen.
  void (*on_fullscreen)(uint64_t tag, int fullscreen);
  // PrintToPDF finished for this browser: |ok| reports success.
  void (*on_pdf_result)(uint64_t tag, int ok);
  // Cookies (and in-memory state) for a site were deleted; |ok| reports that
  // the deletion was scheduled and acknowledged.
  void (*on_site_cleared)(uint64_t tag, int ok);
  // Main-frame text extracted for the AI side panel (may be empty).
  void (*on_page_text)(uint64_t tag, const char* text);
  // Status message (hover target URL); empty string clears it.
  void (*on_status)(uint64_t tag, const char* text);
  // DevTools Performance.getMetrics answer for a tab (raw JSON; may be
  // empty on failure). |seq| echoes the request sequence number.
  void (*on_tab_metrics)(uint64_t tag, uint64_t seq, const char* data);
  // Renderer process id reported for a tab (requested via
  // ioncore_cef_request_pid); 0 when unavailable.
  void (*on_tab_pid)(uint64_t tag, int pid);
  // Bookmark CRUD command sent by the new tab page through
  // ioncore://bookmarks?<query> (percent-encoded query string).
  void (*on_newtab_command)(const char* query);
} ioncore_cef_callbacks;

// Returns >= 0 when this process is a CEF subprocess and must exit with that
// code. Returns -1 when called in the browser process.
int ioncore_cef_execute_process(int argc, char** argv);

// Requires the DoH hook to be installed beforehand in the same process.
// Returns 1 on success.
int ioncore_cef_initialize(int argc, char** argv, const char* subprocess_path,
                            const char* cache_path, const char* log_path,
                            const ioncore_cef_callbacks* callbacks);
void ioncore_cef_do_message_loop_work(void);
void ioncore_cef_shutdown(void);

// Windowless browser lifecycle. Returns 1 when CreateBrowser was accepted; the
// browser becomes usable on the on_after_created callback.
int ioncore_cef_create_browser(uint64_t tag, int width, int height, float scale,
                               const char* url);
void ioncore_cef_set_view(uint64_t tag, int width, int height, float scale);
void ioncore_cef_navigate(uint64_t tag, const char* url);
void ioncore_cef_back(uint64_t tag);
void ioncore_cef_forward(uint64_t tag);
void ioncore_cef_reload(uint64_t tag);
void ioncore_cef_stop(uint64_t tag);
void ioncore_cef_close(uint64_t tag, int force);
void ioncore_cef_set_hidden(uint64_t tag, int hidden);
void ioncore_cef_set_focus(uint64_t tag, int focus);

// Configures the directory used for automatic downloads (must end in a path
// separator or be an existing directory). Returns 1 on success.
int ioncore_cef_set_download_dir(const char* directory);

// Cancels an active download by its CEF item id. Returns 1 when a matching
// active download was found and cancellation was requested.
int ioncore_cef_cancel_download(uint64_t id);

// Executes |code| in the main frame of |tag| (UTF-8 JavaScript source).
int ioncore_cef_execute_js(uint64_t tag, const char* code);

// Frame editing action: 0 copy, 1 cut, 2 paste, 3 select all.
int ioncore_cef_frame_action(uint64_t tag, int action);

// Asynchronously clears cookies, connections and on-disk HTTP/GPU caches.
// Returns 1 when the cleanup was accepted; on_cache_cleared reports completion.
int ioncore_cef_clear_cache(void);

// Input forwarding. Coordinates are view-relative logical pixels.
void ioncore_cef_mouse_move(uint64_t tag, int x, int y, uint32_t modifiers,
                            int leave);
void ioncore_cef_mouse_click(uint64_t tag, int x, int y, int button, int up,
                             int click_count, uint32_t modifiers);
void ioncore_cef_mouse_wheel(uint64_t tag, int x, int y, int dx, int dy,
                             uint32_t modifiers);
// |type| is cef_key_event_type_t (0 rawkeydown, 1 keydown, 2 keyup, 3 char).
void ioncore_cef_key(uint64_t tag, int type, uint32_t modifiers,
                     int windows_key_code, int native_key_code,
                     uint16_t character, uint16_t unmodified_character);

// Commits |length| UTF-16 code units of composed text to the focused frame.
// Used for characters outside the BMP, which cannot be expressed as one
// CefKeyEvent::character. Returns 1 when the browser accepted the commit.
int ioncore_cef_ime_commit(uint64_t tag, const uint16_t* text, size_t length);

// Answers a permission request previously reported by on_permission_request.
// |accept| != 0 allows the requested permissions, 0 denies them. Returns 1 when
// a matching pending request was resolved.
int ioncore_cef_permission_respond(uint64_t tag, uint64_t prompt_id, int accept);

// Answers a JavaScript dialog reported by on_js_dialog. |text| is the UTF-8
// prompt result (may be NULL). Returns 1 when a matching dialog was resolved.
// Asks the DevTools agent of |tag| for its target info and resolves the
// devtools frontend URL via the remote debugging HTTP endpoint. Returns 1 when
// the lookup was started (result arrives through on_devtools_result) and 0 when
// remote debugging is unavailable or the tag is unknown.
int ioncore_cef_devtools_open(uint64_t tag);

// Requests DevTools Performance metrics for |tag|. The raw JSON answer is
// delivered through on_tab_metrics with the same |seq|. Returns 1 when the
// request was sent and 0 when the tag is unknown.
int ioncore_cef_tab_metrics(uint64_t tag, uint64_t seq);

// Asks the renderer process serving |tag| for its pid. The answer arrives
// through on_tab_pid. Returns 1 when the message was sent.
int ioncore_cef_request_pid(uint64_t tag);

// Runs find-in-page; an empty |text| stops finding and clears the selection.
void ioncore_cef_find(uint64_t tag, const char* text, int forward,
                      int match_case, int find_next);
void ioncore_cef_stop_find(uint64_t tag);
// Page zoom in Chromium zoom-level units (0 = 100%); one step is +-0.5.
void ioncore_cef_set_zoom(uint64_t tag, double level);
double ioncore_cef_get_zoom(uint64_t tag);
// Mutes or unmutes all audio output for this browser.
void ioncore_cef_set_audio_muted(uint64_t tag, int mute);
// Prints the page to a PDF file (A4, backgrounds on).
void ioncore_cef_print_pdf(uint64_t tag, const char* path);
// Deletes all cookies for the site of |url| (IO thread) and flushes.
void ioncore_cef_clear_site(uint64_t tag, const char* url);
// Forces the software OnPaint path for browsers created afterwards.
void ioncore_cef_set_cpu_paint(int disabled);
// Requests a full repaint of the page view.
void ioncore_cef_invalidate(uint64_t tag);
// Extracts the main-frame text and reports it via on_page_text.
void ioncore_cef_request_text(uint64_t tag);

int ioncore_cef_js_dialog_respond(uint64_t tag, uint64_t dialog_id, int accept,
                                  const char* text);

#ifdef __cplusplus
}
#endif

#endif  // IONCORE_CEF_SHELL_H_
