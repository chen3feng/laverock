//! Disk-backed pieces for resumable long-text synthesis.
//!
//! A cancelled or crashed synthesis leaves the pieces it already finished
//! in `<data_dir>/synth-cache/<key>/<index>.wav`. The key hashes everything
//! that changes the audio (engine, text, voice and parameters), so the next
//! identical request can skip the finished pieces and continue where the
//! previous run stopped.
//!
//! Directories are created lazily on the first finished piece, so a short
//! run that never splits leaves nothing behind. A run that completes removes
//! its directory: re-running the same text afterwards is a fresh synthesis,
//! not a replay of the previous result.

use laverock_core::segment::SegmentCache;
use laverock_core::{decode_wav_channels, encode_wav_channels, Audio};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    fs, io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Pieces left by an abandoned run are kept this long, then pruned. Long
/// enough for a crash or a machine restart, short enough that forgotten runs
/// do not accumulate.
const RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// Hard cap on the whole cache. Oldest directories go first.
const MAX_BYTES: u64 = 1024 * 1024 * 1024;
/// How often a running process re-checks retention and the size cap.
const SWEEP_INTERVAL: Duration = Duration::from_secs(60 * 60);
/// Bump when the on-disk piece format or the key composition changes.
const VERSION: &str = "v1";

/// Owns the cache root and hands out one handle per request.
pub struct SegmentCacheStore {
    root: PathBuf,
    /// Epoch seconds of the last sweep, so each request does not rescan and
    /// re-encode sizes of the whole cache.
    last_sweep: AtomicU64,
}

impl SegmentCacheStore {
    pub fn open(data_dir: &Path) -> io::Result<Self> {
        let root = data_dir.join("synth-cache");
        fs::create_dir_all(&root)?;
        prune(&root, retention_cutoff(), MAX_BYTES);
        Ok(Self {
            root,
            last_sweep: AtomicU64::new(epoch_secs()),
        })
    }

    /// Cache handle for one request. The directory is created when the
    /// first piece is stored, not here.
    pub fn begin(&self, key: &str) -> Arc<DiskSegmentCache> {
        self.sweep();
        Arc::new(DiskSegmentCache {
            dir: self.root.join(key),
        })
    }

    /// Enforce the retention window and size cap on the filesystem. Runs at
    /// most once per [`SWEEP_INTERVAL`]; callers may invoke it freely.
    pub fn sweep(&self) {
        let now = epoch_secs();
        let last = self.last_sweep.load(Ordering::Relaxed);
        if now.saturating_sub(last) < SWEEP_INTERVAL.as_secs() {
            return;
        }
        if self
            .last_sweep
            .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
        {
            return;
        }
        prune(&self.root, retention_cutoff(), MAX_BYTES);
    }
}

/// One request's piece directory.
pub struct DiskSegmentCache {
    dir: PathBuf,
}

impl DiskSegmentCache {
    fn piece_path(&self, index: usize) -> PathBuf {
        self.dir.join(format!("{index:06}.wav"))
    }
}

impl SegmentCache for DiskSegmentCache {
    fn get(&self, index: usize) -> Option<Audio> {
        let bytes = fs::read(self.piece_path(index)).ok()?;
        let (samples, channels, rate) = decode_wav_channels(&bytes).ok()?;
        if samples.is_empty() {
            return None;
        }
        Some(Audio {
            samples,
            sample_rate: rate as i32,
            channels,
        })
    }

    fn put(&self, index: usize, audio: &Audio) {
        let Ok(wav) = encode_wav_channels(&audio.samples, audio.sample_rate, audio.channels) else {
            return;
        };
        if fs::create_dir_all(&self.dir).is_err() {
            return;
        }
        let path = self.piece_path(index);
        // Write then rename so a crash mid-write cannot leave a truncated
        // piece that the next run would trust.
        let tmp = self.dir.join(format!(
            ".{index:06}.{}.{}.tmp",
            std::process::id(),
            nanos()
        ));
        if fs::write(&tmp, &wav).is_ok() {
            // Windows does not replace an existing destination on rename;
            // a piece left from an earlier attempt must not block the new
            // (and possibly repaired) one.
            if fs::rename(&tmp, &path).is_err() {
                let _ = fs::remove_file(&path);
                let _ = fs::rename(&tmp, &path);
            }
        }
        let _ = fs::remove_file(&tmp);
    }

