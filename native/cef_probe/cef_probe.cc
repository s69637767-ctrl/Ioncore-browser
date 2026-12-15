#include <dirent.h>
#include <unistd.h>

#include <chrono>
#include <cstddef>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>

#include "include/base/cef_logging.h"
#include "include/base/cef_macros.h"
#include "include/cef_task.h"
#include "include/cef_app.h"
#include "include/cef_browser.h"
#include "include/cef_client.h"
#include "include/cef_render_handler.h"

static_assert(sizeof(cef_accelerated_paint_info_t) == 352);
static_assert(offsetof(cef_accelerated_paint_info_t, lease_token) == 272);
static_assert(offsetof(cef_accelerated_paint_info_t, readiness_fence_fd) == 280);
static_assert(offsetof(cef_accelerated_paint_info_t, release_lease) == 336);
static_assert(offsetof(cef_accelerated_paint_info_t, confirm_lease_teardown) ==
              344);
static_assert(CEF_LEASE_ABANDONED == 0 && CEF_LEASE_GPU_COMPLETE == 1 &&
              CEF_LEASE_UNUSED == 2);
static_assert(CEF_COLOR_TYPE_RGBA_8888 == 0 && CEF_COLOR_TYPE_BGRA_8888 == 1);

extern "C" {
struct ioncore_probe;

struct ioncore_probe_counters {
  uint64_t paints;
  uint64_t completed;
  uint64_t unused;
  uint64_t quarantined;
  uint64_t imported;
  uint64_t outstanding;
  uint64_t teardown_proofs;
  uint32_t producer_quarantined;
  uint32_t ready;
  uint32_t stopped;
};
static_assert(sizeof(ioncore_probe_counters) == 72);

ioncore_probe* ioncore_probe_create();
int ioncore_probe_paint(ioncore_probe* probe,
                        const cef_accelerated_paint_info_t* info);
int ioncore_probe_tick(ioncore_probe* probe);
size_t ioncore_probe_stats(const ioncore_probe* probe,
                           ioncore_probe_counters* out);
int ioncore_probe_disconnect(ioncore_probe* probe);
int ioncore_probe_stop(ioncore_probe* probe);
void ioncore_probe_destroy(ioncore_probe* probe);
}

namespace {

constexpr int kWidth = 640;
constexpr int kHeight = 480;
constexpr int kBrowserWarmupMs = 10000;
constexpr uint64_t kWarmupFrames = 8;
constexpr uint64_t kSoakFrames = 60;
constexpr int kTimeoutSeconds = 120;
constexpr long kMaxRssGrowthKb = 16 * 1024;

long ReadRssKb() {
  std::FILE* file = std::fopen("/proc/self/statm", "r");
  if (!file) {
    return -1;
  }
  long pages = 0;
  long resident = 0;
  if (std::fscanf(file, "%ld %ld", &pages, &resident) != 2) {
    resident = -1;
  }
  std::fclose(file);
  return resident > 0 ? resident * (sysconf(_SC_PAGESIZE) / 1024) : -1;
}

int CountFds() {
  DIR* dir = opendir("/proc/self/fd");
  if (!dir) {
    return -1;
  }
  int count = 0;
  while (dirent* entry = readdir(dir)) {
    if (entry->d_name[0] != '.' && std::atoi(entry->d_name) != dirfd(dir)) {
      ++count;
    }
  }
  closedir(dir);
  return count;
}

[[noreturn]] void Fail(const char* message) {
  std::fprintf(stderr, "cef_lease_probe: FAIL %s\n", message);
  std::fflush(stderr);
  std::_Exit(70);
}

class ProbeHost;

class TickTask : public CefTask {
 public:
  explicit TickTask(ProbeHost* host) : host_(host) {}
  void Execute() override;

 private:
  ProbeHost* const host_;

  IMPLEMENT_REFCOUNTING(TickTask);
};

class ProbeHost {
 public:
  ProbeHost() = default;

  ioncore_probe* probe() const { return probe_; }
  bool SetProbe(ioncore_probe* probe) {
    probe_ = probe;
    return probe_ != nullptr;
  }

