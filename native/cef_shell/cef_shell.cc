#include "cef_shell.h"

#include <dirent.h>
#include <sys/stat.h>
#include <unistd.h>

#include <arpa/inet.h>
#include <netinet/in.h>
#include <sys/socket.h>
#include <cstring>

#include <atomic>
#include <map>
#include <mutex>
#include <string>
#include <thread>

#include "include/cef_app.h"
#include "include/cef_browser.h"
#include "include/cef_client.h"
#include "include/cef_callback.h"
#include "include/cef_cookie.h"
#include "include/cef_display_handler.h"
#include "include/cef_download_handler.h"
#include "include/cef_find_handler.h"
#include "include/cef_context_menu_handler.h"
#include "include/cef_request_handler.h"
#include "include/cef_audio_handler.h"
#include "include/cef_print_handler.h"
#include "include/cef_task.h"
#include "include/cef_scheme.h"
#include "include/cef_urlrequest.h"
#include "include/cef_response.h"
#include "include/base/cef_bind.h"
#include "include/base/cef_callback.h"
#include "include/wrapper/cef_helpers.h"
#include "include/cef_jsdialog_handler.h"
#include "include/cef_life_span_handler.h"
#include "include/cef_load_handler.h"
#include "include/cef_process_message.h"
#include "include/cef_render_process_handler.h"
#include "include/cef_values.h"
#include "include/cef_devtools_message_observer.h"
#include "include/cef_parser.h"
#include "include/cef_permission_handler.h"
#include "include/cef_render_handler.h"
#include "include/cef_request_context.h"
#include "include/cef_urlrequest.h"
#include "include/internal/cef_types.h"

#include <cstdint>
#include <utility>

namespace {

struct View {
  int width = 0;
  int height = 0;
  float scale = 1.0f;
};

const ioncore_cef_callbacks* g_callbacks = nullptr;
uint32_t g_devtools_port = 0;
std::atomic<int> g_devtools_message_id{1};
std::map<uint64_t, CefRefPtr<CefBrowser>> g_browsers;
// Pending Performance.getMetrics requests: DevTools message id -> (tag, seq).
std::mutex g_metrics_mutex;
std::map<int, std::pair<uint64_t, uint64_t>> g_metrics_requests;
// Per-browser DevTools observers for performance metrics.
std::map<uint64_t, CefRefPtr<CefDevToolsMessageObserver>> g_metrics_observers;
std::map<uint64_t, View> g_views;
// Latest cancellation callback per active download id (UI thread only).
std::map<uint64_t, CefRefPtr<CefDownloadItemCallback>> g_download_callbacks;
std::string g_download_dir;
std::string g_cache_path;
bool g_clear_pending = false;
std::atomic<bool> g_purge_done{false};

std::string SanitizeDownloadName(const std::string& suggested) {
  std::string name;
  for (unsigned char ch : suggested) {
    if (name.size() >= 180) {
      break;
    }
    if (ch == '/' || ch == '\\' || ch == 0 || ch == ':' || ch < 0x20 ||
        ch == 0x7f) {
      continue;
    }
    name.push_back(static_cast<char>(ch));
  }
  size_t start = 0;
  while (start < name.size() && name[start] == '.') {
    ++start;
  }
  name = name.substr(start);
  if (name.empty() || name.size() > 180) {
    return "download.bin";
  }
  return name;
}

std::string DownloadPathFor(const std::string& suggested) {
  const std::string dir =
      g_download_dir.empty() ? std::string("/tmp/") : g_download_dir;
  std::string base =
      dir.back() == '/' ? dir : dir + "/";
  const std::string name = SanitizeDownloadName(suggested);
  std::string candidate = base + name;
  for (int index = 1; index < 10000; ++index) {
    if (access(candidate.c_str(), F_OK) != 0) {
      return candidate;
    }
    candidate = base + std::to_string(index) + "-" + name;
  }
  return base + "download-" + std::to_string(static_cast<long long>(getpid())) +
         ".bin";
}

bool RemoveTree(const std::string& path) {
  struct stat info;
  if (lstat(path.c_str(), &info) != 0) {
    return false;
  }
  if (!S_ISDIR(info.st_mode)) {
    unlink(path.c_str());
    return true;
  }
  DIR* dir = opendir(path.c_str());
  if (!dir) {
    return false;
  }
  bool ok = true;
  struct dirent* entry = nullptr;
  while ((entry = readdir(dir)) != nullptr) {
    const std::string name(entry->d_name);
    if (name == "." || name == "..") {
      continue;
    }
    if (!RemoveTree(path + "/" + name)) {
      ok = false;
    }
  }
  closedir(dir);
  if (rmdir(path.c_str()) != 0) {
    ok = false;
  }
  return ok;
}

void PurgeCacheDirectories(const std::string& cache_path) {
  if (cache_path.empty()) {
    return;
  }
  const char* relative_paths[] = {
      "Default/Cache",
      "Default/Code Cache",
      "Default/GPUCache",
      "Default/DawnCache",
      "Default/GraphiteDawnCache",
      "Default/Service Worker/CacheStorage",
      "Default/Service Worker/ScriptCache",
      "Cache",
      "Code Cache",
      "GPUCache",
      "GrShaderCache",
      "ShaderCache",
      "GraphiteDawnCache",
      "DawnCache",
  };
  for (const char* relative : relative_paths) {
    RemoveTree(cache_path + "/" + relative);
  }
}

class ClearCoordinator;

class ClearCompletion : public CefCompletionCallback {
 public:
  explicit ClearCompletion(CefRefPtr<ClearCoordinator> coordinator)
      : coordinator_(coordinator) {}
  void OnComplete() override;
 private:
  CefRefPtr<ClearCoordinator> coordinator_;
  IMPLEMENT_REFCOUNTING(ClearCompletion);
};

class ClearCookiesCallback : public CefDeleteCookiesCallback {
 public:
  explicit ClearCookiesCallback(CefRefPtr<ClearCoordinator> coordinator)
      : coordinator_(coordinator) {}
  void OnComplete(int num_deleted) override;
 private:
  CefRefPtr<ClearCoordinator> coordinator_;
  IMPLEMENT_REFCOUNTING(ClearCookiesCallback);
};

class ClearCoordinator : public CefBaseRefCounted {
 public:
  void Start() {
    pending_ = 2;
    CefRefPtr<CefRequestContext> context = CefRequestContext::GetGlobalContext();
    if (context) {
      context->CloseAllConnections(new ClearCompletion(this));
    } else {
      OneDone();
    }
    CefRefPtr<CefCookieManager> cookies = CefCookieManager::GetGlobalManager(nullptr);
    if (cookies) {
      if (!cookies->DeleteCookies(CefString(), CefString(),
                                  new ClearCookiesCallback(this))) {
        OneDone();
      }
    } else {
      OneDone();
    }
  }
  void OneDone() {
    if (pending_ > 0) {
      --pending_;
    }
    if (pending_ != 0) {
      return;
    }
    const std::string cache = g_cache_path;
    if (cache.empty()) {
      Finish();
      return;
    }
    std::thread([cache]() {
      PurgeCacheDirectories(cache);
      g_purge_done.store(true);
    }).detach();
  }
  static void Finish() {
    g_clear_pending = false;
    if (g_callbacks && g_callbacks->on_cache_cleared) {
      g_callbacks->on_cache_cleared();
    }
  }
 private:
  int pending_ = 0;
  IMPLEMENT_REFCOUNTING(ClearCoordinator);
};

void ClearCompletion::OnComplete() {
  if (coordinator_) {
    coordinator_->OneDone();
  }
}

void ClearCookiesCallback::OnComplete(int num_deleted) {
  (void)num_deleted;
  if (coordinator_) {
    coordinator_->OneDone();
  }
}

View ViewFor(uint64_t tag) {
  auto it = g_views.find(tag);
  if (it == g_views.end() || it->second.width <= 0 || it->second.height <= 0) {
    return View{800, 600, 1.0f};
  }
  return it->second;
}

struct PermissionEntry {
  bool media = false;
  uint32_t permissions = 0;
  uint64_t cef_prompt_id = 0;
  CefRefPtr<CefMediaAccessCallback> media_callback;
  CefRefPtr<CefPermissionPromptCallback> prompt_callback;
};

using TaggedId = std::pair<uint64_t, uint64_t>;

std::map<TaggedId, PermissionEntry> g_permissions;
std::map<TaggedId, CefRefPtr<CefJSDialogCallback>> g_js_dialogs;
uint64_t g_next_prompt_id = 1;
uint64_t g_next_dialog_id = 1;

void DropPromptsFor(uint64_t tag) {
  for (auto it = g_permissions.begin(); it != g_permissions.end();) {
    if (it->first.first == tag) {
      it = g_permissions.erase(it);
    } else {
      ++it;
    }
  }
  for (auto it = g_js_dialogs.begin(); it != g_js_dialogs.end();) {
    if (it->first.first == tag) {
      it = g_js_dialogs.erase(it);
    } else {
      ++it;
    }
  }
}

CefRefPtr<CefBrowserHost> HostFor(uint64_t tag) {
  auto it = g_browsers.find(tag);
  if (it == g_browsers.end() || !it->second) {
    return nullptr;
  }
  return it->second->GetHost();
}

class ShellRenderHandler : public CefRenderHandler {
 public:
  explicit ShellRenderHandler(uint64_t tag) : tag_(tag) {}

  void GetViewRect(CefRefPtr<CefBrowser> browser, CefRect& rect) override {
    const View view = ViewFor(tag_);
    rect = CefRect(0, 0, view.width, view.height);
  }

