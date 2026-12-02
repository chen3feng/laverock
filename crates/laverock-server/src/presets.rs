//! Named post-processing presets, persisted as `<data>/effect-presets.json`.
//!
//! A preset is just a name plus a [`EffectChain`]; voices reference presets
//! by id, and the synthesis endpoint accepts one by id as well. The file is
//! small and written atomically, so a crash cannot leave a half-written
//! preset list behind.

use laverock_core::{CoreError, EffectChain, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

/// Enough for a personal library without letting the UI become a list.
const MAX_PRESETS: usize = 100;
const MAX_NAME_CHARS: usize = 80;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EffectPreset {
    pub id: String,
    pub name: String,
    pub chain: EffectChain,
    pub created_at: u64,
    #[serde(default)]
    pub updated_at: u64,
}

#[derive(Debug, Serialize, Deserialize)]
struct StoreFile {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(default)]
    presets: Vec<EffectPreset>,
}

fn default_version() -> u32 {
    1
}

pub struct PresetStore {
    path: PathBuf,
    presets: Mutex<Vec<EffectPreset>>,
}

impl PresetStore {
    pub fn open(data_dir: impl AsRef<Path>) -> Result<Self> {
        let path = data_dir.as_ref().join("effect-presets.json");
        let presets = match fs::read_to_string(&path) {
            Ok(raw) => match serde_json::from_str::<StoreFile>(&raw) {
                Ok(file) => file.presets,
                Err(e) => {
                    tracing::warn!(path = %path.display(), "ignoring invalid effect presets: {e}");
                    Vec::new()
                }
            },
            Err(_) => Vec::new(),
        };
        Ok(Self {
            path,
            presets: Mutex::new(presets),
        })
    }

    /// Newest first, so a just-saved preset appears at the top.
    pub fn list(&self) -> Vec<EffectPreset> {
        let mut presets = self.presets.lock().expect("preset lock").clone();
        presets.sort_by_key(|p| std::cmp::Reverse(p.created_at));
        presets
    }

    pub fn get(&self, id: &str) -> Result<EffectPreset> {
        self.presets
            .lock()
            .expect("preset lock")
            .iter()
            .find(|p| p.id == id)
            .cloned()
            .ok_or_else(|| CoreError::NotFound(format!("effect preset {id}")))
    }

    pub fn create(&self, name: &str, chain: EffectChain) -> Result<EffectPreset> {
        let name = validate(name, &chain)?;
        let mut guard = self.presets.lock().expect("preset lock");
        if guard.len() >= MAX_PRESETS {
            return Err(CoreError::BadRequest(format!(
                "at most {MAX_PRESETS} effect presets are allowed"
            )));
        }
        reject_duplicate(&guard, &name, None)?;
        let now = now_secs();
        let preset = EffectPreset {
            id: new_id(),
            name,
            chain,
            created_at: now,
            updated_at: now,
        };
        let mut next = guard.clone();
        next.push(preset.clone());
        self.save(&next)?;
        *guard = next;
        Ok(preset)
    }

    pub fn update(&self, id: &str, name: &str, chain: EffectChain) -> Result<EffectPreset> {
        let name = validate(name, &chain)?;
        let mut guard = self.presets.lock().expect("preset lock");
        reject_duplicate(&guard, &name, Some(id))?;
        let mut next = guard.clone();
        let preset = next
            .iter_mut()
            .find(|p| p.id == id)
            .ok_or_else(|| CoreError::NotFound(format!("effect preset {id}")))?;
        preset.name = name;
        preset.chain = chain;
        preset.updated_at = now_secs();
        let preset = preset.clone();
        self.save(&next)?;
        *guard = next;
        Ok(preset)
    }

    pub fn delete(&self, id: &str) -> Result<()> {
        let mut guard = self.presets.lock().expect("preset lock");
        let mut next = guard.clone();
        let before = next.len();
        next.retain(|p| p.id != id);
        if next.len() == before {
            return Err(CoreError::NotFound(format!("effect preset {id}")));
        }
        self.save(&next)?;
        *guard = next;
        Ok(())
    }

    fn save(&self, presets: &[EffectPreset]) -> Result<()> {
        let file = StoreFile {
            version: 1,
            presets: presets.to_vec(),
        };
        let bytes = serde_json::to_vec_pretty(&file)?;
        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, bytes)?;
        fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}

fn validate(name: &str, chain: &EffectChain) -> Result<String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(CoreError::BadRequest(
            "a preset needs a non-empty name".into(),
        ));
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(CoreError::BadRequest(format!(
            "preset names may be at most {MAX_NAME_CHARS} characters"
        )));
    }
    chain.validate()?;
    Ok(name.to_string())
}

fn reject_duplicate(presets: &[EffectPreset], name: &str, except: Option<&str>) -> Result<()> {
    if presets
        .iter()
        .any(|p| Some(p.id.as_str()) != except && p.name.eq_ignore_ascii_case(name))
    {
        return Err(CoreError::BadRequest(format!(
            "an effect preset named \"{name}\" already exists"
        )));
    }
    Ok(())
}

fn new_id() -> String {
    format!("e{}-{:04x}", now_secs(), random_suffix())
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn random_suffix() -> u16 {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let mut h = RandomState::new().build_hasher();
    h.write_u64(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.subsec_nanos() as u64)
            .unwrap_or(0),
    );
    (h.finish() & 0xffff) as u16
}

#[cfg(test)]
mod tests {
    use super::*;
    use laverock_core::Effect;

    fn chain(gain_db: f32) -> EffectChain {
        EffectChain {
            effects: vec![Effect::Gain { gain_db }],
        }
    }

    fn temp_store(name: &str) -> (PathBuf, PresetStore) {
        let dir = std::env::temp_dir().join(format!("laverock-presets-{name}-{}", now_secs()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let store = PresetStore::open(&dir).unwrap();
        (dir, store)
    }

    #[test]
    fn create_update_delete_round_trip() {
        let (dir, store) = temp_store("roundtrip");
        let created = store.create("Warm", chain(3.0)).unwrap();
        assert_eq!(store.list().len(), 1);
        assert_eq!(store.get(&created.id).unwrap().name, "Warm");

        let updated = store.update(&created.id, "Warmer", chain(6.0)).unwrap();
        assert_eq!(updated.name, "Warmer");
        assert_eq!(store.get(&created.id).unwrap().chain, chain(6.0));

        // Reopening reads the saved file.
        drop(store);
        let reopened = PresetStore::open(&dir).unwrap();
        assert_eq!(reopened.list().len(), 1);
        assert_eq!(reopened.list()[0].name, "Warmer");

        reopened.delete(&created.id).unwrap();
        assert!(reopened.list().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_duplicate_names_and_bad_chains() {
        let (dir, store) = temp_store("validation");
        store.create("Warm", chain(3.0)).unwrap();
        assert!(store.create("warm", chain(1.0)).is_err());
        assert!(store.create("", chain(1.0)).is_err());
        assert!(store.create("Loud", chain(100.0)).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