  void Attach(CefRefPtr<CefBrowser> browser) {
    browser_ = browser;
    started_ = std::chrono::steady_clock::now();
    CefPostDelayedTask(TID_UI, new TickTask(this), 20);
  }

  void Closed() {
    closed_ = true;
    browser_ = nullptr;
    CefQuitMessageLoop();
  }

  void Tick() {
    if (closed_) {
      return;
    }
    if (warmed_up_ && ioncore_probe_tick(probe_) < 0) {
      Fail("Rust consumer rejected the frame");
    }
    const ioncore_probe_counters stats = Snapshot();
    const auto now = std::chrono::steady_clock::now();
    if (!warmed_up_ && stats.paints != 0) {
      warmed_up_ = true;
      CefPostDelayedTask(TID_UI, new TickTask(this), kBrowserWarmupMs);
      return;
    }
    if (stats.stopped) {
      Finish();
      return;
    }
    if (stats.ready) {
      if (stats.completed < 3 || stats.outstanding != 2 || completed_at_disconnect_) {
        Fail("expected two simultaneous submitted frames");
      }
      completed_at_disconnect_ = stats.completed;
      if (ioncore_probe_disconnect(probe_) < 0) {
        Fail("consumer disconnect did not retain the frame pair");
      }
      std::fprintf(stderr,
                   "cef_lease_probe: disconnect after %llu completed, "
                   "pair held=%llu\n",
                   static_cast<unsigned long long>(stats.completed),
                   static_cast<unsigned long long>(stats.outstanding));
    } else if (stats.teardown_proofs == 2 && stats.outstanding == 0 &&
               stats.completed >= completed_at_disconnect_ + kWarmupFrames &&
               stats.completed != last_sample_) {
      last_sample_ = stats.completed;
      const auto frames = stats.completed - completed_at_disconnect_ - kWarmupFrames;
      const auto rss = ReadRssKb();
      const auto fds = CountFds();
      if (rss <= 0 || fds < 0 || stats.producer_quarantined != 0) {
        Fail("invalid resource sample or producer quarantine");
      }
      if (frames == 0) {
        rss_baseline_ = rss;
        fd_baseline_ = fds;
      }
      std::fprintf(stderr, "cef_lease_probe: soak=%llu fds=%d rss_kib=%ld\n",
                   static_cast<unsigned long long>(frames), fds, rss);
      if (rss > rss_baseline_ + kMaxRssGrowthKb) {
        Fail("RSS grew by more than 16 MiB during soak");
      }
      if (frames == kSoakFrames) {
        if (fds > fd_baseline_) {
          Fail("FD count grew during soak");
        }
        if (ioncore_probe_stop(probe_) < 0) {
          Fail("probe still has in-flight copies");
        }
      }
    }
    const auto elapsed = std::chrono::duration_cast<std::chrono::seconds>(
                             now - started_)
                             .count();
    if (elapsed > kTimeoutSeconds) {
      std::fprintf(stderr,
                   "cef_lease_probe: timeout paints=%llu completed=%llu "
                   "imported=%llu\n",
                   static_cast<unsigned long long>(stats.paints),
                   static_cast<unsigned long long>(stats.completed),
                   static_cast<unsigned long long>(stats.imported));
      Fail("frame deadline elapsed");
    }
    CefPostDelayedTask(TID_UI, new TickTask(this), 5);
  }

  ioncore_probe_counters Snapshot() const {
    ioncore_probe_counters stats{};
    if (ioncore_probe_stats(probe_, &stats) != sizeof(stats)) {
      Fail("counter ABI mismatch");
    }
    return stats;
  }

  void Finish() {
    if (finished_) {
      return;
    }
    finished_ = true;
    if (browser_) {
      browser_->GetHost()->CloseBrowser(true);
    }
  }

  bool finished() const { return finished_; }
  void DestroyProbe() {
    ioncore_probe_destroy(probe_);
    probe_ = nullptr;
  }