  bool GetScreenInfo(CefRefPtr<CefBrowser> browser,
                     CefScreenInfo& screen_info) override {
    const View view = ViewFor(tag_);
    screen_info.device_scale_factor = view.scale;
    screen_info.rect = CefRect(0, 0, view.width, view.height);
    screen_info.available_rect = screen_info.rect;
    return true;
  }

  void OnAcceleratedPaint(CefRefPtr<CefBrowser> browser,
                          PaintElementType type,
                          const RectList& dirty_rects,
                          const CefAcceleratedPaintInfo& info) override {
    if (!g_callbacks || !g_callbacks->on_accelerated_paint) {
      return;
    }
    g_callbacks->on_accelerated_paint(
        tag_, static_cast<int>(type),
        static_cast<const cef_accelerated_paint_info_t*>(&info));
  }

  void OnPaint(CefRefPtr<CefBrowser> browser,
               PaintElementType type,
               const RectList& dirty_rects,
               const void* buffer,
               int width,
               int height) override {
    (void)browser;
    (void)dirty_rects;
    if (type == PET_VIEW && g_callbacks && g_callbacks->on_cpu_paint) {
      g_callbacks->on_cpu_paint(tag_, buffer, width, height);
    }
  }

  void OnPopupShow(CefRefPtr<CefBrowser> browser, bool show) override {}
  void OnPopupSize(CefRefPtr<CefBrowser> browser, const CefRect& rect) override {
  }

 private:
  const uint64_t tag_;
  IMPLEMENT_REFCOUNTING(ShellRenderHandler);
};

class ShellLifeSpanHandler : public CefLifeSpanHandler {
 public:
  explicit ShellLifeSpanHandler(uint64_t tag) : tag_(tag) {}

  void OnAfterCreated(CefRefPtr<CefBrowser> browser) override {
    g_browsers[tag_] = browser;
    if (g_callbacks && g_callbacks->on_after_created) {
      g_callbacks->on_after_created(tag_, browser->GetIdentifier());
    }
  }

  void OnBeforeClose(CefRefPtr<CefBrowser> browser) override {
    (void)browser;
    DropPromptsFor(tag_);
    g_browsers.erase(tag_);
    {
      std::lock_guard<std::mutex> lock(g_metrics_mutex);
      g_metrics_observers.erase(tag_);
    }
    if (g_callbacks && g_callbacks->on_before_close) {
      g_callbacks->on_before_close(tag_);
    }
  }

  bool OnBeforePopup(CefRefPtr<CefBrowser> browser,
                     CefRefPtr<CefFrame> frame,
                     int popup_id,
                     const CefString& target_url,
                     const CefString& target_frame_name,
                     WindowOpenDisposition target_disposition,
                     bool user_gesture,
                     const CefPopupFeatures& popupFeatures,
                     CefWindowInfo& windowInfo,
                     CefRefPtr<CefClient>& client,
                     CefBrowserSettings& settings,
                     CefRefPtr<CefDictionaryValue>& extra_info,
                     bool* no_javascript_access) override {
    (void)frame;
    (void)popup_id;
    (void)target_frame_name;
    (void)target_disposition;
    (void)user_gesture;
    (void)popupFeatures;
    (void)windowInfo;
    (void)client;
    (void)settings;
    (void)extra_info;
    (void)no_javascript_access;
    if (g_callbacks && g_callbacks->on_popup) {
      const std::string value = target_url.ToString();
      if (!value.empty()) {
        g_callbacks->on_popup(tag_, value.c_str());
      }
    }
    return true;
  }

 private:
  const uint64_t tag_;
  IMPLEMENT_REFCOUNTING(ShellLifeSpanHandler);
};

class ShellLoadHandler : public CefLoadHandler {
 public:
  explicit ShellLoadHandler(uint64_t tag) : tag_(tag) {}

  void OnLoadingStateChange(CefRefPtr<CefBrowser> browser,
                            bool isLoading,
                            bool canGoBack,
                            bool canGoForward) override {
    if (g_callbacks && g_callbacks->on_loading_state) {
      g_callbacks->on_loading_state(tag_, isLoading ? 1 : 0, canGoBack ? 1 : 0,
                                    canGoForward ? 1 : 0);
    }
  }

 private:
  const uint64_t tag_;
  IMPLEMENT_REFCOUNTING(ShellLoadHandler);
};

class ShellDisplayHandler : public CefDisplayHandler {
 public:
  explicit ShellDisplayHandler(uint64_t tag) : tag_(tag) {}

  void OnAddressChange(CefRefPtr<CefBrowser> browser,
                       CefRefPtr<CefFrame> frame,
                       const CefString& url) override {
    if (!frame || !frame->IsMain()) {
      return;
    }
    if (g_callbacks && g_callbacks->on_address_change) {
      const std::string value = url.ToString();
      g_callbacks->on_address_change(tag_, value.c_str());
    }
  }

  void OnTitleChange(CefRefPtr<CefBrowser> browser,
                     const CefString& title) override {
    if (g_callbacks && g_callbacks->on_title_change) {
      const std::string value = title.ToString();
      g_callbacks->on_title_change(tag_, value.c_str());
    }
  }

  void OnStatusMessage(CefRefPtr<CefBrowser> browser,
                       const CefString& value) override {
    (void)browser;
    if (g_callbacks && g_callbacks->on_status) {
      const std::string text = value.ToString();
      g_callbacks->on_status(tag_, text.c_str());
    }
  }

  void OnFullscreenModeChange(CefRefPtr<CefBrowser> browser,
                              bool fullscreen) override {
    if (g_callbacks && g_callbacks->on_fullscreen) {
      g_callbacks->on_fullscreen(tag_, fullscreen ? 1 : 0);
    }
  }

 private:
  const uint64_t tag_;
  IMPLEMENT_REFCOUNTING(ShellDisplayHandler);
};

// A4 paper for PrintToPDF on Linux, where CEF has no system print backend.
class ShellPrintHandler : public CefPrintHandler {
 public:
  ShellPrintHandler() = default;

  CefSize GetPdfPaperSize(CefRefPtr<CefBrowser> browser,
                          int device_units_per_inch) override {
    (void)browser;
    // A4: 8.27 x 11.69 inches.
    return CefSize(static_cast<float>(8.27 * device_units_per_inch),
                   static_cast<float>(11.69 * device_units_per_inch));
  }

  void OnPrintStart(CefRefPtr<CefBrowser> browser) override { (void)browser; }
  void OnPrintSettings(CefRefPtr<CefBrowser> browser,
                       CefRefPtr<CefPrintSettings> settings,
                       bool get_defaults) override {
    (void)browser;
    (void)settings;
    (void)get_defaults;
  }
  bool OnPrintDialog(CefRefPtr<CefBrowser> browser,
                     bool has_selection,
                     CefRefPtr<CefPrintDialogCallback> callback) override {
    (void)browser;
    (void)has_selection;
    callback->Cancel();
    return false;
  }
  bool OnPrintJob(CefRefPtr<CefBrowser> browser,
                  const CefString& document_name,
                  const CefString& pdf_file_path,
                  CefRefPtr<CefPrintJobCallback> callback) override {
    (void)browser;
    (void)document_name;
    (void)pdf_file_path;
    callback->Continue();
    return true;
  }
  void OnPrintReset(CefRefPtr<CefBrowser> browser) override { (void)browser; }

 private:
  IMPLEMENT_REFCOUNTING(ShellPrintHandler);
};

// Reports PrintToPDF completion to the shell.
class ShellPdfCallback : public CefPdfPrintCallback {
 public:
  explicit ShellPdfCallback(uint64_t tag) : tag_(tag) {}

  void OnPdfPrintFinished(const CefString& path, bool ok) override {
    (void)path;
    if (g_callbacks && g_callbacks->on_pdf_result) {
      g_callbacks->on_pdf_result(tag_, ok ? 1 : 0);
    }
  }

 private:
  const uint64_t tag_;
  IMPLEMENT_REFCOUNTING(ShellPdfCallback);
};

// Reports the number of cookies deleted for a site.
class ShellDeleteCookiesCallback : public CefDeleteCookiesCallback {
 public:
  explicit ShellDeleteCookiesCallback(uint64_t tag) : tag_(tag) {}

  void OnComplete(int num_deleted) override {
    if (g_callbacks && g_callbacks->on_site_cleared) {
      g_callbacks->on_site_cleared(tag_, num_deleted >= 0 ? 1 : 0);
    }
  }

 private:
  const uint64_t tag_;
  IMPLEMENT_REFCOUNTING(ShellDeleteCookiesCallback);
};

// Delivers page text requested for the AI side panel.
class ShellTextVisitor : public CefStringVisitor {
 public:
  explicit ShellTextVisitor(uint64_t tag) : tag_(tag) {}

  void Visit(const CefString& text) override {
    if (g_callbacks && g_callbacks->on_page_text) {
      std::string value = text.ToString();
      value.resize(std::min<size_t>(value.size(), 64 * 1024));
      g_callbacks->on_page_text(tag_, value.c_str());
    }
  }

 private:
  const uint64_t tag_;
  IMPLEMENT_REFCOUNTING(ShellTextVisitor);
};

// Reports page audio activity for the tab mute indicator. PCM packets are
// discarded: the shell never renders audio itself, it only reflects state.
class ShellAudioHandler : public CefAudioHandler {
 public:
  explicit ShellAudioHandler(uint64_t tag) : tag_(tag) {}

  void OnAudioStreamStarted(CefRefPtr<CefBrowser> browser,
                            const CefAudioParameters& params,
                            int channels) override {
    (void)browser;
    (void)params;
    (void)channels;
    if (g_callbacks && g_callbacks->on_audio_state) {
      g_callbacks->on_audio_state(tag_, 1);
    }
  }

