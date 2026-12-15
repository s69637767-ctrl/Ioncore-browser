#include <atomic>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <vector>

#include "include/cef_app.h"
#include "include/cef_request_context.h"
#include "net/dns/ioncore_doh.h"

static_assert(sizeof(IoncoreDnsQuery) == 799);
extern "C" uint32_t ioncore_doh_lookup_v1(IoncoreDnsQuery* query);

namespace {

std::atomic<unsigned> lookups{0};
std::atomic<unsigned> local_lookups{0};
bool live = false;

uint32_t Lookup(IoncoreDnsQuery* query) {
  const auto* name = reinterpret_cast<const char*>(query->hostname);
  if (std::strcmp(name, "printer.local") == 0) {
    ++local_lookups;
  }
  if (std::strcmp(name, "example.com") != 0) {
    return 0;
  }
  ++lookups;
  return live ? ioncore_doh_lookup_v1(query) : 0;
}

class Probe : public CefApp,
              public CefBrowserProcessHandler,
              public CefResolveCallback {
 public:
  CefRefPtr<CefBrowserProcessHandler> GetBrowserProcessHandler() override {
    return this;
  }

  void OnBeforeCommandLineProcessing(
      const CefString& process_type,
      CefRefPtr<CefCommandLine> args) override {
    if (process_type.empty()) {
      args->AppendSwitch("disable-background-networking");
      args->AppendSwitch("no-proxy-server");
      args->AppendSwitchWithValue("ozone-platform", "x11");
      args->AppendSwitchWithValue("enable-features", "NetworkServiceInProcess2");
      args->AppendSwitchWithValue("disable-features", "UsePersistentCacheForCodeCache");
    }
  }

  void OnContextInitialized() override {
    if (CefCommandLine::GetGlobalCommandLine()->HasSwitch("no-sandbox")) {
      std::fputs("cef_doh_probe: sandbox disabled\n", stderr);
      CefQuitMessageLoop();
      return;
    }
    CefRequestContext::GetGlobalContext()->ResolveHost("https://printer.local", this);
  }

  void OnResolveCompleted(cef_errorcode_t result,
                          const std::vector<CefString>& ips) override {
    const bool denied = result == ERR_NAME_NOT_RESOLVED && ips.empty();
    if (!checked_local_ && denied && local_lookups == 0) {
      checked_local_ = true;
      CefRequestContext::GetGlobalContext()->ResolveHost("https://example.com", this);
      return;
    }
    passed_ = checked_local_ && local_lookups == 0 && lookups == 1 &&
              (live ? result == ERR_NONE && !ips.empty() : denied);
    std::fprintf(stderr, "cef_doh_probe: live=%d local=%u lookups=%u result=%d ips=%zu\n",
                 live, local_lookups.load(), lookups.load(), result, ips.size());
    CefQuitMessageLoop();
  }

  bool passed() const { return passed_; }

 private:
  bool checked_local_ = false;
  bool passed_ = false;
  IMPLEMENT_REFCOUNTING(Probe);
};

}

int main(int argc, char** argv) {
  const char* root = std::getenv("IONCORE_DOH_PROBE_DIR");
  if (!root || ioncore_install_doh_v1(nullptr) || !ioncore_install_doh_v1(&Lookup) ||
      ioncore_install_doh_v1(&Lookup)) {
    return 2;
  }
  live = argc == 2 && std::strcmp(argv[1], "--live") == 0;
  CefMainArgs args(argc, argv);
  CefRefPtr<Probe> probe(new Probe());
  const int child = CefExecuteProcess(args, probe, nullptr);
  if (child >= 0) {
    return child;
  }
  CefSettings settings;
  settings.no_sandbox = 0;
  settings.command_line_args_disabled = 1;
  settings.windowless_rendering_enabled = 1;
  CefString(&settings.root_cache_path) = std::string(root) + "/cache";
  CefString(&settings.log_file) = std::string(root) + "/cef.log";
  CefString(&settings.locale) = "en-US";
  if (!CefInitialize(args, settings, probe, nullptr)) {
    return 3;
  }
  CefRunMessageLoop();
  const bool passed = probe->passed();
  probe = nullptr;
  CefShutdown();
  if (!passed) {
    return 1;
  }
  std::puts("cef_doh_probe: PASS");
  return 0;
}