 private:
  ioncore_probe* probe_ = nullptr;
  CefRefPtr<CefBrowser> browser_;
  bool warmed_up_ = false;
  bool closed_ = false;
  bool finished_ = false;
  uint64_t completed_at_disconnect_ = 0;
  uint64_t last_sample_ = 0;
  int fd_baseline_ = -1;
  long rss_baseline_ = -1;
  std::chrono::steady_clock::time_point started_{};

  DISALLOW_COPY_AND_ASSIGN(ProbeHost);
};

void TickTask::Execute() {
  host_->Tick();
}

}  // namespace

class ProbeApp : public CefApp {
 public:
  void OnBeforeCommandLineProcessing(
      const CefString& process_type,
      CefRefPtr<CefCommandLine> command_line) override {
    if (!process_type.empty()) {
      return;
    }
    command_line->AppendSwitch("ioncore-osr-leases");
    command_line->AppendSwitchWithValue("ozone-platform", "x11");
    command_line->AppendSwitchWithValue("host-resolver-rules", "MAP * ~NOTFOUND");
    command_line->AppendSwitch("disable-background-networking");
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

 private:
  IMPLEMENT_REFCOUNTING(ProbeApp);
};

class ProbeRenderHandler : public CefRenderHandler {
 public:
  explicit ProbeRenderHandler(ProbeHost* host) : host_(host) {}

  void GetViewRect(CefRefPtr<CefBrowser> browser, CefRect& rect) override {
    rect = CefRect(0, 0, kWidth, kHeight);
  }

  void OnAcceleratedPaint(CefRefPtr<CefBrowser> browser,
                          PaintElementType type,
                          const RectList& dirtyRects,
                          const CefAcceleratedPaintInfo& info) override {
    const auto* raw = static_cast<const cef_accelerated_paint_info_t*>(&info);
    if (type != PET_VIEW || raw->size != sizeof(cef_accelerated_paint_info_t) ||
        raw->lease_token == 0 || raw->readiness_fence_fd < 0 ||
        raw->release_lease == nullptr || raw->confirm_lease_teardown == nullptr) {
      Fail("accelerated paint missing lease contract");
    }
    if (ioncore_probe_paint(host_->probe(), raw) < 0) {
      Fail("consumer rejected accelerated paint");
    }
  }

  void OnPaint(CefRefPtr<CefBrowser> browser,
               PaintElementType type,
               const RectList& dirtyRects,
               const void* buffer,
               int width,
               int height) override {
    Fail("software OnPaint");
  }

 private:
  ProbeHost* const host_;

  IMPLEMENT_REFCOUNTING(ProbeRenderHandler);
};

class ProbeLifeSpanHandler : public CefLifeSpanHandler {
 public:
  explicit ProbeLifeSpanHandler(ProbeHost* host) : host_(host) {}

  void OnAfterCreated(CefRefPtr<CefBrowser> browser) override {
    host_->Attach(browser);
  }

  void OnBeforeClose(CefRefPtr<CefBrowser> browser) override {
    host_->Closed();
  }

 private:
  ProbeHost* const host_;

  IMPLEMENT_REFCOUNTING(ProbeLifeSpanHandler);
};

class ProbeClient : public CefClient {
 public:
  explicit ProbeClient(ProbeHost* host)
      : render_(new ProbeRenderHandler(host)),
        life_(new ProbeLifeSpanHandler(host)) {}

  CefRefPtr<CefRenderHandler> GetRenderHandler() override { return render_; }
  CefRefPtr<CefLifeSpanHandler> GetLifeSpanHandler() override { return life_; }

 private:
  CefRefPtr<ProbeRenderHandler> render_;
  CefRefPtr<ProbeLifeSpanHandler> life_;