    fn complete(&self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Stable key for one synthesis request.
///
/// Everything that changes the produced audio is part of the key. The
/// effect chain is deliberately absent: pieces are stored before effects,
/// so a different chain can reuse them and apply its own processing. The
/// engine id also pins the splitting strategy: an engine either splits with
/// its own long-text policy or the server splits it, never both. Bump
/// [`VERSION`] if a policy changes, so pieces from the old split are not
/// mixed with the new one.
#[allow(clippy::too_many_arguments)]
pub fn request_key(
    engine_id: &str,
    text: &str,
    prompt_text: Option<&str>,
    prompt_samples: &[f32],
    prompt_sr: i32,
    speed: f32,
    num_steps: i32,
    params: &BTreeMap<String, Value>,
    input_samples: &[f32],
    input_sr: i32,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(VERSION.as_bytes());
    hash_str(&mut hasher, engine_id);
    hash_str(&mut hasher, text);
    match prompt_text {
        Some(text) => {
            hasher.update([1]);
            hash_str(&mut hasher, text);
        }
        None => hasher.update([0]),
    }
    hash_f32s(&mut hasher, prompt_samples);
    hasher.update(prompt_sr.to_le_bytes());
    hasher.update(speed.to_bits().to_le_bytes());
    hasher.update(num_steps.to_le_bytes());
    hash_str(
        &mut hasher,
        &serde_json::to_string(params).unwrap_or_default(),
    );
    hash_f32s(&mut hasher, input_samples);
    hasher.update(input_sr.to_le_bytes());
    hex(hasher.finalize().as_slice())
}

fn hash_str(hasher: &mut Sha256, value: &str) {
    hasher.update((value.len() as u64).to_le_bytes());
    hasher.update(value.as_bytes());
}

fn hash_f32s(hasher: &mut Sha256, values: &[f32]) {
    hasher.update((values.len() as u64).to_le_bytes());
    for value in values {
        hasher.update(value.to_bits().to_le_bytes());
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn nanos() -> u128 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u128)
        .unwrap_or(0)
}

fn epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Directories last modified before this instant are expired.
fn retention_cutoff() -> SystemTime {
    SystemTime::now()
        .checked_sub(RETENTION)
        .unwrap_or(UNIX_EPOCH)
}

/// Drop directories older than `older_than`, then the oldest ones while the
/// cache is over `max_bytes`.
fn prune(root: &Path, older_than: SystemTime, max_bytes: u64) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let mut dirs: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_dir() {
            continue;
        }
        let modified = meta.modified().unwrap_or(SystemTime::now());
        if modified < older_than {
            let _ = fs::remove_dir_all(&path);
            continue;
        }
        dirs.push((modified, dir_size(&path), path));
    }
    let mut total: u64 = dirs.iter().map(|(_, size, _)| *size).sum();
    if total <= max_bytes {
        return;
    }
    dirs.sort_by_key(|(modified, _, _)| *modified);
    for (_, size, path) in dirs {
        if total <= max_bytes {
            break;
        }
        if fs::remove_dir_all(&path).is_ok() {
            total = total.saturating_sub(size);
        }
    }
}

fn dir_size(path: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    entries
        .flatten()
        .filter_map(|entry| entry.metadata().ok())
        .filter(|meta| meta.is_file())
        .map(|meta| meta.len())
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(name: &str) -> (SegmentCacheStore, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "laverock-synth-cache-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        (SegmentCacheStore::open(&dir).unwrap(), dir)
    }

    fn params(seed: i64) -> BTreeMap<String, Value> {
        let mut map = BTreeMap::new();
        map.insert("seed".to_string(), Value::from(seed));
        map
    }

    fn key(text: &str, seed: i64) -> String {
        request_key(
            "moss",
            text,
            Some("reference"),
            &[0.1, 0.2],
            24_000,
            1.0,
            8,
            &params(seed),
            &[],
            0,
        )
    }

    #[test]
    fn pieces_round_trip_and_complete_clears_them() {
        let (store, dir) = store("roundtrip");
        let cache = store.begin("abc");
        assert!(cache.get(0).is_none());

        let audio = Audio::mono(vec![0.25, -0.5], 1000);
        cache.put(0, &audio);

        let read = cache.get(0).expect("stored piece");
        assert_eq!(read.sample_rate, 1000);
        assert_eq!(read.channels, 1);
        // WAV pieces are 16-bit PCM, so the values come back quantized.
        assert_eq!(read.samples.len(), 2);
        assert!((read.samples[0] - 0.25).abs() < 1e-3);
        assert!((read.samples[1] + 0.5).abs() < 1e-3);
        assert!(cache.get(1).is_none());

        cache.complete();
        assert!(cache.get(0).is_none());
        assert!(!dir.join("synth-cache").join("abc").exists());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_corrupt_piece_is_ignored() {
        let (store, dir) = store("corrupt");
        let cache = store.begin("abc");
        fs::create_dir_all(&cache.dir).unwrap();
        fs::write(cache.piece_path(0), b"not a wav").unwrap();

        assert!(cache.get(0).is_none());
        let _ = fs::remove_dir_all(dir);
    }

    fn cache_dir(root: &Path, name: &str, bytes: &[u8]) {
        let path = root.join(name);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("000000.wav"), bytes).unwrap();
    }

    fn remaining(root: &Path) -> Vec<PathBuf> {
        fs::read_dir(root)
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .collect()
    }

    #[test]
    fn pruning_drops_expired_dirs_and_enforces_the_cap() {
        let (_, dir) = store("prune");
        let root = dir.join("synth-cache");

        for name in ["a", "b", "c"] {
            cache_dir(&root, name, &[0; 10]);
        }
        // A cutoff in the future makes every directory expired.
        prune(&root, SystemTime::now() + Duration::from_secs(1), MAX_BYTES);
        assert!(remaining(&root).is_empty());

        for name in ["a", "b", "c"] {
            cache_dir(&root, name, &[0; 10]);
        }
        // Nothing is expired here, so only the cap may remove directories:
        // three 10-byte dirs must shrink to one to fit under 15 bytes.
        prune(&root, UNIX_EPOCH, 15);
        let left = remaining(&root);
        assert_eq!(left.len(), 1);
        assert!(dir_size(&left[0]) <= 15);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn the_key_covers_every_audio_input() {
        let base = key("hello", 1);
        assert_eq!(base, key("hello", 1));
        assert_ne!(base, key("hello!", 1));
        assert_ne!(base, key("hello", 2));
        assert_ne!(
            base,
            request_key(
                "other",
                "hello",
                Some("reference"),
                &[0.1, 0.2],
                24_000,
                1.0,
                8,
                &params(1),
                &[],
                0,
            )
        );
        assert_ne!(
            base,
            request_key(
                "moss",
                "hello",
                Some("reference"),
                &[0.1, 0.3],
                24_000,
                1.0,
                8,
                &params(1),
                &[],
                0,
            )
        );
        assert_ne!(
            base,
            request_key(
                "moss",
                "hello",
                Some("reference"),
                &[0.1, 0.2],
                24_000,
                1.1,
                8,
                &params(1),
                &[],
                0,
            )
        );
    }
}
