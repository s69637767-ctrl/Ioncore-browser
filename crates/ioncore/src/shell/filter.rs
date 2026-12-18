//! Request-level tracker/ads domain filter. A compact in-memory suffix set is
//! consulted from the CEF IO thread through the FFI callback; per-site
//! exceptions live in SQLite and are mirrored into a process-global allow set
//! whenever the shell loads or toggles them.

use std::collections::{HashMap, HashSet};
use std::sync::{OnceLock, RwLock};

/// Known advertising and tracking domains. Matched as exact host or
/// any-subdomain suffix (host == entry or host.ends_with(".entry")).
const BLOCKED_SUFFIXES: &[&str] = &[
    "2mdn.net",
    "adcolony.com",
    "adnxs.com",
    "adroll.com",
    "adsrvr.org",
    "adsystem.com",
    "adtaily.com",
    "advertising.com",
    "adzerk.net",
    "amplitude.com",
    "appsflyer.com",
    "bidswitch.net",
    "branch.io",
    "criteo.com",
    "criteo.net",
    "crwdcntrl.net",
    "doubleclick.net",
    "demandbase.com",
    "demdex.net",
    "dotomi.com",
    "everesttech.net",
    "facebook.net",
    "fastly-insights.com",
    "flashtalking.com",
    "getinsights.io",
    "google-analytics.com",
    "googleadservices.com",
    "googlesyndication.com",
    "googletagmanager.com",
    "gov.trackmyip.com",
    "heapanalytics.com",
    "hotjar.com",
    "hubspot.net",
    "improvedigital.com",
    "inmobi.com",
    "insightexpressai.com",
    "js-agent.newrelic.com",
    "krxd.net",
    "liftlab.com",
    "lnkr.us",
    "matomo.cloud",
    "mediavine.com",
    "mixpanel.com",
    "moatads.com",
    "movidone.com",
    "nr-data.net",
    "omtrdc.net",
    "openx.net",
    "outbrain.com",
    "pixfuture.net",
    "pubmatic.com",
    "quantserve.com",
    "quora.com",
    "rayjump.com",
    "revcontent.com",
    "rubiconproject.com",
    "scorecardresearch.com",
    "segment.com",
    "segment.io",
    "sentry-cdn.com",
    "sharethrough.com",
    "smartadserver.com",
    "speedcurve.com",
    "spotxchange.com",
    "taboola.com",
    "teads.tv",
    "tidal-tv.net",
    "touchclarity.com",
    "track.adform.net",
    "trustx.org",
    "twitterads.com",
    "unit-skins.tv",
    "vidoomy.com",
    "yieldmo.com",
    "zedo.com",
];

/// Hosts that never participate in filtering.
fn is_filter_exempt(host: &str) -> bool {
    host.is_empty()
        || host.parse::<std::net::IpAddr>().is_ok()
        || host == "localhost"
        || host.ends_with(".localhost")
        || host == "localhost.localdomain"
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Verdict {
    pub blocked: bool,
}

/// Suffix lookup index: exact hosts and suffix anchors keyed by their
/// last label, so a lookup walks at most `labels(host)` hash probes.
struct SuffixIndex {
    by_last_label: HashMap<&'static str, Vec<&'static str>>,
}

impl SuffixIndex {
    fn build(entries: &'static [&'static str]) -> Self {
        let mut by_last_label: HashMap<&'static str, Vec<&'static str>> = HashMap::new();
        for entry in entries {
            let last = entry.rsplit('.').next().unwrap_or(entry);
            by_last_label.entry(last).or_default().push(entry);
        }
        Self { by_last_label }
    }

    fn matches(&self, host: &str) -> bool {
        let host = host.trim_end_matches('.');
        let host = host.rsplit('@').next().unwrap_or(host);
        let labels = host.split('.').collect::<Vec<_>>();
        for start in 0..labels.len() {
            let candidate = labels[start..].join(".");
            let anchor = labels[labels.len() - 1];
            if let Some(entries) = self.by_last_label.get(anchor)
                && entries.iter().any(|entry| *entry == candidate)
            {
                return true;
            }
        }
        false
    }
}

fn index() -> &'static SuffixIndex {
    static INDEX: OnceLock<SuffixIndex> = OnceLock::new();
    INDEX.get_or_init(|| SuffixIndex::build(BLOCKED_SUFFIXES))
}

/// Process-global per-site exceptions; written by the shell on the UI thread,
/// read on the CEF IO thread.
pub fn allow_set() -> &'static RwLock<HashSet<String>> {
    static ALLOW: OnceLock<RwLock<HashSet<String>>> = OnceLock::new();
    ALLOW.get_or_init(|| RwLock::new(HashSet::new()))
}

/// Replaces the process-global exception set (used after loading from SQLite).
pub fn replace_allow(entries: Vec<String>) {
    if let Ok(mut allow) = allow_set().write() {
        *allow = entries.into_iter().collect();
    }
}

/// Decision for a request host. Exceptions always win; private names, IPs and
/// localhost are exempt.
pub fn decide(host: &str) -> Verdict {
    if is_filter_exempt(host) {
        return Verdict { blocked: false };
    }
    let normalized = host
        .trim()
        .to_ascii_lowercase()
        .trim_end_matches('.')
        .to_owned();
    if allow_set().read().is_ok_and(|allow| {
        let labels = normalized.split('.').collect::<Vec<_>>();
        (0..labels.len()).any(|start| {
            let candidate = labels[start..].join(".");
            allow.contains(&candidate)
        })
    }) {
        return Verdict { blocked: false };
    }
    Verdict {
        blocked: index().matches(&normalized),
    }
}

pub fn blocked_rule_count() -> usize {
    BLOCKED_SUFFIXES.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, MutexGuard, OnceLock};

    /// The decision path reads one process-global allow set; tests that touch
    /// it hold this lock so parallel assertions stay deterministic.
    fn test_lock() -> MutexGuard<'static, ()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[test]
    fn suffix_match_covers_subdomains_only() {
        let _guard = test_lock();
        replace_allow(Vec::new());
        assert!(decide("ad.doubleclick.net").blocked);
        assert!(decide("stats.g.doubleclick.net").blocked);
        assert!(decide("doubleclick.net").blocked);
        assert!(!decide("example.com").blocked);
    }

    #[test]
    fn exempt_hosts_fail_open_and_trailing_dot_still_matches() {
        let _guard = test_lock();
        replace_allow(Vec::new());
        assert!(!decide("localhost").blocked);
        assert!(!decide("127.0.0.1").blocked);
        assert!(!decide("").blocked);
        // A trailing dot does not evade the suffix set.
        assert!(decide("doubleclick.net.").blocked);
    }

    #[test]
    fn allow_list_overrides_blocklist() {
        let _guard = test_lock();
        replace_allow(vec!["doubleclick.net".into()]);
        assert!(!decide("ad.doubleclick.net").blocked);
        assert!(decide("adnxs.com").blocked);
        replace_allow(Vec::new());
        assert!(decide("ad.doubleclick.net").blocked);
    }

    #[test]
    fn decision_is_case_insensitive_and_stable() {
        let _guard = test_lock();
        replace_allow(Vec::new());
        assert!(decide("AD.DoubleClick.NET").blocked);
        assert!(blocked_rule_count() > 32);
    }
}