  void OnAudioStreamPacket(CefRefPtr<CefBrowser> browser,
                           const float** data,
                           int frames,
                           int64_t pts) override {
    (void)browser;
    (void)data;
    (void)frames;
    (void)pts;
  }

  void OnAudioStreamStopped(CefRefPtr<CefBrowser> browser) override {
    (void)browser;
    if (g_callbacks && g_callbacks->on_audio_state) {
      g_callbacks->on_audio_state(tag_, 0);
    }
  }

  void OnAudioStreamError(CefRefPtr<CefBrowser> browser,
                          const CefString& message) override {
    (void)browser;
    (void)message;
    if (g_callbacks && g_callbacks->on_audio_state) {
      g_callbacks->on_audio_state(tag_, 0);
    }
  }

 private:
  const uint64_t tag_;
  IMPLEMENT_REFCOUNTING(ShellAudioHandler);
};

class ShellDownloadHandler : public CefDownloadHandler {
 public:
  explicit ShellDownloadHandler(uint64_t tag) : tag_(tag) {}

  bool CanDownload(CefRefPtr<CefBrowser> browser,
                   const CefString& url,
                   const CefString& request_method) override {
    (void)browser;
    (void)url;
    (void)request_method;
    return true;
  }

  bool OnBeforeDownload(CefRefPtr<CefBrowser> browser,
                        CefRefPtr<CefDownloadItem> download_item,
                        const CefString& suggested_name,
                        CefRefPtr<CefBeforeDownloadCallback> callback) override {
    (void)browser;
    (void)download_item;
    if (!callback) {
      return false;
    }
    callback->Continue(CefString(DownloadPathFor(suggested_name.ToString())),
                       false);
    return true;
  }

  void OnDownloadUpdated(CefRefPtr<CefBrowser> browser,
                         CefRefPtr<CefDownloadItem> download_item,
                         CefRefPtr<CefDownloadItemCallback> callback) override {
    (void)browser;
    if (!download_item || !download_item->IsValid()) {
      return;
    }
    int state = 0;
    if (download_item->IsComplete()) {
      state = 1;
    } else if (download_item->IsCanceled() || download_item->IsInterrupted()) {
      state = 2;
    }
    const uint64_t id = download_item->GetId();
    if (state == 0 && callback) {
      g_download_callbacks[id] = callback;
    } else {
      g_download_callbacks.erase(id);
    }
    if (!g_callbacks || !g_callbacks->on_download_update) {
      return;
    }
    const int64_t raw_total = download_item->GetTotalBytes();
    const int64_t raw_received = download_item->GetReceivedBytes();
    const uint64_t total = raw_total > 0 ? static_cast<uint64_t>(raw_total) : 0;
    const uint64_t received =
        raw_received > 0 ? static_cast<uint64_t>(raw_received) : 0;
    const std::string path = download_item->GetFullPath().ToString();
    g_callbacks->on_download_update(tag_, id, state, total, received,
                                    path.c_str());
  }

 private:
  const uint64_t tag_;
  IMPLEMENT_REFCOUNTING(ShellDownloadHandler);
};

class ShellPermissionHandler : public CefPermissionHandler {
 public:
  explicit ShellPermissionHandler(uint64_t tag) : tag_(tag) {}

  bool OnRequestMediaAccessPermission(
      CefRefPtr<CefBrowser> browser,
      CefRefPtr<CefFrame> frame,
      const CefString& requesting_origin,
      uint32_t requested_permissions,
      CefRefPtr<CefMediaAccessCallback> callback) override {
    (void)browser;
    (void)frame;
    if (!callback) {
      return false;
    }
    const uint64_t id = g_next_prompt_id++;
    PermissionEntry entry;
    entry.media = true;
    entry.permissions = requested_permissions;
    entry.media_callback = callback;
    g_permissions[{tag_, id}] = entry;
    if (g_callbacks && g_callbacks->on_permission_request) {
      const std::string origin = requesting_origin.ToString();
      g_callbacks->on_permission_request(tag_, id, 0, origin.c_str(),
                                         requested_permissions);
    }
    return true;
  }

  bool OnShowPermissionPrompt(
      CefRefPtr<CefBrowser> browser,
      uint64_t prompt_id,
      const CefString& requesting_origin,
      uint32_t requested_permissions,
      CefRefPtr<CefPermissionPromptCallback> callback) override {
    (void)browser;
    if (!callback) {
      return false;
    }
    const uint64_t id = g_next_prompt_id++;
    PermissionEntry entry;
    entry.media = false;
    entry.permissions = requested_permissions;
    entry.cef_prompt_id = prompt_id;
    entry.prompt_callback = callback;
    g_permissions[{tag_, id}] = entry;
    if (g_callbacks && g_callbacks->on_permission_request) {
      const std::string origin = requesting_origin.ToString();
      g_callbacks->on_permission_request(tag_, id, 1, origin.c_str(),
                                         requested_permissions);
    }
    return true;
  }

  void OnDismissPermissionPrompt(
      CefRefPtr<CefBrowser> browser,
      uint64_t prompt_id,
      cef_permission_request_result_t result) override {
    (void)browser;
    (void)result;
    for (auto it = g_permissions.begin(); it != g_permissions.end(); ++it) {
      if (it->first.first == tag_ && !it->second.media &&
          it->second.cef_prompt_id == prompt_id) {
        const uint64_t id = it->first.second;
        g_permissions.erase(it);
        if (g_callbacks && g_callbacks->on_permission_dismissed) {
          g_callbacks->on_permission_dismissed(tag_, id);
        }
        return;
      }
    }
  }

 private:
  const uint64_t tag_;
  IMPLEMENT_REFCOUNTING(ShellPermissionHandler);
};

class ShellJSDialogHandler : public CefJSDialogHandler {
 public:
  explicit ShellJSDialogHandler(uint64_t tag) : tag_(tag) {}

  bool OnJSDialog(CefRefPtr<CefBrowser> browser,
                  const CefString& origin_url,
                  JSDialogType dialog_type,
                  const CefString& message_text,
                  const CefString& default_prompt_text,
                  CefRefPtr<CefJSDialogCallback> callback,
                  bool& suppress_message) override {
    (void)browser;
    (void)suppress_message;
    if (!callback) {
      return false;
    }
    const uint64_t id = g_next_dialog_id++;
    g_js_dialogs[{tag_, id}] = callback;
    if (g_callbacks && g_callbacks->on_js_dialog) {
      const std::string origin = origin_url.ToString();
      const std::string message = message_text.ToString();
      const std::string prompt = default_prompt_text.ToString();
      g_callbacks->on_js_dialog(tag_, id, static_cast<int>(dialog_type),
                                origin.c_str(), message.c_str(), prompt.c_str());
    }
    return true;
  }

  bool OnBeforeUnloadDialog(CefRefPtr<CefBrowser> browser,
                            const CefString& message_text,
                            bool is_reload,
                            CefRefPtr<CefJSDialogCallback> callback) override {
    (void)browser;
    (void)is_reload;
    if (!callback) {
      return false;
    }
    const uint64_t id = g_next_dialog_id++;
    g_js_dialogs[{tag_, id}] = callback;
    if (g_callbacks && g_callbacks->on_js_dialog) {
      const std::string message = message_text.ToString();
      g_callbacks->on_js_dialog(tag_, id, 4, "", message.c_str(), "");
    }
    return true;
  }

  void OnResetDialogState(CefRefPtr<CefBrowser> browser) override {
    (void)browser;
    for (auto it = g_js_dialogs.begin(); it != g_js_dialogs.end();) {
      if (it->first.first == tag_) {
        it = g_js_dialogs.erase(it);
      } else {
        ++it;
      }
    }
    if (g_callbacks && g_callbacks->on_js_dialog_closed) {
      g_callbacks->on_js_dialog_closed(tag_);
    }
  }

  void OnDialogClosed(CefRefPtr<CefBrowser> browser) override {
    OnResetDialogState(browser);
  }

 private:
  const uint64_t tag_;
  IMPLEMENT_REFCOUNTING(ShellJSDialogHandler);
};

// Forwards context-menu intent to the shell UI and suppresses the native menu.
class ShellContextMenuHandler : public CefContextMenuHandler {
 public:
  explicit ShellContextMenuHandler(uint64_t tag) : tag_(tag) {}

  void OnBeforeContextMenu(CefRefPtr<CefBrowser> browser,
                           CefRefPtr<CefFrame> frame,
                           CefRefPtr<CefContextMenuParams> params,
                           CefRefPtr<CefMenuModel> model) override {
    (void)frame;
    model->Clear();
    if (g_callbacks && g_callbacks->on_context_menu) {
      const std::string link = params->GetLinkUrl().ToString();
      const std::string image = params->GetMediaType() == CM_MEDIATYPE_IMAGE
                                    ? params->GetSourceUrl().ToString()
                                    : std::string();
      const std::string selection = params->GetSelectionText().ToString();
      g_callbacks->on_context_menu(
          tag_, link.c_str(), image.c_str(),
          selection.substr(0, 512).c_str(), params->IsEditable() ? 1 : 0);
    }
  }

