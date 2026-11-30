//! SHA-256 + 2-second anti-loopback filter for clipboard sync.
//!
//! When a remote clipboard update is written to the local OS clipboard, the OS
//! clipboard listener fires a local change notification. Recording the SHA-256
//! digest and timestamp before writing locally guarantees that any matching
//! local notification within the 2-second suppression window is dropped,
//! eliminating echo storms (0 outbound loopback packets).

use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::time::Instant;

/// Default anti-loopback suppression window: 2,000 milliseconds (2 seconds).
pub const DEFAULT_ANTILOOP_WINDOW_MS: u64 = 2_000;
/// Default maximum number of tracked hashes before evicting the oldest entries.
pub const DEFAULT_ANTILOOP_CAPACITY: usize = 256;

/// Compute the raw 32-byte SHA-256 digest of clipboard bytes.
pub fn content_hash(data: &[u8]) -> [u8; 32] {
    let digest = Sha256::digest(data);
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

/// Compute the lowercase hex SHA-256 digest of clipboard bytes.
pub fn content_hash_hex(data: &[u8]) -> String {
    hex::encode(content_hash(data))
}

/// Anti-loopback filter tracking recently written remote clipboard hashes.
#[derive(Debug)]
pub struct AntiLoopFilter {
    window_ms: u64,
    max_entries: usize,
    epoch: Instant,
    /// Map from SHA-256 content hash -> monotonic timestamp (ms) when written locally.
    recent_remote_writes: HashMap<[u8; 32], u64>,
}

impl Default for AntiLoopFilter {
    fn default() -> Self {
        Self::new(DEFAULT_ANTILOOP_WINDOW_MS)
    }
}

impl AntiLoopFilter {
    /// Create a new anti-loopback filter with the specified suppression window in ms.
    pub fn new(window_ms: u64) -> Self {
        Self::with_capacity(window_ms, DEFAULT_ANTILOOP_CAPACITY)
    }

    /// Create a new anti-loopback filter with custom window and capacity.
    pub fn with_capacity(window_ms: u64, max_entries: usize) -> Self {
        Self {
            window_ms,
            max_entries: max_entries.max(1),
            epoch: Instant::now(),
            recent_remote_writes: HashMap::new(),
        }
    }

    /// Configured suppression window in milliseconds.
    pub fn window_ms(&self) -> u64 {
        self.window_ms
    }

    /// Number of currently tracked hashes.
    pub fn len(&self) -> usize {
        self.recent_remote_writes.len()
    }

    /// Whether no hashes are currently tracked.
    pub fn is_empty(&self) -> bool {
        self.recent_remote_writes.is_empty()
    }

    /// Clear all tracked hashes.
    pub fn clear(&mut self) {
        self.recent_remote_writes.clear();
    }

    /// Record a remote payload right before writing it to the local OS clipboard,
    /// using the internal monotonic clock.
    pub fn record_remote_write(&mut self, data: &[u8]) -> [u8; 32] {
        let now_ms = self.monotonic_now_ms();
        self.record_remote_write_at(data, now_ms)
    }

    /// Check whether a local clipboard event containing `data` should be ignored
    /// because it matches a recent remote write within the suppression window.
    pub fn should_ignore(&mut self, data: &[u8]) -> bool {
        let now_ms = self.monotonic_now_ms();
        self.should_ignore_at(data, now_ms)
    }

    /// Deterministic variant of [`Self::record_remote_write`] accepting an explicit timestamp.
    pub fn record_remote_write_at(&mut self, data: &[u8], now_ms: u64) -> [u8; 32] {
        let hash = content_hash(data);
        self.record_remote_hash_at(hash, now_ms);
        hash
    }

    /// Deterministic variant recording a pre-computed SHA-256 hash at `now_ms`.
    pub fn record_remote_hash_at(&mut self, hash: [u8; 32], now_ms: u64) {
        self.prune_expired(now_ms);
        if self.recent_remote_writes.len() >= self.max_entries
            && !self.recent_remote_writes.contains_key(&hash)
        {
            // Evict the oldest tracked hash to bound memory usage.
            if let Some((&oldest_key, _)) =
                self.recent_remote_writes.iter().min_by_key(|(_, &ts)| ts)
            {
                self.recent_remote_writes.remove(&oldest_key);
            }
        }
        self.recent_remote_writes.insert(hash, now_ms);
    }

    /// Deterministic variant of [`Self::should_ignore`] accepting an explicit timestamp.
    pub fn should_ignore_at(&mut self, data: &[u8], now_ms: u64) -> bool {
        let hash = content_hash(data);
        self.should_ignore_hash_at(&hash, now_ms)
    }

    /// Deterministic check against a pre-computed SHA-256 hash at `now_ms`.
    pub fn should_ignore_hash_at(&mut self, hash: &[u8; 32], now_ms: u64) -> bool {
        self.prune_expired(now_ms);
        if let Some(&recorded_at) = self.recent_remote_writes.get(hash) {
            if now_ms >= recorded_at && now_ms - recorded_at <= self.window_ms {
                return true;
            }
        }
        false
    }

    /// Remove entries older than `window_ms` relative to `now_ms`.
    pub fn prune_expired(&mut self, now_ms: u64) {
        let window = self.window_ms;
        self.recent_remote_writes
            .retain(|_, &mut ts| now_ms >= ts && now_ms - ts <= window);
    }

    fn monotonic_now_ms(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suppresses_matching_hash_within_two_seconds_and_allows_after() {
        let mut filter = AntiLoopFilter::default();
        assert_eq!(filter.window_ms(), 2_000);

        let data = b"copied from macOS";
        filter.record_remote_write_at(data, 10_000);

        // Immediate and duplicate OS clipboard notifications within 2000ms are ignored.
        assert!(filter.should_ignore_at(data, 10_000));
        assert!(filter.should_ignore_at(data, 10_050));
        assert!(filter.should_ignore_at(data, 12_000));

        // Different content is NOT ignored even inside the 2s window.
        assert!(!filter.should_ignore_at(b"typed locally", 10_500));

        // After 2000ms expires, re-copying the same content locally is allowed again.
        assert!(!filter.should_ignore_at(data, 12_001));
        assert!(filter.is_empty());
    }

    #[test]
    fn capacity_evicts_oldest_entries() {
        let mut filter = AntiLoopFilter::with_capacity(2_000, 2);
        filter.record_remote_write_at(b"a", 100);
        filter.record_remote_write_at(b"b", 200);
        filter.record_remote_write_at(b"c", 300);

        assert_eq!(filter.len(), 2);
        assert!(!filter.should_ignore_at(b"a", 350));
        assert!(filter.should_ignore_at(b"b", 350));
        assert!(filter.should_ignore_at(b"c", 350));
    }

    #[test]
    fn wall_clock_helpers_work_synchronously() {
        let mut filter = AntiLoopFilter::default();
        filter.record_remote_write(b"remote-text");
        assert!(filter.should_ignore(b"remote-text"));
        assert!(!filter.should_ignore(b"other-text"));
    }
}
