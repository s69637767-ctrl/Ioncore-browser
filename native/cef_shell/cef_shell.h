// C ABI between the Rust main window (`crates/ioncore`) and the CEF browser
// process. All functions must be called on the main/UI thread, which is also
// the CEF UI thread when external message pumping is enabled.
#ifndef IONCORE_CEF_SHELL_H_
#define IONCORE_CEF_SHELL_H_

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
  // Fail-closed signal: CEF fell back to software paint.
  void (*on_software_paint)(uint64_t tag);
  // A popup/new-tab target URL was intercepted from OnBeforePopup.
  void (*on_popup)(uint64_t tag, const char* url);
  // Download progress update. |state| is 0 active, 1 complete, 2 failed/canceled.
  void (*on_download_update)(uint64_t tag, uint64_t id, int state,
                             uint64_t total, uint64_t received,
                             const char* path);
  // Asynchronous browsing data/cache cleanup finished.
  void (*on_cache_cleared)(void);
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

#ifdef __cplusplus
}
#endif

#endif  // IONCORE_CEF_SHELL_H_