 private:
  const uint64_t tag_;
  IMPLEMENT_REFCOUNTING(ShellContextMenuHandler);
};

// Cancels requests whose host matches the tracker/ads suffix set. The decision
// itself is made in Rust through on_filter_check; blocked hits are counted per
// browser tag on the shell side.
class ShellRequestHandler : public CefRequestHandler,
                            public CefResourceRequestHandler {
 public:
  explicit ShellRequestHandler(uint64_t tag) : tag_(tag) {}

  CefRefPtr<CefResourceRequestHandler> GetResourceRequestHandler(
      CefRefPtr<CefBrowser> browser,
      CefRefPtr<CefFrame> frame,
      CefRefPtr<CefRequest> request,
      bool is_navigation,
      bool is_download,
      const CefString& request_initiator,
      bool& disable_default_handling) override {
    (void)browser;
    (void)frame;
    (void)request;
    (void)is_navigation;
    (void)is_download;
    (void)request_initiator;
    (void)disable_default_handling;
    return this;
  }

  ReturnValue OnBeforeResourceLoad(CefRefPtr<CefBrowser> browser,
                                   CefRefPtr<CefFrame> frame,
                                   CefRefPtr<CefRequest> request,
                                   CefRefPtr<CefCallback> callback) override {
    (void)frame;
    (void)callback;
    if (!g_callbacks || !g_callbacks->on_filter_check) {
      return RV_CONTINUE;
    }
    CefURLParts parts;
    if (!CefParseURL(request->GetURL(), parts)) {
      return RV_CONTINUE;
    }
    const std::string host = CefString(&parts.host).ToString();
    if (host.empty() || g_callbacks->on_filter_check(host.c_str()) == 0) {
      return RV_CONTINUE;
    }
    if (g_callbacks->on_request_blocked) {
      g_callbacks->on_request_blocked(tag_);
    }
    return RV_CANCEL;
  }

 private:
  const uint64_t tag_;
  IMPLEMENT_REFCOUNTING(ShellRequestHandler);
};

// Reports find-in-page progress from CefBrowserHost::Find() to the shell UI.
class ShellFindHandler : public CefFindHandler {
 public:
  explicit ShellFindHandler(uint64_t tag) : tag_(tag) {}

  void OnFindResult(CefRefPtr<CefBrowser> browser, int identifier, int count,
                    const CefRect& selectionRect, int activeMatchOrdinal,
                    bool finalUpdate) override {
    if (g_callbacks && g_callbacks->on_find_result) {
      g_callbacks->on_find_result(tag_, count, activeMatchOrdinal,
                                  finalUpdate ? 1 : 0);
    }
  }

 private:
  const uint64_t tag_;
  IMPLEMENT_REFCOUNTING(ShellFindHandler);
};

class ShellClient : public CefClient {
 public:
  explicit ShellClient(uint64_t tag)
      : render_(new ShellRenderHandler(tag)),
        life_(new ShellLifeSpanHandler(tag)),
        load_(new ShellLoadHandler(tag)),
        display_(new ShellDisplayHandler(tag)),
        download_(new ShellDownloadHandler(tag)),
        permission_(new ShellPermissionHandler(tag)),
        jsdialog_(new ShellJSDialogHandler(tag)),
        find_(new ShellFindHandler(tag)),
        context_(new ShellContextMenuHandler(tag)),
        request_(new ShellRequestHandler(tag)),
        audio_(new ShellAudioHandler(tag)),
        print_(new ShellPrintHandler()),
        tag_(tag) {}

  CefRefPtr<CefRenderHandler> GetRenderHandler() override { return render_; }
  CefRefPtr<CefLifeSpanHandler> GetLifeSpanHandler() override { return life_; }
  CefRefPtr<CefLoadHandler> GetLoadHandler() override { return load_; }
  CefRefPtr<CefDisplayHandler> GetDisplayHandler() override { return display_; }
  CefRefPtr<CefDownloadHandler> GetDownloadHandler() override { return download_; }
  CefRefPtr<CefPermissionHandler> GetPermissionHandler() override {
    return permission_;
  }
  CefRefPtr<CefJSDialogHandler> GetJSDialogHandler() override {
    return jsdialog_;
  }
  CefRefPtr<CefFindHandler> GetFindHandler() override { return find_; }
  CefRefPtr<CefContextMenuHandler> GetContextMenuHandler() override {
    return context_;
  }
  CefRefPtr<CefRequestHandler> GetRequestHandler() override {
    return request_;
  }
  CefRefPtr<CefAudioHandler> GetAudioHandler() override { return audio_; }
  CefRefPtr<CefPrintHandler> GetPrintHandler() override { return print_; }

  bool OnProcessMessageReceived(
      CefRefPtr<CefBrowser> browser, CefRefPtr<CefFrame> frame,
      CefProcessId source_process,
      CefRefPtr<CefProcessMessage> message) override {
    (void)browser;
    (void)frame;
    if (source_process != PID_RENDERER || !message) {
      return false;
    }
    if (message->GetName().ToString() != "ioncore_pid") {
      return false;
    }
    CefRefPtr<CefListValue> args = message->GetArgumentList();
    if (!args || args->GetSize() < 1) {
      return false;
    }
    int pid = args->GetInt(0);
    if (g_callbacks && g_callbacks->on_tab_pid) {
      g_callbacks->on_tab_pid(tag_, pid);
    }
    return true;
  }

 private:
  CefRefPtr<ShellRenderHandler> render_;
  CefRefPtr<ShellLifeSpanHandler> life_;
  CefRefPtr<ShellLoadHandler> load_;
  CefRefPtr<ShellDisplayHandler> display_;
  CefRefPtr<ShellDownloadHandler> download_;
  CefRefPtr<ShellPermissionHandler> permission_;
  CefRefPtr<ShellJSDialogHandler> jsdialog_;
  CefRefPtr<ShellFindHandler> find_;
  CefRefPtr<ShellContextMenuHandler> context_;
  CefRefPtr<ShellRequestHandler> request_;
  CefRefPtr<ShellAudioHandler> audio_;
  CefRefPtr<ShellPrintHandler> print_;
  const uint64_t tag_;
  IMPLEMENT_REFCOUNTING(ShellClient);
};

// Resolves the devtools frontend URL for a target by querying the remote
// debugging HTTP endpoint (/json/list) with CefURLRequest.
class DevToolsFrontendClient : public CefURLRequestClient {
 public:
  DevToolsFrontendClient(uint64_t tag, std::string target_id)
      : tag_(tag), target_id_(std::move(target_id)) {}

  void OnRequestComplete(CefRefPtr<CefURLRequest> request) override {
    Finish(request->GetRequestStatus() == UR_SUCCESS,
           request->GetRequestStatus() == UR_SUCCESS
               ? std::string()
               : std::string("DevTools HTTP request failed"));
  }

  void OnDownloadData(CefRefPtr<CefURLRequest> request, const void* data,
                      size_t size) override {
    body_.append(static_cast<const char*>(data), size);
  }

  void OnDownloadProgress(CefRefPtr<CefURLRequest> request, int64_t current,
                          int64_t total) override {}
  void OnUploadProgress(CefRefPtr<CefURLRequest> request, int64_t current,
                        int64_t total) override {}
  bool GetAuthCredentials(bool isProxy, const CefString& host, int port,
                          const CefString& realm, const CefString& scheme,
                          CefRefPtr<CefAuthCallback> callback) override {
    return false;
  }

 private:
  void Finish(bool ok, std::string error) {
    if (done_) return;
    done_ = true;
    std::string url;
    if (ok) {
      CefRefPtr<CefValue> parsed = CefParseJSON(body_, JSON_PARSER_RFC);
      if (parsed && parsed->GetType() == VTYPE_LIST) {
        CefRefPtr<CefListValue> list = parsed->GetList();
        for (size_t i = 0; i < list->GetSize(); ++i) {
          CefRefPtr<CefDictionaryValue> entry = list->GetDictionary(i);
          if (!entry || entry->GetString("id") != target_id_) {
            continue;
          }
          url = entry->GetString("devtoolsFrontendUrl");
          break;
        }
      }
      if (!url.empty() && url.rfind("http", 0) != 0) {
        url = "http://127.0.0.1:" + std::to_string(g_devtools_port) + url;
      }
      if (url.empty()) {
        ok = false;
        error = "target not listed";
      }
    }
    if (g_callbacks && g_callbacks->on_devtools_result) {
      g_callbacks->on_devtools_result(tag_, ok ? url.c_str() : "",
                                      error.c_str());
    }
  }

  uint64_t tag_;
  std::string target_id_;
  std::string body_;
  bool done_ = false;
  IMPLEMENT_REFCOUNTING(DevToolsFrontendClient);
};

// Captures Target.getTargetInfo result to learn the targetId of a browser tag.
class DevToolsObserver : public CefDevToolsMessageObserver {
 public:
  DevToolsObserver(uint64_t tag, int message_id)
      : tag_(tag), message_id_(message_id) {}

  void SetMessageId(int id) { message_id_ = id; }

  void OnDevToolsMethodResult(CefRefPtr<CefBrowser> browser, int message_id,
                              bool success, const void* result,
                              size_t result_size) override {
    if (message_id != message_id_ || !g_callbacks ||
        !g_callbacks->on_devtools_result) {
      return;
    }
    std::string target_id;
    if (success && result) {
      CefRefPtr<CefValue> parsed = CefParseJSON(
          CefString(std::string(static_cast<const char*>(result), result_size)),
          JSON_PARSER_RFC);
      CefRefPtr<CefDictionaryValue> dict =
          parsed ? parsed->GetDictionary() : nullptr;
      CefRefPtr<CefDictionaryValue> info =
          dict ? dict->GetDictionary("targetInfo") : nullptr;
      if (info) {
        target_id = info->GetString("targetId");
      }
    }
    if (target_id.empty()) {
      g_callbacks->on_devtools_result(tag_, "", "no target info");
      return;
    }
    CefRefPtr<CefRequest> request = CefRequest::Create();
    request->SetMethod("GET");
    request->SetURL("http://127.0.0.1:" + std::to_string(g_devtools_port) +
                    "/json/list");
    request->SetFlags(UR_FLAG_SKIP_CACHE | UR_FLAG_DISABLE_CACHE);
    CefURLRequest::Create(request, new DevToolsFrontendClient(tag_, target_id),
                          nullptr);
  }

