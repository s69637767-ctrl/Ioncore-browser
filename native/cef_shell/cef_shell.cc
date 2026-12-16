#include "cef_shell.h"

#include <dirent.h>
#include <sys/stat.h>
#include <unistd.h>

#include <atomic>
#include <map>
#include <string>
#include <thread>

#include "include/cef_app.h"
#include "include/cef_browser.h"
#include "include/cef_client.h"
#include "include/cef_callback.h"
#include "include/cef_cookie.h"
#include "include/cef_display_handler.h"
#include "include/cef_download_handler.h"
#include "include/cef_life_span_handler.h"
#include "include/cef_load_handler.h"
#include "include/cef_render_handler.h"
#include "include/cef_request_context.h"
#include "include/internal/cef_types.h"

namespace {

struct View {
  int width = 0;
  int height = 0;
  float scale = 1.0f;
};

const ioncore_cef_callbacks* g_callbacks = nullptr;
std::map<uint64_t, CefRefPtr<CefBrowser>> g_browsers;
std::map<uint64_t, View> g_views;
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
    if (g_callbacks && g_callbacks->on_software_paint) {
      g_callbacks->on_software_paint(tag_);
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
    g_browsers.erase(tag_);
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

 private:
  const uint64_t tag_;
  IMPLEMENT_REFCOUNTING(ShellDisplayHandler);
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
    (void)callback;
    if (!download_item || !download_item->IsValid()) {
      return;
    }
    if (!g_callbacks || !g_callbacks->on_download_update) {
      return;
    }
    int state = 0;
    if (download_item->IsComplete()) {
      state = 1;
    } else if (download_item->IsCanceled() || download_item->IsInterrupted()) {
      state = 2;
    }
    const int64_t raw_total = download_item->GetTotalBytes();
    const int64_t raw_received = download_item->GetReceivedBytes();
    const uint64_t total = raw_total > 0 ? static_cast<uint64_t>(raw_total) : 0;
    const uint64_t received =
        raw_received > 0 ? static_cast<uint64_t>(raw_received) : 0;
    const std::string path = download_item->GetFullPath().ToString();
    g_callbacks->on_download_update(tag_, download_item->GetId(), state, total,
                                    received, path.c_str());
  }

 private:
  const uint64_t tag_;
  IMPLEMENT_REFCOUNTING(ShellDownloadHandler);
};

class ShellClient : public CefClient {
 public:
  explicit ShellClient(uint64_t tag)
      : render_(new ShellRenderHandler(tag)),
        life_(new ShellLifeSpanHandler(tag)),
        load_(new ShellLoadHandler(tag)),
        display_(new ShellDisplayHandler(tag)),
        download_(new ShellDownloadHandler(tag)) {}

  CefRefPtr<CefRenderHandler> GetRenderHandler() override { return render_; }
  CefRefPtr<CefLifeSpanHandler> GetLifeSpanHandler() override { return life_; }
  CefRefPtr<CefLoadHandler> GetLoadHandler() override { return load_; }
  CefRefPtr<CefDisplayHandler> GetDisplayHandler() override { return display_; }
  CefRefPtr<CefDownloadHandler> GetDownloadHandler() override { return download_; }

 private:
  CefRefPtr<ShellRenderHandler> render_;
  CefRefPtr<ShellLifeSpanHandler> life_;
  CefRefPtr<ShellLoadHandler> load_;
  CefRefPtr<ShellDisplayHandler> display_;
  CefRefPtr<ShellDownloadHandler> download_;
  IMPLEMENT_REFCOUNTING(ShellClient);
};

class ShellApp : public CefApp, public CefBrowserProcessHandler {
 public:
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
    command_line->AppendSwitchWithValue("use-vulkan", "native");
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

  void OnScheduleMessagePumpWork(int64_t delay_ms) override {
    if (g_callbacks && g_callbacks->schedule_pump) {
      g_callbacks->schedule_pump(delay_ms);
    }
  }

 private:
  IMPLEMENT_REFCOUNTING(ShellApp);
};

CefRefPtr<ShellApp>& AppInstance() {
  static CefRefPtr<ShellApp> app;
  return app;
}

}  // namespace

extern "C" {

int ioncore_cef_execute_process(int argc, char** argv) {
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
  CefMainArgs main_args(argc, argv);
  CefSettings settings;
  settings.no_sandbox = 1;
  settings.windowless_rendering_enabled = 1;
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
  g_browsers.clear();
  g_views.clear();
  g_download_dir.clear();
  g_cache_path.clear();
  g_clear_pending = false;
  g_purge_done.store(false);
  CefShutdown();
  AppInstance() = nullptr;
  g_callbacks = nullptr;
}

int ioncore_cef_create_browser(uint64_t tag, int width, int height, float scale,
                               const char* url) {
  if (!g_callbacks || url == nullptr || g_browsers.count(tag)) {
    return 0;
  }
  g_views[tag] = View{width, height, scale > 0.0f ? scale : 1.0f};
  CefWindowInfo window_info;
  window_info.SetAsWindowless(0);
  window_info.windowless_rendering_enabled = 1;
  window_info.shared_texture_enabled = 1;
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
  const bool had = g_views.count(tag) != 0;
  g_views[tag] = View{width, height, scale > 0.0f ? scale : 1.0f};
  if (had) {
    if (CefRefPtr<CefBrowserHost> host = HostFor(tag)) {
      host->NotifyMoveOrResizeStarted();
      host->WasResized();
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

}  // extern "C"
