//! Where a stream's messages go (RFC 0006 §10): each message is put into the outbox of the stream's connection and
//! the connection's MQTT link sends it, so a broker that is away costs nothing but disk. The sink only appends: it
//! never waits on the network, so a slow broker cannot slow a stream's trigger.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use chrono::{DateTime, Utc};
use opencap_core::config::streams::{DropPolicy, StreamSpec};
use opencap_north::mqtt::MqttLink;
use opencap_streams::engine::MessageSink;
use opencap_streams::shape::Message;
use tracing::warn;

/// What the sink did for one stream.
#[derive(Default)]
pub struct DeliveryStats {
    /// Messages put into the outbox.
    pub queued: AtomicU64,
    /// Messages dropped by the stream's `rate_limit`.
    pub rate_limited: AtomicU64,
    /// Messages the outbox or the topic refused (including `drop: newest` on a full outbox).
    pub refused: AtomicU64,
    /// Messages dropped while the stream was paused.
    pub paused_dropped: AtomicU64,
    /// A paused stream sends nothing: what it makes is dropped and counted.
    pub paused: std::sync::atomic::AtomicBool,
    last_error: Mutex<Option<String>>,
}

impl DeliveryStats {
    pub fn last_error(&self) -> Option<String> {
        self.last_error.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn fail(&self, why: String) {
        self.refused.fetch_add(1, Ordering::Relaxed);
        *self.last_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(why);
    }
}

/// A token bucket: `rate` messages a second, a burst of one second's worth (at least one message).
struct Bucket {
    rate: f64,
    tokens: f64,
    at: Instant,
}

impl Bucket {
    fn take(&mut self) -> bool {
        let now = Instant::now();
        let burst = self.rate.max(1.0);
        self.tokens = (self.tokens + now.duration_since(self.at).as_secs_f64() * self.rate).min(burst);
        self.at = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

struct Route {
    link: Arc<MqttLink>,
    topic: String,
    qos: i64,
    retain: bool,
    drop_newest: bool,
    limiter: Option<Mutex<Bucket>>,
    stats: Arc<DeliveryStats>,
}

/// Routes each stream's messages to the link of its connection.
pub struct RoutingSink {
    routes: HashMap<String, Route>,
}

impl RoutingSink {
    /// One route for every stream in `specs` whose connection has a link in `links`. A stream without a link is
    /// left out (its messages are counted by the engine and go nowhere); the caller reports it.
    pub fn new(
        specs: &[StreamSpec],
        links: &HashMap<String, Arc<MqttLink>>,
    ) -> (RoutingSink, HashMap<String, Arc<DeliveryStats>>) {
        let mut routes = HashMap::new();
        let mut stats = HashMap::new();
        for s in specs.iter().filter(|s| s.enabled) {
            let opencap_core::config::streams::SinkSpec::Mqtt { connection, topic, qos, retain } = &s.sink;
            let Some(link) = links.get(connection) else { continue };
            let st = Arc::new(DeliveryStats::default());
            stats.insert(s.id.clone(), st.clone());
            routes.insert(
                s.id.clone(),
                Route {
                    link: link.clone(),
                    topic: topic.clone(),
                    qos: i64::from(*qos),
                    retain: *retain,
                    drop_newest: s.delivery.drop == DropPolicy::Newest,
                    limiter: s.delivery.rate_limit.as_ref().map(|r| {
                        let rate = r.messages_per_s.max(0.001);
                        Mutex::new(Bucket { rate, tokens: rate.max(1.0), at: Instant::now() })
                    }),
                    stats: st,
                },
            );
        }
        (RoutingSink { routes }, stats)
    }
}

impl RoutingSink {
    /// One message through the stream's own route (its link, QoS and retain flag), bypassing a pause and the rate
    /// limit: what an operator asked for by hand. `Err` when the stream has no route (it is not running).
    pub fn test_publish(&self, stream: &str, topic: &str, payload: &[u8]) -> Result<(), String> {
        let r = self.routes.get(stream).ok_or_else(|| format!("the stream {stream:?} is not running"))?;
        r.link.publish_qos(topic, payload, r.qos, r.retain)
    }
}

impl MessageSink for RoutingSink {
    fn deliver(&self, stream: &str, _at: DateTime<Utc>, message: Message) {
        let Some(r) = self.routes.get(stream) else { return };
        if r.stats.paused.load(Ordering::Relaxed) {
            r.stats.paused_dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        if let Some(l) = &r.limiter {
            if !l.lock().unwrap_or_else(|e| e.into_inner()).take() {
                r.stats.rate_limited.fetch_add(1, Ordering::Relaxed);
                return;
            }
        }
        if r.drop_newest && lock_full(&r.link) {
            r.stats.fail("the outbox is full (drop: newest)".into());
            return;
        }
        // the shaper renders the topic from the stream's template; a message that names none uses the stream's
        let topic = message.topic.as_deref().unwrap_or(&r.topic);
        match r.link.publish_qos(topic, &message.payload, r.qos, r.retain) {
            Ok(()) => {
                r.stats.queued.fetch_add(1, Ordering::Relaxed);
            }
            Err(e) => {
                warn!(stream, error = %e, "stream.message_refused");
                r.stats.fail(e);
            }
        }
    }
}

fn lock_full(link: &MqttLink) -> bool {
    link.saf().lock().unwrap_or_else(|e| e.into_inner()).status().full
}