  bool OnDevToolsMessage(CefRefPtr<CefBrowser> browser, const void* message,
                         size_t message_size) override {
    return false;
  }
  void OnDevToolsEvent(CefRefPtr<CefBrowser> browser,
                       const CefString& method, const void* params,
                       size_t params_size) override {}
  void OnDevToolsAgentAttached(CefRefPtr<CefBrowser> browser) override {}
  void OnDevToolsAgentDetached(CefRefPtr<CefBrowser> browser) override {}

 private:
  uint64_t tag_;
  int message_id_;
  IMPLEMENT_REFCOUNTING(DevToolsObserver);
};

// Delivers Performance.getMetrics answers for one browser tag to the shell.
class MetricsObserver : public CefDevToolsMessageObserver {
 public:
  explicit MetricsObserver(uint64_t tag) : tag_(tag) {}

  void OnDevToolsMethodResult(CefRefPtr<CefBrowser> browser, int message_id,
                              bool success, const void* result,
                              size_t result_size) override {
    std::pair<uint64_t, uint64_t> request;
    {
      std::lock_guard<std::mutex> lock(g_metrics_mutex);
      auto it = g_metrics_requests.find(message_id);
      if (it == g_metrics_requests.end() || it->second.first != tag_) {
        return;
      }
      request = it->second;
      g_metrics_requests.erase(it);
    }
    if (!g_callbacks || !g_callbacks->on_tab_metrics) {
      return;
    }
    std::string body;
    if (success && result) {
      body.assign(static_cast<const char*>(result), result_size);
    }
    g_callbacks->on_tab_metrics(request.first, request.second, body.c_str());
  }

  bool OnDevToolsMessage(CefRefPtr<CefBrowser> browser, const void* message,
                         size_t message_size) override {
    return false;
  }
  void OnDevToolsEvent(CefRefPtr<CefBrowser> browser,
                       const CefString& method, const void* params,
                       size_t params_size) override {}
  void OnDevToolsAgentAttached(CefRefPtr<CefBrowser> browser) override {}
  void OnDevToolsAgentDetached(CefRefPtr<CefBrowser> browser) override {}

 private:
  uint64_t tag_;
  IMPLEMENT_REFCOUNTING(MetricsObserver);
};

// Serves ioncore://suggest by proxying the engine autocomplete endpoints
// (DuckDuckGo, Google, Bing all answer ["q",["s1",...]]).
class SuggestResourceHandler : public CefResourceHandler {
 public:
  explicit SuggestResourceHandler(std::string url) : url_(std::move(url)) {}

  bool Open(CefRefPtr<CefRequest> request, bool& handle_request,
            CefRefPtr<CefCallback> callback) override;

  void GetResponseHeaders(CefRefPtr<CefResponse> response,
                          int64_t& response_length,
                          CefString& redirectUrl) override {
    std::lock_guard<std::mutex> lock(mutex_);
    response->SetStatus(ready_ ? status_ : 200);
    response->SetMimeType("application/json");
    CefResponse::HeaderMap headers;
    headers.insert(std::make_pair("Access-Control-Allow-Origin", CefString("*")));
    response->SetHeaderMap(headers);
    response_length = ready_ ? static_cast<int64_t>(body_.size()) : -1;
    redirectUrl.clear();
  }

  bool Skip(int64_t bytes_to_skip, int64_t& bytes_skipped,
            CefRefPtr<CefResourceSkipCallback> callback) override {
    std::lock_guard<std::mutex> lock(mutex_);
    size_t skip = bytes_to_skip > 0 ? static_cast<size_t>(bytes_to_skip) : 0;
    size_t remaining = body_.size() - std::min(offset_, body_.size());
    size_t take = std::min(skip, remaining);
    offset_ += take;
    bytes_skipped = static_cast<int64_t>(take);
    return true;
  }

  bool Read(void* data_out, int bytes_to_read, int& bytes_read,
            CefRefPtr<CefResourceReadCallback> callback) override {
    std::lock_guard<std::mutex> lock(mutex_);
    if (offset_ >= body_.size() || !data_out || bytes_to_read <= 0) {
      bytes_read = 0;
      return false;
    }
    size_t chunk = std::min(static_cast<size_t>(bytes_to_read),
                            body_.size() - offset_);
    memcpy(data_out, body_.data() + offset_, chunk);
    offset_ += chunk;
    bytes_read = static_cast<int>(chunk);
    return true;
  }

  void Cancel() override {
    std::lock_guard<std::mutex> lock(mutex_);
    canceled_ = true;
    callback_ = nullptr;
  }

  const std::string& url() const { return url_; }

  void StartRequest() {
    {
      std::lock_guard<std::mutex> lock(mutex_);
      if (canceled_) {
        return;
      }
    }
    CefRefPtr<CefRequest> fetch = CefRequest::Create();
    fetch->SetMethod("GET");
    fetch->SetURL(url_);
    fetch->SetFlags(UR_FLAG_SKIP_CACHE | UR_FLAG_DISABLE_CACHE);
    CefURLRequest::Create(fetch, new SuggestFetcher(this), nullptr);
  }

  void OnFetched(int status, const std::string& body) {
    CefRefPtr<CefCallback> callback;
    {
      std::lock_guard<std::mutex> lock(mutex_);
      ready_ = true;
      status_ = status == 200 ? 200 : 502;
      body_ = status == 200 ? body : "[]";
      callback = callback_;
      callback_ = nullptr;
    }
    if (callback) {
      callback->Continue();
    }
  }

 private:
  // Collects the proxied response bytes and signals completion.
  class SuggestFetcher : public CefURLRequestClient {
   public:
    explicit SuggestFetcher(CefRefPtr<SuggestResourceHandler> owner)
        : owner_(owner) {}

    void OnRequestComplete(CefRefPtr<CefURLRequest> request) override {
      int status = 0;
      if (request->GetRequestStatus() == UR_SUCCESS &&
          request->GetResponse()) {
        status = request->GetResponse()->GetStatus();
      }
      if (owner_) {
        CefRefPtr<SuggestResourceHandler> owner = owner_;
        owner_ = nullptr;
        owner->OnFetched(status, data_);
      }
    }

    void OnDownloadData(CefRefPtr<CefURLRequest> request, const void* data,
                        size_t size) override {
      data_.append(static_cast<const char*>(data), size);
    }

    bool GetAuthCredentials(bool isProxy, const CefString& host, int port,
                            const CefString& realm, const CefString& scheme,
                            CefRefPtr<CefAuthCallback> callback) override {
      return false;
    }
    void OnDownloadProgress(CefRefPtr<CefURLRequest> request,
                            int64_t current, int64_t total) override {}
    void OnUploadProgress(CefRefPtr<CefURLRequest> request, int64_t current,
                          int64_t total) override {}

   private:
    CefRefPtr<SuggestResourceHandler> owner_;
    std::string data_;
    IMPLEMENT_REFCOUNTING(SuggestFetcher);
  };

  std::string url_;
  std::mutex mutex_;
  bool canceled_ = false;
  bool ready_ = false;
  int status_ = 200;
  std::string body_;
  size_t offset_ = 0;
  CefRefPtr<CefCallback> callback_;
  IMPLEMENT_REFCOUNTING(SuggestResourceHandler);
};

// Creates the upstream URL request on the UI thread, where CefURLRequest
// requires a single-threaded task context.
class SuggestStartTask : public CefTask {
 public:
  explicit SuggestStartTask(CefRefPtr<SuggestResourceHandler> handler)
      : handler_(handler) {}

  void Execute() override {
    if (handler_) {
      handler_->StartRequest();
    }
  }

 private:
  CefRefPtr<SuggestResourceHandler> handler_;
  IMPLEMENT_REFCOUNTING(SuggestStartTask);
};

bool SuggestResourceHandler::Open(CefRefPtr<CefRequest> request,
                                  bool& handle_request,
                                  CefRefPtr<CefCallback> callback) {
  handle_request = false;
  if (url_.empty()) {
    {
      std::lock_guard<std::mutex> lock(mutex_);
      ready_ = true;
      status_ = 200;
      body_ = "[]";
    }
    callback->Continue();
    return true;
  }
  {
    std::lock_guard<std::mutex> lock(mutex_);
    callback_ = callback;
  }
  if (!CefPostTask(TID_UI, new SuggestStartTask(this))) {
    {
      std::lock_guard<std::mutex> lock(mutex_);
      ready_ = true;
      status_ = 500;
      body_ = "[]";
      callback_ = nullptr;
    }
    callback->Continue();
  }
  return true;
}

// Maps the suggest query to the engine autocomplete endpoint. The |q| value
// stays percent-encoded exactly as received.
std::string SuggestUpstreamUrl(const CefString& request_url) {
  const std::string url = request_url.ToString();
  size_t query = url.find('?');
  if (query == std::string::npos) {
    return std::string();
  }
  std::string engine = "duckduckgo";
  std::string q;
  std::string rest = url.substr(query + 1);
  size_t start = 0;
  while (start <= rest.size()) {
    size_t end = rest.find('&', start);
    std::string pair =
        end == std::string::npos ? rest.substr(start) : rest.substr(start, end - start);
    size_t equals = pair.find('=');
    if (equals != std::string::npos) {
      std::string key = pair.substr(0, equals);
      std::string value = pair.substr(equals + 1);
      if (key == "engine") {
        engine = value;
      } else if (key == "q") {
        q = value;
      }
    }
    if (end == std::string::npos) {
      break;
    }
    start = end + 1;
  }
  if (engine == "google") {
    return "https://www.google.com/complete/search?client=chrome&q=" + q;
  }
  if (engine == "bing") {
    return "https://api.bing.com/osjson.aspx?query=" + q;
  }
  return "https://duckduckgo.com/ac/?type=list&q=" + q;
}

class SuggestSchemeFactory : public CefSchemeHandlerFactory {
 public:
  CefRefPtr<CefResourceHandler> Create(CefRefPtr<CefBrowser> browser,
                                       CefRefPtr<CefFrame> frame,
                                       const CefString& scheme_name,
                                       CefRefPtr<CefRequest> request) override {
    return new SuggestResourceHandler(SuggestUpstreamUrl(request->GetURL()));
  }

