#include "cef_shell.h"

#include <map>
#include <string>

#include "include/cef_app.h"
#include "include/cef_browser.h"
#include "include/cef_client.h"
#include "include/cef_display_handler.h"
#include "include/cef_life_span_handler.h"
#include "include/cef_load_handler.h"
#include "include/cef_render_handler.h"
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
    // Stage 4 has no popup windows; keep the current page.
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

class ShellClient : public CefClient {
 public:
  explicit ShellClient(uint64_t tag)
      : render_(new ShellRenderHandler(tag)),
        life_(new ShellLifeSpanHandler(tag)),
        load_(new ShellLoadHandler(tag)),
        display_(new ShellDisplayHandler(tag)) {}

  CefRefPtr<CefRenderHandler> GetRenderHandler() override { return render_; }
  CefRefPtr<CefLifeSpanHandler> GetLifeSpanHandler() override { return life_; }
  CefRefPtr<CefLoadHandler> GetLoadHandler() override { return load_; }
  CefRefPtr<CefDisplayHandler> GetDisplayHandler() override { return display_; }

 private:
  CefRefPtr<ShellRenderHandler> render_;
  CefRefPtr<ShellLifeSpanHandler> life_;
  CefRefPtr<ShellLoadHandler> load_;
  CefRefPtr<ShellDisplayHandler> display_;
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
}

void ioncore_cef_shutdown(void) {
  g_browsers.clear();
  g_views.clear();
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
