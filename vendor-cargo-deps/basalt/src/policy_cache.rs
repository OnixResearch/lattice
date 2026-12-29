//! Bounded policy-evaluation cache.
//!
//! The cache follows the `bounded-cache` retention contract by delegating
//! retention decisions and bounded storage to [`ucan_core::verification_cache`]
//! and [`ucan::verification_cache::VerificationCache`]. It keys decisions by
//! the BLAKE3 digest of a canonical projection over the policy-source identity,
//! the normalized decision inputs, and the capability-context projection.
//!
//! # Claim boundary
//!
//! A cache hit does not prove policy correctness or revocation freshness.
//! Freshness stays consumer-owned. The store only bounds retention.

use ucan::verification_cache::VerificationCache;
use ucan_core::verification_cache::VerificationKey;

pub use ucan::verification_cache::PolicySnapshot;
pub use ucan_core::verification_cache::{
    CachePolicy, HASH_OUTPUT_LEN, PolicyError, PromotionDecision, threshold_to_age,
};

/// Frame version prefix for the canonical projection.
const FRAME_VERSION: u8 = 1;

/// A canonical policy-cache key: the BLAKE3 digest of the projection.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct PolicyCacheKey([u8; HASH_OUTPUT_LEN]);

impl PolicyCacheKey {
    /// Returns the raw digest bytes.
    #[must_use]
    pub const fn digest(&self) -> &[u8; HASH_OUTPUT_LEN] {
        &self.0
    }

    const fn to_verification_key(self) -> VerificationKey {
        VerificationKey::from_bytes(self.0)
    }
}

impl std::fmt::Debug for PolicyCacheKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, formatter)
    }
}

impl std::fmt::Display for PolicyCacheKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for byte in self.0 {
            write!(formatter, "{byte:02x}")?;
        }
        Ok(())
    }
}

/// Builds the canonical key for a policy evaluation.
///
/// The projection is an ordered, length-prefixed frame hashed with BLAKE3.
/// Equal inputs always produce equal keys; distinguishable inputs never
/// collide through the framing. Every field in the frame is a required,
/// caller-supplied projection. The frame embeds the field counts so length
/// changes cannot be confused.
#[must_use]
pub fn policy_evaluation_key(
    policy_source_identity: &[u8],
    normalized_inputs: &[u8],
    capability_context: &[u8],
) -> PolicyCacheKey {
    let mut frame: Vec<u8> = Vec::new();
    frame.push(FRAME_VERSION);
    push_bytes(&mut frame, policy_source_identity);
    push_bytes(&mut frame, normalized_inputs);
    push_bytes(&mut frame, capability_context);
    let digest = blake3::hash(&frame);
    PolicyCacheKey(*digest.as_bytes())
}

fn push_bytes(frame: &mut Vec<u8>, bytes: &[u8]) {
    let len = u64::try_from(bytes.len()).expect("policy cache projection field length must fit u64");
    frame.extend_from_slice(&len.to_le_bytes());
    frame.extend_from_slice(bytes);
}

/// A bounded policy-evaluation cache.
pub struct PolicyEvaluationCache<V> {
    inner: VerificationCache<V>,
}

impl<V> PolicyEvaluationCache<V> {
    /// Builds a cache from explicit bounds.
    ///
    /// # Errors
    ///
    /// Returns `PolicyError` when the threshold or a watermark is out of
    /// range, or when the watermarks are reversed.
    pub fn new(
        capacity: u32,
        promotion_threshold: u32,
        high_watermark: u32,
        low_watermark: u32,
    ) -> Result<Self, PolicyError> {
        Ok(Self {
            inner: VerificationCache::new(
                capacity,
                promotion_threshold,
                high_watermark,
                low_watermark,
            )?,
        })
    }

    /// Inserts a result, evicting the policy-selected candidate when full.
    ///
    /// An existing key is replaced. Every evicted or replaced result is
    /// dropped strictly after the guard releases.
    ///
    /// # Panics
    ///
    /// Panics on lock poison or an exhausted deferred-drop buffer.
    #[must_use]
    pub fn insert(&self, key: PolicyCacheKey, value: V) -> bool {
        self.inner.insert(key.to_verification_key(), value)
    }

    /// Returns the cloned result for a key, promoting per policy.
    ///
    /// Returns `None` when the key is absent.
    ///
    /// # Panics
    ///
    /// Panics on lock poison.
    pub fn lookup(&self, key: &PolicyCacheKey) -> Option<V>
    where
        V: Clone,
    {
        self.inner.lookup(&key.to_verification_key())
    }

    /// Removes a key. Returns true when the key was present.
    ///
    /// The removed result is dropped strictly after the guard releases.
    ///
    /// # Panics
    ///
    /// Panics on lock poison or an exhausted deferred-drop buffer.
    #[must_use]
    pub fn remove(&self, key: &PolicyCacheKey) -> bool {
        self.inner.remove(&key.to_verification_key())
    }

    /// Returns the number of active entries.
    ///
    /// # Panics
    ///
    /// Panics on lock poison.
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    /// Returns true when the cache holds no results.
    ///
    /// # Panics
    ///
    /// Panics on lock poison.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    /// Applies proactive trimming per the watermark policy.
    ///
    /// When `force` is false, trimming runs only above the high watermark and
    /// stops at the low watermark. Each eviction drops its result after the
    /// guard releases.
    ///
    /// # Panics
    ///
    /// Panics on lock poison or an exhausted deferred-drop buffer.
    #[must_use]
    pub fn trim(&self, force: bool) -> usize {
        self.inner.trim(force)
    }