 private:
  IMPLEMENT_REFCOUNTING(SuggestSchemeFactory);
};

// Handles the new tab page's bookmark CRUD requests on the IO thread: replies
// immediately and forwards the query string to the UI thread callback.
class BookmarkCommandHandler : public CefResourceHandler {
 public:
  explicit BookmarkCommandHandler(std::string query)
      : query_(std::move(query)) {}

  bool Open(CefRefPtr<CefRequest> request, bool& handle_request,
            CefRefPtr<CefCallback> callback) override {
    (void)request;
    (void)callback;
    handle_request = true;
    body_ = "{\"ok\":true}";
    CefPostTask(TID_UI, new BookmarkNotifyTask(query_));
    return true;
  }

  void GetResponseHeaders(CefRefPtr<CefResponse> response,
                          int64_t& response_length,
                          CefString& redirectUrl) override {
    response->SetStatus(200);
    response->SetMimeType("application/json");
    CefResponse::HeaderMap headers;
    headers.insert(std::make_pair("Access-Control-Allow-Origin", CefString("*")));
    headers.insert(std::make_pair("Cache-Control", CefString("no-store")));
    response->SetHeaderMap(headers);
    response_length = static_cast<int64_t>(body_.size());
    redirectUrl.clear();
  }

  bool Skip(int64_t bytes_to_skip, int64_t& bytes_skipped,
            CefRefPtr<CefResourceSkipCallback> callback) override {
    (void)callback;
    size_t skip = bytes_to_skip > 0 ? static_cast<size_t>(bytes_to_skip) : 0;
    size_t remaining = body_.size() - std::min(offset_, body_.size());
    size_t take = std::min(skip, remaining);
    offset_ += take;
    bytes_skipped = static_cast<int64_t>(take);
    return true;
  }

  bool Read(void* data_out, int bytes_to_read, int& bytes_read,
            CefRefPtr<CefResourceReadCallback> callback) override {
    (void)callback;
    if (offset_ >= body_.size() || !data_out || bytes_to_read <= 0) {
      bytes_read = 0;
      return false;
    }
    size_t chunk =
        std::min(static_cast<size_t>(bytes_to_read), body_.size() - offset_);
    memcpy(data_out, body_.data() + offset_, chunk);
    offset_ += chunk;
    bytes_read = static_cast<int>(chunk);
    return true;
  }

  void Cancel() override {}

 private:
  class BookmarkNotifyTask : public CefTask {
   public:
    explicit BookmarkNotifyTask(const std::string& query) : query_(query) {}
    void Execute() override {
      if (g_callbacks && g_callbacks->on_newtab_command) {
        g_callbacks->on_newtab_command(query_.c_str());
      }
    }
   private:
    std::string query_;
    IMPLEMENT_REFCOUNTING(BookmarkNotifyTask);
  };

  std::string query_;
  std::string body_;
  size_t offset_ = 0;
  IMPLEMENT_REFCOUNTING(BookmarkCommandHandler);
};

std::string BookmarkQueryFromUrl(const CefString& request_url) {
  const std::string url = request_url.ToString();
  size_t query = url.find('?');
  if (query == std::string::npos) {
    return std::string();
  }
  return url.substr(query + 1);
}

class BookmarksSchemeFactory : public CefSchemeHandlerFactory {
 public:
  CefRefPtr<CefResourceHandler> Create(CefRefPtr<CefBrowser> browser,
                                       CefRefPtr<CefFrame> frame,
                                       const CefString& scheme_name,
                                       CefRefPtr<CefRequest> request) override {
    (void)browser;
    (void)frame;
    (void)scheme_name;
    return new BookmarkCommandHandler(BookmarkQueryFromUrl(request->GetURL()));
  }

 private:
  IMPLEMENT_REFCOUNTING(BookmarksSchemeFactory);
};

// Answers renderer-process requests (currently only the pid handshake).
class ShellRenderProcessHandler : public CefRenderProcessHandler {
 public:
  bool OnProcessMessageReceived(
      CefRefPtr<CefBrowser> browser, CefRefPtr<CefFrame> frame,
      CefProcessId source_process,
      CefRefPtr<CefProcessMessage> message) override {
    (void)browser;
    if (source_process != PID_BROWSER || !message || !frame) {
      return false;
    }
    if (message->GetName().ToString() != "ioncore_get_pid") {
      return false;
    }
    CefRefPtr<CefProcessMessage> reply =
        CefProcessMessage::Create("ioncore_pid");
    CefRefPtr<CefListValue> args = reply->GetArgumentList();
    if (!args) {
      return false;
    }
    args->SetSize(1);
    args->SetInt(0, static_cast<int>(getpid()));
    frame->SendProcessMessage(PID_BROWSER, reply);
    return true;
  }

 private:
  IMPLEMENT_REFCOUNTING(ShellRenderProcessHandler);
};

class ShellApp : public CefApp, public CefBrowserProcessHandler {
 public:
  ShellApp() : render_process_(new ShellRenderProcessHandler()) {}

  void OnBeforeCommandLineProcessing(
      const CefString& process_type,
      CefRefPtr<CefCommandLine> command_line) override {
    if (!process_type.empty()) {
      return;
    }
    // Leased accelerated OSR paints only; any other path fails closed.
    command_line->AppendSwitch("ioncore-osr-leases");
    command_line->AppendSwitchWithValue("ozone-platform", "x11");
    command_line->AppendSwitch("disable-background-networking");
    command_line->AppendSwitch("no-proxy-server");
    command_line->AppendSwitch("disable-software-rasterizer");
    command_line->AppendSwitchWithValue("use-gl", "angle");
    command_line->AppendSwitchWithValue("use-angle", "vulkan");
    command_line->AppendSwitchWithValue("enable-features",
                                        "Vulkan,NetworkServiceInProcess2");
    command_line->AppendSwitchWithValue("disable-features",
                                        "UsePersistentCacheForCodeCache");
    command_line->AppendSwitch("disable-gpu-sandbox");
    command_line->AppendSwitch("disable-dev-shm-usage");
    command_line->AppendSwitch("ignore-gpu-blocklist");
    command_line->AppendSwitch("enable-gpu-rasterization");
  }

  CefRefPtr<CefBrowserProcessHandler> GetBrowserProcessHandler() override {
    return this;
  }

  CefRefPtr<CefRenderProcessHandler> GetRenderProcessHandler() override {
    return render_process_;
  }

  void OnRegisterCustomSchemes(CefRawPtr<CefSchemeRegistrar> registrar) override {
    if (registrar) {
      registrar->AddCustomScheme(
          "ioncore", CEF_SCHEME_OPTION_STANDARD | CEF_SCHEME_OPTION_SECURE |
                         CEF_SCHEME_OPTION_CORS_ENABLED |
                         CEF_SCHEME_OPTION_FETCH_ENABLED);
    }
  }

  void OnContextInitialized() override {
    CefRegisterSchemeHandlerFactory("ioncore", "suggest",
                                    new SuggestSchemeFactory());
    CefRegisterSchemeHandlerFactory("ioncore", "bookmarks",
                                    new BookmarksSchemeFactory());
  }

  void OnScheduleMessagePumpWork(int64_t delay_ms) override {
    if (g_callbacks && g_callbacks->schedule_pump) {
      g_callbacks->schedule_pump(delay_ms);
    }
  }

 private:
  CefRefPtr<ShellRenderProcessHandler> render_process_;
  IMPLEMENT_REFCOUNTING(ShellApp);
};

CefRefPtr<ShellApp>& AppInstance() {
  static CefRefPtr<ShellApp> app;
  return app;
}

// Binds an ephemeral listener to reserve a TCP port, closes the socket and
// returns the port for CEF's remote debugging HTTP server.
uint32_t PickFreePort() {
  int fd = socket(AF_INET, SOCK_STREAM, 0);
  if (fd < 0) {
    return 0;
  }
  sockaddr_in address;
  memset(&address, 0, sizeof(address));
  address.sin_family = AF_INET;
  address.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
  address.sin_port = 0;
  if (bind(fd, reinterpret_cast<sockaddr*>(&address), sizeof(address)) != 0 ||
      listen(fd, 1) != 0) {
    close(fd);
    return 0;
  }
  socklen_t length = sizeof(address);
  uint32_t port = 0;
  if (getsockname(fd, reinterpret_cast<sockaddr*>(&address), &length) == 0) {
    port = ntohs(address.sin_port);
  }
  close(fd);
  return port;
}

}  // namespace

