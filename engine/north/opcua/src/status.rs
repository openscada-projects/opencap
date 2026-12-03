//! What the running OPC UA server reports about itself: the numbers behind `GET /api/v1/opcua-server/status`, the
//! `_System._North.opcua_server.*` system tags and `/metrics` (`opcua_sessions`, `opcua_subscriptions`,
//! `opcua_monitored_items`, `opcua_refused_total{reason}`, `opcua_auth_failures_total`). The handle is made before
//! the server starts and outlives it: a server that could not start is still described, with its error.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, LazyLock, Mutex};

use prometheus::{IntCounter, IntCounterVec, IntGauge, Opts};
use serde_json::{json, Value as Json};

use opencap_core::config::OpcUaServerCfg;
use opencap_core::metrics::METRICS;

struct Gauges {
    sessions: IntGauge,
    subscriptions: IntGauge,
    items: IntGauge,
    refused: IntCounterVec,
    auth_failures: IntCounter,
}

static G: LazyLock<Gauges> = LazyLock::new(|| {
    let gauge = |name: &str, help: &str| {
        let g = IntGauge::new(name, help).expect("metric");
        METRICS.registry.register(Box::new(g.clone())).expect("register");
        g
    };
    let refused = IntCounterVec::new(
        Opts::new("opcua_refused_total", "OPC UA requests refused because a configured limit was reached, by reason"),
        &["reason"],
    )
    .expect("metric");
    METRICS.registry.register(Box::new(refused.clone())).expect("register");
    let auth_failures =
        IntCounter::new("opcua_auth_failures_total", "OPC UA user logins refused (wrong or unknown user, anonymous)")
            .expect("metric");
    METRICS.registry.register(Box::new(auth_failures.clone())).expect("register");
    Gauges {
        sessions: gauge("opcua_sessions", "OPC UA client sessions open"),
        subscriptions: gauge("opcua_subscriptions", "OPC UA subscriptions open"),
        items: gauge("opcua_monitored_items", "OPC UA monitored items open"),
        refused,
        auth_failures,
    }
});

#[derive(Default)]
struct Inner {
    running: AtomicBool,
    sessions: AtomicU32,
    subscriptions: AtomicU32,
    items: AtomicUsize,
    refused_items: AtomicU64,
    rejected_requests: AtomicU32,
    security_rejected: AtomicU32,
    auth_failures: AtomicU64,
    last_error: Mutex<Option<String>>,
    /// The configuration the numbers are read against: limits and security, never a secret.
    config: Mutex<Json>,
}

/// A cheap handle: clone it into the server, the runtime and the API.
#[derive(Clone, Default)]
pub struct OpcUaStatus(Arc<Inner>);

impl OpcUaStatus {
    pub fn new(cfg: &OpcUaServerCfg) -> Self {
        let s = Self::default();
        *s.0.config.lock().unwrap_or_else(|e| e.into_inner()) = describe(cfg);
        LazyLock::force(&G);
        s
    }

    pub(crate) fn set_running(&self, running: bool) {
        self.0.running.store(running, Relaxed);
        if !running {
            self.set_sessions(0, 0);
            self.set_items(0);
        }
    }

    /// Record why the server is not serving (a start that failed, a server that ended).
    pub fn set_error(&self, error: impl Into<String>) {
        *self.0.last_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(error.into());
    }

    pub(crate) fn set_sessions(&self, sessions: u32, subscriptions: u32) {
        self.0.sessions.store(sessions, Relaxed);
        self.0.subscriptions.store(subscriptions, Relaxed);
        G.sessions.set(i64::from(sessions));
        G.subscriptions.set(i64::from(subscriptions));
    }

    pub(crate) fn set_rejected(&self, rejected: u32, security_rejected: u32) {
        self.0.rejected_requests.store(rejected, Relaxed);
        self.0.security_rejected.store(security_rejected, Relaxed);
    }

    pub(crate) fn set_items(&self, items: usize) {
        self.0.items.store(items, Relaxed);
        G.items.set(i64::try_from(items).unwrap_or(i64::MAX));
    }

    pub(crate) fn item_refused(&self) {
        self.0.refused_items.fetch_add(1, Relaxed);
        G.refused.with_label_values(&["monitored_items"]).inc();
    }

    pub(crate) fn auth_failed(&self) {
        self.0.auth_failures.fetch_add(1, Relaxed);
        G.auth_failures.inc();
    }

    pub fn running(&self) -> bool {
        self.0.running.load(Relaxed)
    }

    pub fn sessions(&self) -> u32 {
        self.0.sessions.load(Relaxed)
    }

    pub fn last_error(&self) -> Option<String> {
        self.0.last_error.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// `GET /api/v1/opcua-server/status`.
    pub fn snapshot(&self) -> Json {
        let c = self.0.config.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let lim = |k: &str| c["limits"][k].clone();
        json!({
            "enabled": c["enabled"],
            "running": self.running(),
            "last_error": self.last_error(),
            "endpoint": c["endpoint"],
            "sessions": {"current": self.0.sessions.load(Relaxed), "max": lim("max_sessions")},
            "subscriptions": {"current": self.0.subscriptions.load(Relaxed),
                              "max_per_session": lim("max_subscriptions_per_session")},
            "monitored_items": {"current": self.0.items.load(Relaxed), "max": lim("max_monitored_items"),
                                "max_per_subscription": lim("max_monitored_items_per_subscription"),
                                "refused": self.0.refused_items.load(Relaxed)},
            "auth_failures": self.0.auth_failures.load(Relaxed),
            "rejected_requests": self.0.rejected_requests.load(Relaxed),
            "security_rejected_requests": self.0.security_rejected.load(Relaxed),
            "limits": c["limits"],
            "security": c["security"],
        })
    }
}

/// The settings page and the status read the same description: limits and security, secrets never.
pub fn describe(cfg: &OpcUaServerCfg) -> Json {
    let users = usize::from(cfg.username_env.as_deref().is_some_and(|s| !s.is_empty())) + cfg.users.len();
    json!({
        "enabled": cfg.enabled,
        "endpoint": cfg.endpoint,
        "limits": {
            "max_sessions": cfg.max_sessions,
            "max_subscriptions_per_session": cfg.max_subscriptions_per_session,
            "max_monitored_items": cfg.max_monitored_items,
            "max_monitored_items_per_subscription": cfg.max_monitored_items_per_subscription,
            "min_publishing_interval_ms": cfg.min_publishing_interval_ms,
            "min_sampling_interval_ms": cfg.min_sampling_interval_ms,
            "max_queue_size": cfg.max_queue_size,
            "max_notifications_per_publish": cfg.max_notifications_per_publish,
            "max_queued_notifications": cfg.max_queued_notifications,
            "max_session_timeout_s": cfg.max_session_timeout_s,
            "max_references_per_browse": cfg.max_references_per_browse,
        },
        "security": {
            "policies": cfg.security_policies,
            "none_offered": cfg.security_policies.iter().any(|p| p == "None"),
            "anonymous": cfg.anonymous,
            "users": users,
            "x509_users": cfg.x509_users,
            "allow_insecure_remote": cfg.allow_insecure_remote,
            "pki_dir": cfg.pki_dir,
            "certificate": cfg.certificate,
            "trusted_certs_dir": cfg.trusted_certs_dir,
            "trust_required": true,
        },
    })
}