    /// Returns a policy snapshot for telemetry.
    ///
    /// # Panics
    ///
    /// Panics on lock poison.
    #[must_use]
    pub fn policy(&self) -> PolicySnapshot {
        self.inner.policy()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn key(label: u8) -> PolicyCacheKey {
        PolicyCacheKey([label; 32])
    }

    #[test]
    fn projection_is_deterministic_and_sensitive() {
        let a = policy_evaluation_key(b"policy-a", b"inputs", b"ctx");
        let b = policy_evaluation_key(b"policy-a", b"inputs", b"ctx");
        let c = policy_evaluation_key(b"policy-b", b"inputs", b"ctx");
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn insert_lookup_remove_round_trip() {
        let cache = PolicyEvaluationCache::new(8, 0, 90, 85).expect("policy");
        let k = key(7);
        assert!(cache.insert(k, "granted".to_string()));
        assert_eq!(cache.lookup(&k), Some("granted".to_string()));
        assert!(cache.remove(&k));
        assert!(cache.is_empty());
    }

    #[test]
    fn capacity_never_exceeded() {
        let cache = PolicyEvaluationCache::new(4, 0, 90, 85).expect("policy");
        for label in 0..20u8 {
            assert!(cache.insert(key(label), label.to_string()));
        }
        assert_eq!(cache.len(), 4);
    }

    #[test]
    fn strict_lru_evicts_least_recently_used() {
        let cache = PolicyEvaluationCache::new(3, 0, 90, 85).expect("policy");
        for label in 0..3u8 {
            assert!(cache.insert(key(label), label.to_string()));
        }
        cache.lookup(&key(0));
        assert!(cache.insert(key(3), "3".to_string()));
        assert_eq!(cache.lookup(&key(1)), None, "key 1 is now the LRU end");
    }

    #[test]
    fn fifo_never_promotes_on_read() {
        let cache = PolicyEvaluationCache::new(3, 100, 90, 85).expect("policy");
        for label in 0..3u8 {
            assert!(cache.insert(key(label), label.to_string()));
        }
        cache.lookup(&key(0));
        assert!(cache.insert(key(3), "3".to_string()));
        assert_eq!(
            cache.lookup(&key(0)),
            None,
            "reads must not protect entries"
        );
    }

    #[test]
    fn zero_capacity_holds_nothing() {
        let cache = PolicyEvaluationCache::new(0, 0, 90, 85).expect("policy");
        assert!(!cache.insert(key(1), "denied".to_string()));
        assert!(cache.is_empty());
    }

    #[derive(Clone)]
    struct Counted {
        counter: Arc<AtomicUsize>,
    }

    impl Drop for Counted {
        fn drop(&mut self) {
            self.counter.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn evicted_and_replaced_results_drop_exactly_once() {
        let drops = Arc::new(AtomicUsize::new(0));
        let make = |counter: &Arc<AtomicUsize>| Counted {
            counter: Arc::clone(counter),
        };
        let cache = PolicyEvaluationCache::new(2, 0, 90, 85).expect("policy");
        assert!(cache.insert(key(1), make(&drops)));
        assert!(cache.insert(key(2), make(&drops)));
        assert!(cache.insert(key(3), make(&drops)));
        assert_eq!(drops.load(Ordering::SeqCst), 1, "one eviction");
        assert!(cache.insert(key(3), make(&drops)));
        assert_eq!(drops.load(Ordering::SeqCst), 2, "one replacement");
        assert!(cache.remove(&key(2)));
        assert_eq!(drops.load(Ordering::SeqCst), 3);
        drop(cache);
        assert_eq!(
            drops.load(Ordering::SeqCst),
            4,
            "all four created results dropped"
        );
    }

    #[test]
    fn watermark_trim_stops_at_low() {
        let cache = PolicyEvaluationCache::new(100, 0, 90, 85).expect("policy");
        for label in 0..100u8 {
            assert!(cache.insert(key(label), label.to_string()));
        }
        let trimmed = cache.trim(false);
        assert!(trimmed > 0);
        let remaining = cache.len();
        assert!(remaining <= 90, "trim starts at the high watermark");
        assert!(remaining >= 85, "trim stops at the low watermark");
    }

    #[test]
    fn forced_trim_empties_store() {
        let cache = PolicyEvaluationCache::new(10, 0, 90, 85).expect("policy");
        for label in 0..10u8 {
            assert!(cache.insert(key(label), label.to_string()));
        }
        let trimmed = cache.trim(true);
        assert_eq!(trimmed, 10);
        assert!(cache.is_empty());
    }

    #[test]
    fn reversed_watermarks_negative() {
        let error = PolicyEvaluationCache::<u8>::new(100, 0, 40, 60)
            .err()
            .expect("must fail");
        assert_eq!(error, PolicyError::ReversedWatermarks { high: 40, low: 60 });
    }

    #[test]
    fn threshold_out_of_range_negative() {
        let error = PolicyEvaluationCache::<u8>::new(100, 101, 90, 85)
            .err()
            .expect("must fail");
        assert_eq!(error, PolicyError::ThresholdOutOfRange(101));
    }
}