extern "C" {

int ioncore_cef_execute_process(int argc, char** argv) {
  if (!AppInstance()) {
    AppInstance() = new ShellApp();
  }
  CefMainArgs main_args(argc, argv);
  return CefExecuteProcess(main_args, AppInstance(), nullptr);
}

int ioncore_cef_initialize(int argc, char** argv, const char* subprocess_path,
                           const char* cache_path, const char* log_path,
                           const ioncore_cef_callbacks* callbacks) {
  if (!subprocess_path || !cache_path || !callbacks) {
    return 0;
  }
  g_callbacks = callbacks;
  g_cache_path = cache_path;
  g_download_dir.clear();
  g_clear_pending = false;
  g_purge_done.store(false);
  if (!AppInstance()) {
    AppInstance() = new ShellApp();
  }
  g_devtools_port = PickFreePort();
  CefMainArgs main_args(argc, argv);
  CefSettings settings;
  settings.no_sandbox = 1;
  settings.windowless_rendering_enabled = 1;
  settings.remote_debugging_port = static_cast<int>(g_devtools_port);
  settings.external_message_pump = 1;
  settings.log_severity = LOGSEVERITY_WARNING;
  CefString(&settings.browser_subprocess_path).FromString(subprocess_path);
  CefString(&settings.root_cache_path).FromString(cache_path);
  if (log_path) {
    CefString(&settings.log_file).FromString(log_path);
  }
  CefString(&settings.locale).FromString("en-US");
  if (!CefInitialize(main_args, settings, AppInstance(), nullptr)) {
    g_callbacks = nullptr;
    return 0;
  }
  return 1;
}

void ioncore_cef_do_message_loop_work(void) {
  CefDoMessageLoopWork();
  if (g_clear_pending && g_purge_done.exchange(false)) {
    ClearCoordinator::Finish();
  }
}

void ioncore_cef_shutdown(void) {
  g_devtools_port = 0;
  g_browsers.clear();
  g_views.clear();
  g_permissions.clear();
  g_js_dialogs.clear();
  g_download_callbacks.clear();
  g_download_dir.clear();
  g_cache_path.clear();
  g_clear_pending = false;
  g_purge_done.store(false);
  CefShutdown();
  AppInstance() = nullptr;
  g_callbacks = nullptr;
}

// -1 = follow IONCORE_CPU_PAINT, 0 = shared textures, 1 = CPU paint.
static int g_cpu_paint_runtime = -1;
static const int g_cpu_paint_env = [] {
  const char* mode = getenv("IONCORE_CPU_PAINT");
  return (mode && strcmp(mode, "1") == 0) ? 1 : 0;
}();

int CpuPaintDisabled() {
  return g_cpu_paint_runtime >= 0 ? g_cpu_paint_runtime : g_cpu_paint_env;
}

void ioncore_cef_set_cpu_paint(int disabled) {
  g_cpu_paint_runtime = disabled != 0 ? 1 : 0;
}

int ioncore_cef_create_browser(uint64_t tag, int width, int height, float scale,
                               const char* url) {
  if (!g_callbacks || url == nullptr || g_browsers.count(tag)) {
    return 0;
  }
  g_views[tag] = View{width, height, scale > 0.0f ? scale : 1.0f};
  // Shared (DMA-BUF) textures are the fast path; the CPU paint fallback is
  // selected at runtime for drivers that export empty buffers.
  const bool shared_textures = CpuPaintDisabled() == 0;
  CefWindowInfo window_info;
  window_info.SetAsWindowless(0);
  window_info.windowless_rendering_enabled = 1;
  window_info.shared_texture_enabled = shared_textures ? 1 : 0;
  window_info.bounds = CefRect(0, 0, width, height);
  CefBrowserSettings browser_settings;
  browser_settings.windowless_frame_rate = 60;
  CefRefPtr<ShellClient> client(new ShellClient(tag));
  return CefBrowserHost::CreateBrowser(window_info, client, CefString(url),
                                       browser_settings, nullptr, nullptr)
             ? 1
             : 0;
}

void ioncore_cef_set_view(uint64_t tag, int width, int height, float scale) {
  const float next_scale = scale > 0.0f ? scale : 1.0f;
  const auto existing = g_views.find(tag);
  const bool had = existing != g_views.end();
  const float previous_scale = had ? existing->second.scale : next_scale;
  g_views[tag] = View{width, height, next_scale};
  if (had) {
    if (CefRefPtr<CefBrowserHost> host = HostFor(tag)) {
      host->NotifyMoveOrResizeStarted();
      if (previous_scale != next_scale) {
        // Scale changes recreate OSR capture sessions and their lease pools.
        host->NotifyScreenInfoChanged();
      }
      host->WasResized();
      host->Invalidate(PET_VIEW);
    }
  }
}

void ioncore_cef_navigate(uint64_t tag, const char* url) {
  auto it = g_browsers.find(tag);
  if (it == g_browsers.end() || !it->second || url == nullptr) {
    return;
  }
  if (CefRefPtr<CefFrame> frame = it->second->GetMainFrame()) {
    frame->LoadURL(CefString(url));
  }
}

void ioncore_cef_back(uint64_t tag) {
  auto it = g_browsers.find(tag);
  if (it != g_browsers.end() && it->second) {
    it->second->GoBack();
  }
}

void ioncore_cef_forward(uint64_t tag) {
  auto it = g_browsers.find(tag);
  if (it != g_browsers.end() && it->second) {
    it->second->GoForward();
  }
}

void ioncore_cef_reload(uint64_t tag) {
  auto it = g_browsers.find(tag);
  if (it != g_browsers.end() && it->second) {
    it->second->Reload();
  }
}

void ioncore_cef_stop(uint64_t tag) {
  auto it = g_browsers.find(tag);
  if (it != g_browsers.end() && it->second) {
    it->second->StopLoad();
  }
}

void ioncore_cef_close(uint64_t tag, int force) {
  if (CefRefPtr<CefBrowserHost> host = HostFor(tag)) {
    host->CloseBrowser(force != 0);
  }
}

void ioncore_cef_invalidate(uint64_t tag) {
  if (CefRefPtr<CefBrowserHost> host = HostFor(tag)) {
    host->Invalidate(PET_VIEW);
  }
}

void ioncore_cef_set_hidden(uint64_t tag, int hidden) {
  if (CefRefPtr<CefBrowserHost> host = HostFor(tag)) {
    host->WasHidden(hidden != 0);
  }
}

void ioncore_cef_set_focus(uint64_t tag, int focus) {
  if (CefRefPtr<CefBrowserHost> host = HostFor(tag)) {
    host->SetFocus(focus != 0);
  }
}

int ioncore_cef_set_download_dir(const char* directory) {
  if (!directory || directory[0] == '\0') {
    return 0;
  }
  g_download_dir = directory;
  return 1;
}

int ioncore_cef_cancel_download(uint64_t id) {
  auto it = g_download_callbacks.find(id);
  if (it == g_download_callbacks.end() || !it->second) {
    return 0;
  }
  CefRefPtr<CefDownloadItemCallback> callback = it->second;
  g_download_callbacks.erase(it);
  callback->Cancel();
  return 1;
}

int ioncore_cef_execute_js(uint64_t tag, const char* code) {
  if (!code) {
    return 0;
  }
  auto it = g_browsers.find(tag);
  if (it == g_browsers.end() || !it->second) {
    return 0;
  }
  CefRefPtr<CefFrame> frame = it->second->GetMainFrame();
  if (!frame) {
    return 0;
  }
  frame->ExecuteJavaScript(CefString(code), CefString("ioncore://inject"), 0);
  return 1;
}

int ioncore_cef_frame_action(uint64_t tag, int action) {
  auto it = g_browsers.find(tag);
  if (it == g_browsers.end() || !it->second) {
    return 0;
  }
  CefRefPtr<CefFrame> frame = it->second->GetFocusedFrame();
  if (!frame) {
    frame = it->second->GetMainFrame();
  }
  if (!frame) {
    return 0;
  }
  switch (action) {
    case 0:
      frame->Copy();
      break;
    case 1:
      frame->Cut();
      break;
    case 2:
      frame->Paste();
      break;
    case 3:
      frame->SelectAll();
      break;
    default:
      return 0;
  }
  return 1;
}

int ioncore_cef_clear_cache(void) {
  if (g_cache_path.empty() || g_clear_pending) {
    return 0;
  }
  g_clear_pending = true;
  g_purge_done.store(false);
  CefRefPtr<ClearCoordinator> coordinator = new ClearCoordinator();
  coordinator->Start();
  return 1;
}

void ioncore_cef_mouse_move(uint64_t tag, int x, int y, uint32_t modifiers,
                            int leave) {
  if (CefRefPtr<CefBrowserHost> host = HostFor(tag)) {
    CefMouseEvent event;
    event.x = x;
    event.y = y;
    event.modifiers = modifiers;
    host->SendMouseMoveEvent(event, leave != 0);
  }
}

void ioncore_cef_mouse_click(uint64_t tag, int x, int y, int button, int up,
                             int click_count, uint32_t modifiers) {
  if (CefRefPtr<CefBrowserHost> host = HostFor(tag)) {
    CefMouseEvent event;
    event.x = x;
    event.y = y;
    event.modifiers = modifiers;
    CefBrowserHost::MouseButtonType type = MBT_LEFT;
    if (button == 1) {
      type = MBT_MIDDLE;
    } else if (button == 2) {
      type = MBT_RIGHT;
    }
    host->SendMouseClickEvent(event, type, up != 0,
                              click_count > 0 ? click_count : 1);
  }
}

void ioncore_cef_mouse_wheel(uint64_t tag, int x, int y, int dx, int dy,
                             uint32_t modifiers) {
  if (CefRefPtr<CefBrowserHost> host = HostFor(tag)) {
    CefMouseEvent event;
    event.x = x;
    event.y = y;
    event.modifiers = modifiers;
    host->SendMouseWheelEvent(event, dx, dy);
  }
}

void ioncore_cef_key(uint64_t tag, int type, uint32_t modifiers,
                     int windows_key_code, int native_key_code,
                     uint16_t character, uint16_t unmodified_character) {
  if (CefRefPtr<CefBrowserHost> host = HostFor(tag)) {
    CefKeyEvent event;
    switch (type) {
      case 0:
        event.type = KEYEVENT_RAWKEYDOWN;
        break;
      case 1:
        event.type = KEYEVENT_KEYDOWN;
        break;
      case 2:
        event.type = KEYEVENT_KEYUP;
        break;
      default:
        event.type = KEYEVENT_CHAR;
        break;
    }
    event.modifiers = modifiers;
    event.windows_key_code = windows_key_code;
    event.native_key_code = native_key_code;
    event.is_system_key = 0;
    event.character = static_cast<char16_t>(character);
    event.unmodified_character = static_cast<char16_t>(unmodified_character);
    event.focus_on_editable_field = 0;
    host->SendKeyEvent(event);
  }
}

int ioncore_cef_ime_commit(uint64_t tag, const uint16_t* text, size_t length) {
  if (!text || length == 0) {
    return 0;
  }
  CefRefPtr<CefBrowserHost> host = HostFor(tag);
  if (!host) {
    return 0;
  }
  CefString value(std::u16string(reinterpret_cast<const char16_t*>(text),
                                  length));
  host->ImeCommitText(value, CefRange(UINT32_MAX, UINT32_MAX), 0);
  return 1;
}

int ioncore_cef_devtools_open(uint64_t tag) {
  if (!g_callbacks || !g_callbacks->on_devtools_result || g_devtools_port == 0) {
    return 0;
  }
  auto it = g_browsers.find(tag);
  if (it == g_browsers.end() || !it->second) {
    return 0;
  }
  CefRefPtr<CefDevToolsMessageObserver> observer =
      new DevToolsObserver(tag, 0);
  it->second->GetHost()->AddDevToolsMessageObserver(observer);
  int message_id = g_devtools_message_id.fetch_add(1);
  static_cast<DevToolsObserver*>(observer.get())->SetMessageId(message_id);
  it->second->GetHost()->ExecuteDevToolsMethod(message_id, "Target.getTargetInfo",
                                               nullptr);
  return 1;
}

int ioncore_cef_tab_metrics(uint64_t tag, uint64_t seq) {
  auto it = g_browsers.find(tag);
  if (it == g_browsers.end() || !it->second) {
    return 0;
  }
  CefRefPtr<CefBrowserHost> host = it->second->GetHost();
  CefRefPtr<CefDevToolsMessageObserver> observer;
  bool first = false;
  {
    std::lock_guard<std::mutex> lock(g_metrics_mutex);
    auto entry = g_metrics_observers.find(tag);
    if (entry != g_metrics_observers.end()) {
      observer = entry->second;
    } else {
      observer = new MetricsObserver(tag);
      g_metrics_observers[tag] = observer;
      first = true;
    }
  }
  if (first) {
    host->AddDevToolsMessageObserver(observer);
    // Metrics accumulate from enablement time; send it once per browser.
    host->ExecuteDevToolsMethod(g_devtools_message_id.fetch_add(1),
                                "Performance.enable", nullptr);
  }
  int message_id = g_devtools_message_id.fetch_add(1);
  {
    std::lock_guard<std::mutex> lock(g_metrics_mutex);
    g_metrics_requests[message_id] = std::make_pair(tag, seq);
  }
  host->ExecuteDevToolsMethod(message_id, "Performance.getMetrics", nullptr);
  return 1;
}

int ioncore_cef_request_pid(uint64_t tag) {
  auto it = g_browsers.find(tag);
  if (it == g_browsers.end() || !it->second) {
    return 0;
  }
  CefRefPtr<CefFrame> frame = it->second->GetMainFrame();
  if (!frame) {
    return 0;
  }
  CefRefPtr<CefProcessMessage> message =
      CefProcessMessage::Create("ioncore_get_pid");
  frame->SendProcessMessage(PID_RENDERER, message);
  return 1;
}

void ioncore_cef_find(uint64_t tag, const char* text, int forward,
                      int match_case, int find_next) {
  auto it = g_browsers.find(tag);
  if (it == g_browsers.end() || !it->second) {
    return;
  }
  CefRefPtr<CefBrowserHost> host = it->second->GetHost();
  if (text == nullptr || *text == 0) {
    host->StopFinding(true);
    return;
  }
  host->Find(text, forward != 0, match_case != 0, find_next != 0);
}

void ioncore_cef_stop_find(uint64_t tag) {
  auto it = g_browsers.find(tag);
  if (it == g_browsers.end() || !it->second) {
    return;
  }
  it->second->GetHost()->StopFinding(true);
}

void ioncore_cef_set_zoom(uint64_t tag, double level) {
  auto it = g_browsers.find(tag);
  if (it == g_browsers.end() || !it->second) {
    return;
  }
  it->second->GetHost()->SetZoomLevel(level);
}

double ioncore_cef_get_zoom(uint64_t tag) {
  auto it = g_browsers.find(tag);
  if (it == g_browsers.end() || !it->second) {
    return 0.0;
  }
  return it->second->GetHost()->GetZoomLevel();
}

void ioncore_cef_set_audio_muted(uint64_t tag, int mute) {
  auto it = g_browsers.find(tag);
  if (it == g_browsers.end() || !it->second) {
    return;
  }
  it->second->GetHost()->SetAudioMuted(mute != 0);
}

void ioncore_cef_print_pdf(uint64_t tag, const char* path) {
  auto it = g_browsers.find(tag);
  if (it == g_browsers.end() || !it->second || !path || !*path) {
    if (g_callbacks && g_callbacks->on_pdf_result) {
      g_callbacks->on_pdf_result(tag, 0);
    }
    return;
  }
  CefPdfPrintSettings settings;
  settings.print_background = 1;
  it->second->GetHost()->PrintToPDF(path, settings,
                                    new ShellPdfCallback(tag));
}

void ClearSiteOnIoThread(CefRefPtr<CefRequestContext> context,
                         const std::string& url, uint64_t tag);

class ClearSiteTask : public CefTask {
 public:
  ClearSiteTask(CefRefPtr<CefRequestContext> context, std::string url,
                uint64_t tag)
      : context_(context), url_(std::move(url)), tag_(tag) {}

  void Execute() override {
    ClearSiteOnIoThread(context_, url_, tag_);
  }

 private:
  CefRefPtr<CefRequestContext> context_;
  std::string url_;
  const uint64_t tag_;
  IMPLEMENT_REFCOUNTING(ClearSiteTask);
};

void ClearSiteOnIoThread(CefRefPtr<CefRequestContext> context,
                         const std::string& url, uint64_t tag) {
  CefRefPtr<CefCookieManager> manager = context->GetCookieManager(nullptr);
  if (!manager) {
    if (g_callbacks && g_callbacks->on_site_cleared) {
      g_callbacks->on_site_cleared(tag, 0);
    }
    return;
  }
  if (!manager->DeleteCookies(url, "", new ShellDeleteCookiesCallback(tag))) {
    if (g_callbacks && g_callbacks->on_site_cleared) {
      g_callbacks->on_site_cleared(tag, 0);
    }
  }
  manager->FlushStore(nullptr);
}

void ioncore_cef_clear_site(uint64_t tag, const char* url) {
  auto it = g_browsers.find(tag);
  if (it == g_browsers.end() || !it->second || !url || !*url) {
    if (g_callbacks && g_callbacks->on_site_cleared) {
      g_callbacks->on_site_cleared(tag, 0);
    }
    return;
  }
  auto context = it->second->GetHost()->GetRequestContext();
  std::string value = url;
  CefPostTask(TID_IO, new ClearSiteTask(context, value, tag));
}

void ioncore_cef_request_text(uint64_t tag) {
  auto it = g_browsers.find(tag);
  if (it == g_browsers.end() || !it->second) {
    if (g_callbacks && g_callbacks->on_page_text) {
      g_callbacks->on_page_text(tag, "");
    }
    return;
  }
  CefRefPtr<CefFrame> frame = it->second->GetMainFrame();
  if (!frame) {
    if (g_callbacks && g_callbacks->on_page_text) {
      g_callbacks->on_page_text(tag, "");
    }
    return;
  }
  frame->GetText(new ShellTextVisitor(tag));
}

int ioncore_cef_permission_respond(uint64_t tag, uint64_t prompt_id,
                                   int accept) {
  auto it = g_permissions.find({tag, prompt_id});
  if (it == g_permissions.end()) {
    return 0;
  }
  PermissionEntry entry = it->second;
  g_permissions.erase(it);
  if (entry.media) {
    if (entry.media_callback) {
      if (accept != 0) {
        entry.media_callback->Continue(entry.permissions);
      } else {
        entry.media_callback->Cancel();
      }
    }
  } else if (entry.prompt_callback) {
    entry.prompt_callback->Continue(accept != 0
                                        ? CEF_PERMISSION_RESULT_ACCEPT
                                        : CEF_PERMISSION_RESULT_DENY);
  }
  return 1;
}

int ioncore_cef_js_dialog_respond(uint64_t tag, uint64_t dialog_id,
                                  int accept, const char* text) {
  auto it = g_js_dialogs.find({tag, dialog_id});
  if (it == g_js_dialogs.end()) {
    return 0;
  }
  CefRefPtr<CefJSDialogCallback> callback = it->second;
  g_js_dialogs.erase(it);
  if (!callback) {
    return 0;
  }
  callback->Continue(accept != 0, CefString(text ? text : ""));
  return 1;
}

}  // extern "C"