  IMPLEMENT_REFCOUNTING(ProbeClient);
};

int main(int argc, char** argv) {
  const char* log_dir = std::getenv("IONCORE_PROBE_LOG_DIR");
  if (!log_dir) {
    Fail("missing probe output directory");
  }
  const char* role = "browser";
  for (int i = 1; i < argc; ++i) {
    if (std::strncmp(argv[i], "--type=", 7) == 0) {
      role = std::strcmp(argv[i] + 7, "gpu-process") == 0 ? "gpu" : "child";
      break;
    }
  }
  const auto log = std::string(log_dir) + "/" + role + "-" +
                   std::to_string(getpid()) + ".log";
  if (!std::freopen(log.c_str(), "a", stdout) ||
      std::setvbuf(stdout, nullptr, _IONBF, 0) != 0) {
    Fail("cannot capture Vulkan validation output");
  }
  CefMainArgs main_args(argc, argv);
  CefRefPtr<ProbeApp> app(new ProbeApp());

  const int subprocess_exit = CefExecuteProcess(main_args, app, nullptr);
  if (subprocess_exit >= 0) {
    return subprocess_exit;
  }

  const int fds_before = CountFds();
  const long rss_before = ReadRssKb();

  char self[4096] = {};
  if (!realpath(argv[0], self)) {
    Fail("realpath(argv[0])");
  }

  CefSettings settings;
  settings.no_sandbox = 1;
  settings.windowless_rendering_enabled = 1;
  settings.external_message_pump = 0;
  settings.log_severity = LOGSEVERITY_WARNING;
  CefString(&settings.browser_subprocess_path).FromString(self);
  CefString(&settings.root_cache_path)
      .FromString(std::string(log_dir) + "/cache");
  CefString(&settings.log_file).FromString(std::string(log_dir) + "/cef.log");
  CefString(&settings.locale).FromString("en-US");

  if (!CefInitialize(main_args, settings, app, nullptr)) {
    Fail("CefInitialize");
  }

  ProbeHost host;
  if (!host.SetProbe(ioncore_probe_create())) {
    Fail("ioncore_probe_create (no hardware Vulkan device)");
  }

  CefWindowInfo window_info;
  window_info.SetAsWindowless(0);
  window_info.windowless_rendering_enabled = 1;
  window_info.shared_texture_enabled = 1;
  window_info.bounds = CefRect(0, 0, kWidth, kHeight);

  CefBrowserSettings browser_settings;
  browser_settings.windowless_frame_rate = 30;
  CefRefPtr<ProbeClient> client(new ProbeClient(&host));
  const char* page =
      "data:text/html,<body style='margin:0'><div id=a style='position:fixed;inset:0'></div><script>let n=0;function draw(){"
      "n=(n+1)&255;a.style.background='rgb('+n+',60,90)';"
      "requestAnimationFrame(draw)}draw()</script>";
  if (!CefBrowserHost::CreateBrowser(window_info, client, page,
                                     browser_settings, nullptr, nullptr)) {
    Fail("CreateBrowser");
  }

  CefRunMessageLoop();

  const ioncore_probe_counters stats = host.Snapshot();
  host.DestroyProbe();
  client = nullptr;
  app = nullptr;
  CefShutdown();
  const int fds_after = CountFds();
  const long rss_after = ReadRssKb();

  std::printf(
      "cef_lease_probe: paints=%llu imported=%llu completed=%llu "
      "unused=%llu quarantined=%llu teardown=%llu outstanding=%llu "
      "producer_quarantined=%u fds=%d->%d rss=%ld->%ld\n",
      static_cast<unsigned long long>(stats.paints),
      static_cast<unsigned long long>(stats.imported),
      static_cast<unsigned long long>(stats.completed),
      static_cast<unsigned long long>(stats.unused),
      static_cast<unsigned long long>(stats.quarantined),
      static_cast<unsigned long long>(stats.teardown_proofs),
      static_cast<unsigned long long>(stats.outstanding),
      stats.producer_quarantined, fds_before,
      fds_after, rss_before, rss_after);

  const bool ok = host.finished() && stats.stopped &&
                  stats.completed >= 3 + kWarmupFrames + kSoakFrames &&
                  stats.imported == stats.completed + 2 &&
                  stats.quarantined == 2 && stats.teardown_proofs == 2 &&
                  stats.paints == stats.imported + stats.unused &&
                  stats.outstanding == 0 && stats.producer_quarantined == 0;

  if (!ok) {
    Fail("acceptance criteria not met");
  }
  std::printf("cef_lease_probe: PASS\n");
  return 0;
}
