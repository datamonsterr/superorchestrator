//! In-memory cache of accepted decider answers (SPEC 8.3, ADR 0013).
//!
//! The decider is deterministic for an identical request, so a retry, a failover re-route or
//! a repeated preview of the same task need not ask again. Only accepted answers (validated
//! and gated) are stored; the key covers everything the request and its acceptance depend on.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use so_core::config::{Decider, JevModels, Policy};

use crate::decider::{DeciderDecision, DeciderRequest, build_payload};

/// How long an answer is kept.
pub const DEFAULT_TTL: Duration = Duration::from_secs(60 * 60);
/// Most answers kept.
pub const DEFAULT_CAPACITY: usize = 256;

pub type Key = [u8; 32];

/// SHA-256 over the backend, endpoint, models, confidence gate and exact primary request body.
pub fn decision_key(
    backend: Decider,
    endpoint: &str,
    models: &JevModels,
    policy: &Policy,
    req: &DeciderRequest<'_>,
) -> Key {
    let mut h = Sha256::new();
    let mut part = |bytes: &[u8]| {
        h.update((bytes.len() as u64).to_le_bytes());
        h.update(bytes);
    };
    part(backend.as_str().as_bytes());
    part(endpoint.as_bytes());
    part(models.primary.as_bytes());
    part(models.fallback.as_deref().unwrap_or("").as_bytes());
    part(&policy.min_confidence.to_bits().to_le_bytes());
    part(&serde_json::to_vec(&build_payload(&models.primary, req)).unwrap_or_default());
    h.finalize().into()
}

struct Entry {
    decision: DeciderDecision,
    inserted: Instant,
}

/// Accepted decider answers by [`decision_key`]. The lock is never held across an await.
pub struct DecisionCache {
    ttl: Duration,
    capacity: usize,
    entries: Mutex<HashMap<Key, Entry>>,
}

impl Default for DecisionCache {
    fn default() -> Self {
        Self::new(DEFAULT_TTL, DEFAULT_CAPACITY)
    }
}

impl DecisionCache {
    pub fn new(ttl: Duration, capacity: usize) -> Self {
        Self {
            ttl,
            capacity: capacity.max(1),
            entries: Mutex::new(HashMap::new()),
        }
    }

    pub fn get(&self, key: &Key) -> Option<DeciderDecision> {
        self.get_at(key, Instant::now())
    }

    pub fn put(&self, key: Key, decision: DeciderDecision) {
        self.put_at(key, decision, Instant::now());
    }

    fn live(&self, e: &Entry, now: Instant) -> bool {
        now.saturating_duration_since(e.inserted) < self.ttl
    }

    fn get_at(&self, key: &Key, now: Instant) -> Option<DeciderDecision> {
        let mut map = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        match map.get(key) {
            Some(e) if self.live(e, now) => Some(e.decision.clone()),
            Some(_) => {
                map.remove(key);
                None
            }
            None => None,
        }
    }

    fn put_at(&self, key: Key, decision: DeciderDecision, now: Instant) {
        let mut map = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        if !map.contains_key(&key) && map.len() >= self.capacity {
            let ttl = self.ttl;
            map.retain(|_, e| now.saturating_duration_since(e.inserted) < ttl);
            if map.len() >= self.capacity
                && let Some(oldest) = map.iter().min_by_key(|(_, e)| e.inserted).map(|(k, _)| *k)
            {
                map.remove(&oldest);
            }
        }
        map.insert(
            key,
            Entry {
                decision,
                inserted: now,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jev::Validated;
    use so_core::config::{Jev, ModelSource};
    use so_core::proto::RouteUsage;
    use std::collections::BTreeMap;

    fn decision(c: f64) -> DeciderDecision {
        DeciderDecision {
            validated: Validated {
                score: c,
                complexity: c,
                confidence: 0.9,
                probabilities: BTreeMap::new(),
                task_family: None,
                task_family_confidence: None,
                task_family_probabilities: BTreeMap::new(),
            },
            usage: RouteUsage::default(),
            model: "m".into(),
            fallback_reason: None,
            below_gate: false,
        }
    }

    fn k(n: u8) -> Key {
        [n; 32]
    }

    #[test]
    fn hit_and_miss() {
        let c = DecisionCache::default();
        c.put(k(1), decision(10.0));
        assert_eq!(c.get(&k(1)).unwrap().validated.complexity, 10.0);
        assert!(c.get(&k(2)).is_none());
    }

    #[test]
    fn expires_after_ttl() {
        let c = DecisionCache::new(Duration::from_secs(10), 4);
        let t0 = Instant::now();
        c.put_at(k(1), decision(1.0), t0);
        assert!(c.get_at(&k(1), t0 + Duration::from_secs(9)).is_some());
        assert!(c.get_at(&k(1), t0 + Duration::from_secs(10)).is_none());
        assert!(c.entries.lock().unwrap().is_empty());
    }

    #[test]
    fn full_cache_drops_expired_then_oldest() {
        let c = DecisionCache::new(Duration::from_secs(10), 2);
        let t0 = Instant::now();
        c.put_at(k(1), decision(1.0), t0);
        c.put_at(k(2), decision(2.0), t0 + Duration::from_secs(8));
        // 1 is expired at t0+11: dropped first, 2 survives.
        c.put_at(k(3), decision(3.0), t0 + Duration::from_secs(11));
        let now = t0 + Duration::from_secs(11);
        assert!(c.get_at(&k(1), now).is_none());
        assert!(c.get_at(&k(2), now).is_some());
        assert!(c.get_at(&k(3), now).is_some());
        // Nothing expired: the oldest goes.
        c.put_at(k(4), decision(4.0), now + Duration::from_secs(1));
        let now = now + Duration::from_secs(1);
        assert!(c.get_at(&k(2), now).is_none());
        assert!(c.get_at(&k(3), now).is_some());
        assert!(c.get_at(&k(4), now).is_some());
    }

    fn models(p: &str, f: Option<&str>) -> JevModels {
        JevModels {
            backend: Decider::Jev,
            primary: p.into(),
            primary_source: ModelSource::Default,
            fallback: f.map(String::from),
            fallback_source: ModelSource::Default,
        }
    }

    fn key_of(
        cfg: &Jev,
        m: &JevModels,
        policy: &Policy,
        task: &str,
        agent: &str,
        instr: &str,
    ) -> Key {
        decision_key(
            Decider::Jev,
            &cfg.endpoint,
            m,
            policy,
            &DeciderRequest {
                task,
                routing_instruction: instr,
                agent,
                ask_task_family: false,
            },
        )
    }

    #[test]
    fn key_changes_with_every_input() {
        let cfg = Jev::default();
        let m = models("p", Some("f"));
        let pol = Policy::default();
        let base = key_of(&cfg, &m, &pol, "t", "worker", "i");
        assert_eq!(base, key_of(&cfg, &m, &pol, "t", "worker", "i"));
        assert_ne!(base, key_of(&cfg, &m, &pol, "t2", "worker", "i"));
        assert_ne!(base, key_of(&cfg, &m, &pol, "t", "other", "i"));
        assert_ne!(base, key_of(&cfg, &m, &pol, "t", "worker", "i2"));
        assert_ne!(
            base,
            key_of(&cfg, &models("p2", Some("f")), &pol, "t", "worker", "i")
        );
        assert_ne!(
            base,
            key_of(&cfg, &models("p", Some("f2")), &pol, "t", "worker", "i")
        );
        assert_ne!(
            base,
            key_of(&cfg, &models("p", None), &pol, "t", "worker", "i")
        );
        let cfg2 = Jev {
            endpoint: "https://example.test/x".into(),
            ..Jev::default()
        };
        assert_ne!(base, key_of(&cfg2, &m, &pol, "t", "worker", "i"));
        let pol2 = Policy {
            min_confidence: 0.9,
            ..Policy::default()
        };
        assert_ne!(base, key_of(&cfg, &m, &pol2, "t", "worker", "i"));
    }
}
