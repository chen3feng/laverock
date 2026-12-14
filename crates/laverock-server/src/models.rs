//! Model catalog and download jobs.
//!
//! Downloads stay in the shell scripts under `scripts/` — they already
//! know how to fetch, verify and write a manifest. The server only runs
//! them with the user's proxy/mirror settings and streams their output
//! back to the UI.
//!
//! All installs are desktop-only; the routes are gated on loopback in
//! `main.rs`.

use crate::{
    proxy,
    settings::{ProxyMode, SettingsStore, PROXY_VARS},
};
use laverock_core::i18n::{self, Key};
use laverock_core::{
    hide_console, wait_controlled, CoreError, Ended, EngineInfo, EngineManager, License, Localized,
    Result, RunControl, TaskKind,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, RwLock,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const LOG_LIMIT: usize = 24_000;
const LOG_TAIL: usize = 6_000;

/// Written into a model directory after a successful install; the Models
/// page compares it against the installer to offer "verify" and "update".
const INSTALL_RECORD: &str = ".laverock-install.json";

/// A baseline of the files an install left behind, plus the recipe that
/// produced them. `files` maps relative paths (always `/` separated) to
/// sizes; hashes would cost minutes on multi-gigabyte weights, while sizes
/// catch the realistic damage: deleted or truncated files.
#[derive(Debug, Serialize, Deserialize)]
struct InstallRecord {
    /// Format version, so a later schema can be told apart.
    #[serde(default = "record_version")]
    version: u32,
    /// File name of the installer script that produced the model.
    #[serde(default)]
    script: String,
    /// SHA-256 of that script, i.e. the install recipe's version.
    #[serde(default)]
    script_sha256: String,
    #[serde(default)]
    installed_at: u64,
    #[serde(default)]
    files: BTreeMap<String, u64>,
}

fn record_version() -> u32 {
    1
}

/// Result of checking an installed model against its recorded baseline.
#[derive(Debug, Serialize)]
pub struct VerifyReport {
    /// False for installs from before records existed; the caller then
    /// suggests reinstalling instead of claiming the files are fine.
    pub recorded: bool,
    pub ok: bool,
    /// Number of recorded files that were compared.
    pub checked: usize,
    /// Recorded files that no longer exist.
    pub missing: Vec<String>,
    /// Recorded files whose size changed (truncated or replaced).
    pub changed: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct CatalogEntry {
    id: String,
    dir: String,
    name: String,
    /// Localized: `{"en": …, "zh": …}` for our entries, a plain string
    /// for third-party catalogs.
    description: Localized,
    size: String,
    languages: Vec<String>,
    capabilities: Vec<String>,
    /// The operation this model performs. Catalog entries declare it; the
    /// capability fallback keeps third-party catalogs working.
    #[serde(default)]
    task: Option<TaskKind>,
    script: String,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    note: Option<Localized>,
    /// Terms the weights are distributed under. Music models declare
    /// them so the picker can avoid defaulting to a non-commercial one.
    #[serde(default)]
    license: Option<License>,
    /// Physical memory the model needs, in GB. Entries above the machine's
    /// total memory are listed but cannot be installed.
    #[serde(default)]
    min_memory_gb: Option<f64>,
    /// Operating systems where this model cannot be used, spelled as
    /// `std::env::consts::OS` (`windows`, `macos`, `linux`). The UI then
    /// hides the download and the API refuses to start it.
    #[serde(default)]
    unsupported_on: Vec<String>,
    /// A file under `dir` whose presence means the download is complete.
    /// Engine installs use `engine.json`; non-engine packs (such as the
    /// voice-cleanup models) have no manifest and name one of their
    /// weights instead.
    #[serde(default)]
    marker: Option<String>,
}

impl CatalogEntry {
    /// Declared task, or one inferred from the capabilities for catalogs
    /// written before the field existed.
    fn task(&self) -> TaskKind {
        self.task.unwrap_or_else(|| {
            let has = |cap: &str| self.capabilities.iter().any(|c| c == cap);
            if has("music") {
                TaskKind::Music
            } else if has("stt") {
                TaskKind::Asr
            } else if has("enhance") {
                TaskKind::Process
            } else {
                TaskKind::Tts
            }
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum JobStatus {
    Running,
    Done,
    Failed,
    /// The user cancelled the install; the script and its children were
    /// stopped and the partial download is left for a later retry.
    Cancelled,
}

#[derive(Debug, Clone)]
struct Job {
    status: JobStatus,
    started_at: u64,
    finished_at: Option<u64>,
    log: String,
    /// Human-readable current step from the script (`@@LV stage`).
    stage: Option<String>,
    /// 0-100 from the script or a progress meter; `None` = indeterminate.
    progress: Option<f32>,
    /// Set by [`ModelService::cancel`]; the install thread checks it while
    /// waiting for its turn and while the script runs.
    cancel: Arc<AtomicBool>,
}

impl Job {
    fn running() -> Self {
        Self {
            status: JobStatus::Running,
            started_at: now_secs(),
            finished_at: None,
            log: String::new(),
            stage: Some("stage_waiting".to_string()),
            progress: None,
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct JobView {
    status: JobStatus,
    started_at: u64,
    finished_at: Option<u64>,
    /// Last few KB of script output; the full log stays in memory.
    log: String,
    stage: Option<String>,
    progress: Option<f32>,
}

#[derive(Debug, Serialize)]
pub struct ModelView {
    pub id: String,
    pub dir: String,
    pub name: String,
    pub description: String,
    pub size: String,
    pub languages: Vec<String>,
    pub capabilities: Vec<String>,
    /// Terms the weights are distributed under, when the catalog declares
    /// them.
    pub license: Option<License>,
    /// Physical memory the model needs, in GB.
    pub min_memory_gb: Option<f64>,
    /// Why the install button is disabled on this machine, when the
    /// catalog asks for more memory than it has.
    pub memory_short: Option<String>,
    /// What the model does; the Models page groups cards by it and offers
    /// a shortcut to the matching workspace.
    pub task: TaskKind,
    pub note: Option<String>,
    /// Set when the catalog excludes this model on the current OS; the
    /// UI shows it and disables the download.
    pub unsupported: Option<String>,
    pub installed: bool,
    /// When the install finished (engine.json mtime), in seconds since the
    /// epoch. The Transcribe page defaults to the newest model.
    pub installed_at: Option<u64>,
    /// Whether the engine is loaded right now.
    pub loaded: bool,
    /// Whether it keeps a resident child process (audio.cpp server).
    pub resident: bool,
    /// Resident memory of the model, when it can be read. Resident
    /// engines report their child process; in-process engines report the
    /// server's RSS.
    pub memory_bytes: Option<u64>,
    /// Set when the installed directory exists but cannot be used (old
    /// runner layout, unparsable manifest): the UI offers a reinstall.
    pub problem: Option<String>,
    /// The installer changed after this copy was installed, so the model
    /// may be missing fixes the current script would apply.
    pub update_available: bool,
    /// Whether a file baseline exists for "verify"; installs made before
    /// records existed have none.
    pub recorded: bool,
    pub engine_id: Option<String>,
    /// True for directories discovered on disk that have no catalog row
    /// (manual installs, or a model from a retired runner). Their card
    /// offers Delete instead of a catalog reinstall.
    pub manual: bool,
    pub job: Option<JobView>,
}

#[derive(Debug, Serialize)]
pub struct ModelList {
    pub models: Vec<ModelView>,
    pub models_dir: String,
    pub scripts_dir: Option<String>,
}

pub struct ModelService {
    /// Models directories, highest priority first. Installs write to the
    /// first; reads search all of them. Replaced live when the storage
    /// settings change.
    models_roots: RwLock<Vec<PathBuf>>,
    tools_root: RwLock<Option<PathBuf>>,
    scripts_dir: Option<PathBuf>,
    settings: Arc<SettingsStore>,
    manager: Arc<EngineManager>,
    jobs: Arc<Mutex<HashMap<String, Job>>>,
    /// One install at a time per installer script. Entries that share a
    /// script also share a weights directory or venv (Ming's four variants,
    /// Qwen's three), and two concurrent scripts corrupt each other's
    /// resumable `.part` files.
    install_locks: Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>>,
}

/// Clean the launcher's paths (they can contain `..`) and guarantee at
/// least one models root. Relative paths are shown as-is: the directory may
/// not exist yet, and `canonicalize` would fail on it.
fn normalize_roots(
    models_roots: Vec<PathBuf>,
    tools_root: Option<PathBuf>,
) -> (Vec<PathBuf>, Option<PathBuf>) {
    let mut models_roots: Vec<PathBuf> = models_roots
        .into_iter()
        .map(|root| clean_native(std::fs::canonicalize(&root).unwrap_or(root)))
        .collect();
    if models_roots.is_empty() {
        models_roots.push(PathBuf::from("models"));
    }
    let tools_root = tools_root.map(|p| clean_native(std::fs::canonicalize(&p).unwrap_or(p)));
    (models_roots, tools_root)
}

impl ModelService {
    pub fn new_multi(
        models_roots: Vec<PathBuf>,
        tools_root: Option<PathBuf>,
        scripts_dir: Option<PathBuf>,
        settings: Arc<SettingsStore>,
        manager: Arc<EngineManager>,
    ) -> Self {
        let (models_roots, tools_root) = normalize_roots(models_roots, tools_root);
        // Paths handed in by the desktop shell can contain `..`; show
        // clean paths in the UI and hand scripts a stable one.
        let scripts_dir = scripts_dir.map(|p| clean_native(std::fs::canonicalize(&p).unwrap_or(p)));
        Self {
            models_roots: RwLock::new(models_roots),
            tools_root: RwLock::new(tools_root),
            scripts_dir,
            settings,
            manager,
            jobs: Arc::new(Mutex::new(HashMap::new())),
            install_locks: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Replace the models and tools directories, e.g. after the user edits
    /// the storage settings. Installs already running keep the roots they
    /// captured when they started.
    pub fn set_roots(&self, models_roots: Vec<PathBuf>, tools_root: Option<PathBuf>) {
        let (models_roots, tools_root) = normalize_roots(models_roots, tools_root);
        *self
            .models_roots
            .write()
            .expect("models roots lock poisoned") = models_roots;
        *self.tools_root.write().expect("tools root lock poisoned") = tools_root;
    }

    /// The directory new installs are written to.
    fn write_root(&self) -> PathBuf {
        self.models_roots
            .read()
            .expect("models roots lock poisoned")[0]
            .clone()
    }

    /// First models directory containing `dir_name` (a catalog `dir` or an
    /// engine id), highest priority first.
    fn find_model_dir(&self, dir_name: &str) -> Option<PathBuf> {
        let roots = self
            .models_roots
            .read()
            .expect("models roots lock poisoned");
        roots
            .iter()
            .map(|root| root.join(dir_name))
            .find(|dir| dir.is_dir())
    }

    pub fn list(&self, lang: &str) -> ModelList {
        let engines = self.manager.list();
        let by_id: HashMap<String, EngineInfo> = engines
            .iter()
            .cloned()
            .map(|engine| (engine.id.clone(), engine))
            .collect();
        // A loaded engine without a child process runs inside this server,
        // so its memory is the server's RSS.
        let server_rss = crate::system::server_rss();
        let memory = |engine: &EngineInfo| -> Option<u64> {
            if !engine.loaded {
                return None;
            }
            match engine.pid {
                Some(pid) => crate::system::rss_bytes(pid),
                None => server_rss,
            }
        };
        let jobs = self.jobs.lock().expect("jobs lock poisoned");
        let total_memory = crate::system::total_memory_bytes();
        let mut models: Vec<ModelView> = Vec::new();
        let mut known = Vec::new();

        for entry in catalog() {
            let dir = self.find_model_dir(&entry.dir);
            let manifest = dir.as_ref().map(|dir| dir.join("engine.json"));
            let has_manifest = manifest.as_ref().is_some_and(|path| path.is_file());
            let engine_id = manifest.as_ref().and_then(|path| read_engine_id(path));
            let installed = has_manifest
                || dir.as_ref().is_some_and(|dir| {
                    entry
                        .marker
                        .as_ref()
                        .is_some_and(|name| dir.join(name).is_file())
                });
            // Marker packs (voice cleanup) have no manifest by design; only
            // engine installs are checked for one.
            let problem = match &manifest {
                Some(path) if has_manifest => manifest_problem(path, lang),
                _ => None,
            };
            if let Some(id) = &engine_id {
                known.push(id.clone());
            } else if installed {
                known.push(entry.dir.clone());
            }
            let info = engine_id.as_ref().and_then(|id| by_id.get(id));
            // A record means this copy was installed by the server, and its
            // recipe hash tells whether the installer has moved on since.
            let record = dir.as_ref().and_then(|dir| read_install_record(dir));
            let recorded = record.is_some();
            let update_available = installed
                && record.as_ref().is_some_and(|record| {
                    self.scripts_dir
                        .as_ref()
                        .and_then(|scripts| script_sha256(&scripts.join(&entry.script)))
                        .is_some_and(|hash| hash != record.script_sha256)
                });
            models.push(ModelView {
                id: entry.id.clone(),
                dir: entry.dir.clone(),
                name: entry.name.clone(),
                description: entry.description.for_lang(lang).to_string(),
                size: entry.size.clone(),
                languages: entry.languages.clone(),
                capabilities: entry.capabilities.clone(),
                license: entry.license.clone(),
                min_memory_gb: entry.min_memory_gb,
                memory_short: memory_short(entry.min_memory_gb, total_memory, lang),
                task: entry.task(),
                note: entry
                    .note
                    .as_ref()
                    .map(|n| n.for_lang(lang).to_string())
                    .filter(|n| !n.is_empty()),
                unsupported: unsupported_here(entry, lang),
                installed,
                installed_at: manifest.as_deref().and_then(installed_at),
                loaded: info.is_some_and(|engine| engine.loaded),
                resident: info.is_some_and(|engine| engine.resident),
                memory_bytes: info.and_then(memory),
                problem,
                update_available,
                recorded,
                engine_id,
                manual: false,
                job: jobs.get(&entry.id).map(|job| JobView::localized(job, lang)),
            });
        }

        // Models placed manually (or shipped separately) still show up.
        for engine in engines {
            if engine.shadowed || known.contains(&engine.id) {
                continue;
            }
            let Some(dir) = self.find_model_dir(&engine.id) else {
                continue;
            };
            if !dir.join("engine.json").is_file() {
                continue;
            }
            let description = Localized::Translations {
                en: Some(
                    "Manually installed model (manifest from the model directory).".to_string(),
                ),
                zh: Some("手动安装的模型（manifest 来自模型目录）。".to_string()),
            };
            let memory_bytes = memory(&engine);
            models.push(ModelView {
                id: engine.id.clone(),
                dir: engine.id.clone(),
                name: engine.name,
                description: description.for_lang(lang).to_string(),
                size: String::new(),
                languages: engine.languages,
                capabilities: engine.capabilities,
                license: engine.license,
                min_memory_gb: None,
                memory_short: None,
                task: engine.task,
                note: None,
                unsupported: None,
                installed: true,
                installed_at: installed_at(&dir.join("engine.json")),
                loaded: engine.loaded,
                resident: engine.resident,
                memory_bytes,
                problem: manifest_problem(&dir.join("engine.json"), lang),
                // A manual install has no catalog installer to update to.
                update_available: false,
                recorded: dir.join(INSTALL_RECORD).is_file(),
                engine_id: Some(engine.id.clone()),
                manual: true,
                job: None,
            });
        }

        ModelList {
            models,
            models_dir: self.write_root().display().to_string(),
            scripts_dir: self.scripts_dir.as_ref().map(|p| p.display().to_string()),
        }
    }

    /// Start a download in the background. Progress is polled through
    /// `list()`; the engine registry is reloaded when the script exits 0.
    /// `force` re-runs the installer over a healthy copy, which is how the
    /// UI applies a model update or repairs a verified-damaged one.
    pub fn install(&self, id: &str, force: bool) -> Result<()> {
        let entry = catalog()
            .iter()
            .find(|e| e.id == id)
            .cloned()
            .ok_or_else(|| {
                CoreError::UserError(i18n::Message::new(Key::UnknownModel).arg("model", id))
            })?;

        // Some runtimes do not work on every OS; the catalog lists those
        // platforms so the UI can explain the refusal instead of letting
        // the user download a model that will crash.
        if entry
            .unsupported_on
            .iter()
            .any(|os| os == std::env::consts::OS)
        {
            return Err(CoreError::UserError(
                i18n::Message::new(Key::UnsupportedPlatform).arg("model", &entry.name),
            ));
        }

        // The UI disables the button; the API refuses too, so a direct
        // call cannot start a download that cannot fit in memory.
        if memory_short(
            entry.min_memory_gb,
            crate::system::total_memory_bytes(),
            "en",
        )
        .is_some()
        {
            return Err(CoreError::UserError(
                i18n::Message::new(Key::InsufficientMemory).arg("model", &entry.name),
            ));
        }

        let scripts = self
            .scripts_dir
            .as_ref()
            .ok_or_else(|| CoreError::UserError(i18n::Message::new(Key::ScriptsDirMissing)))?;
        let script = scripts.join(&entry.script);
        if !script.is_file() {
            return Err(CoreError::UserError(
                i18n::Message::new(Key::ScriptMissing).arg("path", script.display()),
            ));
        }

        // A healthy install is left alone; a broken/outdated one (e.g. the
        // VoxCPM2 layout from the retired llama.cpp runner) may be
        // reinstalled in place — the script rewrites engine.json.
        if let Some(dir) = self.find_model_dir(&entry.dir) {
            if force {
                // Release a loaded engine first: on Windows the installer
                // cannot replace files the running engine keeps open.
                if let Some(engine_id) = read_engine_id(&dir.join("engine.json")) {
                    self.manager.unload(&engine_id);
                }
            } else {
                let manifest_path = dir.join("engine.json");
                if manifest_path.is_file() && manifest_problem(&manifest_path, "en").is_none() {
                    return Err(CoreError::UserError(
                        i18n::Message::new(Key::AlreadyInstalled).arg("model", &entry.name),
                    ));
                }
            }
        }

        let cancel = {
            let mut jobs = self.jobs.lock().expect("jobs lock poisoned");
            if jobs
                .get(&entry.id)
                .is_some_and(|job| job.status == JobStatus::Running)
            {
                return Err(CoreError::UserError(i18n::Message::new(
                    Key::DownloadInProgress,
                )));
            }
            jobs.insert(entry.id.clone(), Job::running());
            jobs.get(&entry.id)
                .map(|job| job.cancel.clone())
                .expect("job was just inserted")
        };

        let jobs = self.jobs.clone();
        let settings = self.settings.clone();
        let manager = self.manager.clone();
        let models_root = self.write_root();
        let tools_root = self.tools_dir();
        let script_dir = scripts.clone();
        let entry_for_thread = entry.clone();
        // Variants that share an installer also share its weights/venv;
        // queue behind a running install instead of racing it.
        let install_lock = {
            let mut locks = self
                .install_locks
                .lock()
                .expect("install locks lock poisoned");
            locks.entry(entry.script.clone()).or_default().clone()
        };

        std::thread::Builder::new()
            .name(format!("install-{}", entry.id))
            .spawn(move || {
                run_install(
                    entry_for_thread,
                    script,
                    script_dir,
                    models_root,
                    tools_root,
                    jobs,
                    settings,
                    manager,
                    install_lock,
                    cancel,
                );
            })
            .map_err(|e| CoreError::Synth(format!("无法启动下载线程：{e}")))?;

        Ok(())
    }

    /// Ask a running install to stop. The install thread kills the script
    /// and its children as soon as it notices; the job then ends as
    /// `cancelled`. Returns whether an install was running.
    pub fn cancel(&self, id: &str) -> Result<bool> {
        let jobs = self.jobs.lock().expect("jobs lock poisoned");
        match jobs.get(id) {
            Some(job) if job.status == JobStatus::Running => {
                job.cancel.store(true, Ordering::SeqCst);
                Ok(true)
            }
            Some(_) => Ok(false),
            None => Err(CoreError::UserError(
                i18n::Message::new(Key::UnknownModel).arg("model", id),
            )),
        }
    }

    /// Check an installed model's files against the baseline recorded at
    /// install time. Stops (rather than starts a job): it only stats files.
    pub fn verify(&self, id: &str) -> Result<VerifyReport> {
        let (dir, name) = match catalog().iter().find(|entry| entry.id == id) {
            Some(entry) => match self.find_model_dir(&entry.dir) {
                Some(dir) => (dir, entry.name.clone()),
                None => {
                    return Err(CoreError::UserError(
                        i18n::Message::new(Key::ModelNotInstalled).arg("model", &entry.name),
                    ))
                }
            },
            // Manual installs are addressed by engine id.
            None => match self.model_dir(id) {
                Some(dir) => (dir, id.to_string()),
                None => {
                    return Err(CoreError::UserError(
                        i18n::Message::new(Key::UnknownModel).arg("model", id),
                    ))
                }
            },
        };
        let report = verify_install(&dir);
        tracing::debug!(
            model = %name,
            checked = report.checked,
            missing = report.missing.len(),
            changed = report.changed.len(),
            "verified model files"
        );
        Ok(report)
    }

    /// Delete an installed model. The engine is unloaded first, because a
    /// resident server keeps its files open and Windows refuses to remove
    /// them; then the whole model directory goes and the registry rescans.
    pub fn remove(&self, id: &str) -> Result<()> {
        let dir = self.model_dir(id).ok_or_else(|| {
            CoreError::UserError(i18n::Message::new(Key::UnknownModel).arg("model", id))
        })?;

        {
            let jobs = self.jobs.lock().expect("jobs lock poisoned");
            if jobs
                .get(id)
                .is_some_and(|job| job.status == JobStatus::Running)
            {
                return Err(CoreError::UserError(i18n::Message::new(
                    Key::DownloadInProgress,
                )));
            }
        }

        if let Some(engine_id) = read_engine_id(&dir.join("engine.json")) {
            self.manager.unload(&engine_id);
        }
        std::fs::remove_dir_all(&dir).map_err(|e| {
            CoreError::UserError(
                i18n::Message::new(Key::ModelDeleteFailed)
                    .arg("model", id)
                    .arg("error", e.to_string()),
            )
        })?;
        self.manager.reload()?;
        Ok(())
    }

    /// Engine ids the catalog excludes on this OS. They stay hidden from
    /// the engine list even when an older install is still on disk.
    pub fn hidden_engine_ids(&self) -> HashSet<String> {
        let mut hidden = HashSet::new();
        for entry in catalog() {
            if !entry
                .unsupported_on
                .iter()
                .any(|os| os == std::env::consts::OS)
            {
                continue;
            }
            hidden.insert(entry.id.clone());
            hidden.insert(entry.dir.clone());
            if let Some(dir) = self.find_model_dir(&entry.dir) {
                if let Some(id) = read_engine_id(&dir.join("engine.json")) {
                    hidden.insert(id);
                }
            }
        }
        hidden
    }

    /// The directory holding a model: the catalog's directory when the id
    /// is a catalog entry, otherwise the installed manifest that names it.
    fn model_dir(&self, id: &str) -> Option<PathBuf> {
        if let Some(entry) = catalog().iter().find(|e| e.id == id) {
            if let Some(dir) = self.find_model_dir(&entry.dir) {
                return Some(dir);
            }
        }
        let roots = self
            .models_roots
            .read()
            .expect("models roots lock poisoned");
        for root in roots.iter() {
            let entries = std::fs::read_dir(root).ok()?;
            for entry in entries.flatten() {
                let dir = entry.path();
                if !dir.is_dir() {
                    continue;
                }
                let name = entry.file_name();
                if name.to_string_lossy() == id && dir.join("engine.json").is_file() {
                    return Some(dir);
                }
                if read_engine_id(&dir.join("engine.json")).as_deref() == Some(id) {
                    return Some(dir);
                }
            }
        }
        None
    }

    pub fn reload(&self) -> Result<usize> {
        self.manager.reload()
    }

    pub fn models_dir(&self) -> PathBuf {
        self.write_root()
    }

    pub fn scripts_dir(&self) -> Option<&Path> {
        self.scripts_dir.as_deref()
    }

    pub fn tools_dir(&self) -> Option<PathBuf> {
        self.tools_root
            .read()
            .expect("tools root lock poisoned")
            .clone()
    }
}

impl JobView {
    /// Render a job for a UI language. A stage emitted as a script key
    /// (`stage_download_file name=… size=…`) is translated here; ad-hoc
    /// stage text is shown as-is.
    fn localized(job: &Job, lang: &str) -> Self {
        let lang = laverock_core::i18n::Lang::parse(lang);
        let stage = job.stage.as_deref().map(|stage| {
            laverock_core::i18n::message_from_marker(stage)
                .map(|message| message.render(lang))
                .unwrap_or_else(|| stage.to_string())
        });
        Self {
            status: job.status,
            started_at: job.started_at,
            finished_at: job.finished_at,
            log: tail(&job.log, LOG_TAIL),
            stage,
            progress: job.progress,
        }
    }
}

/// Windows: a job object holding every process the installer starts.
///
/// MSYS children are often recorded with a short-lived fork helper as
/// their Windows parent, so they fall outside the `taskkill /T` tree even
/// though they are descendants of the script. Assigning the script to a
/// job catches all of them, and closing the handle kills whatever is left
/// (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) — including a `curl` that would
/// otherwise keep writing into a pipe the server is draining.
#[cfg(windows)]
struct InstallJob(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl InstallJob {
    fn create() -> Option<Self> {
        use windows_sys::Win32::{
            Foundation::CloseHandle,
            System::JobObjects::{
                CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
                JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            },
        };
        unsafe {
            let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if handle.is_null() {
                return None;
            }
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let size = std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>();
            let ok = SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const core::ffi::c_void,
                size as u32,
            );
            if ok == 0 {
                CloseHandle(handle);
                return None;
            }
            Some(Self(handle))
        }
    }

    fn assign(&self, pid: u32) {
        use windows_sys::Win32::{
            Foundation::CloseHandle,
            System::{
                JobObjects::AssignProcessToJobObject,
                Threading::{OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE},
            },
        };
        unsafe {
            let process = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
            if process.is_null() {
                return;
            }
            let _ = AssignProcessToJobObject(self.0, process);
            CloseHandle(process);
        }
    }
}

#[cfg(windows)]
impl Drop for InstallJob {
    fn drop(&mut self) {
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
    }
}

#[allow(clippy::too_many_arguments)]
fn run_install(
    entry: CatalogEntry,
    script: PathBuf,
    script_dir: PathBuf,
    models_root: PathBuf,
    tools_root: Option<PathBuf>,
    jobs: Arc<Mutex<HashMap<String, Job>>>,
    settings: Arc<SettingsStore>,
    manager: Arc<EngineManager>,
    install_lock: Arc<Mutex<()>>,
    cancel: Arc<AtomicBool>,
) {
    // Queue behind the installer that shares this weights/venv directory,
    // but keep watching the cancel flag: a queued install must be
    // cancellable without waiting for the one ahead of it.
    let _guard = {
        let mut announced = false;
        loop {
            match install_lock.try_lock() {
                Ok(guard) => break guard,
                Err(std::sync::TryLockError::Poisoned(poisoned)) => break poisoned.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => {
                    if !announced {
                        set_progress(
                            &jobs,
                            &entry.id,
                            Some(Key::StageWaitingOther.id().to_string()),
                            None,
                        );
                        announced = true;
                    }
                    if cancel.load(Ordering::SeqCst) {
                        finish(
                            &jobs,
                            &entry.id,
                            JobStatus::Cancelled,
                            "\n安装已取消。\n".into(),
                        );
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
    };

    let settings = settings.get();
    // Discover the system proxy and its bypass list once, only when the
    // user asked to follow the system.
    let system = match settings.proxy_mode {
        ProxyMode::System => proxy::discover(),
        ProxyMode::Manual | ProxyMode::Direct => proxy::Discovery::default(),
    };
    let download_proxy = match settings.proxy_mode {
        ProxyMode::System => system.proxy.as_deref(),
        ProxyMode::Manual => Some(settings.proxy.as_str()).filter(|p| !p.is_empty()),
        ProxyMode::Direct => None,
    };

    // Windows no longer bundles PortableGit: the first install that needs a
    // shell fetches one into the tools directory (a downloaded copy, a
    // developer checkout or a user's Git for Windows is reused afterwards).
    let bash_home = tools_root
        .clone()
        .unwrap_or_else(|| script_dir.join("../.tools"));
    let shell = match resolve_bash(&script_dir, &bash_home) {
        Some(shell) => shell,
        None => match download_portable_git(&bash_home, &jobs, &entry.id, download_proxy) {
            Ok(shell) => shell,
            Err(e) => {
                append_log(&jobs, &entry.id, &format!("{e}\n"));
                BashShell::system()
            }
        },
    };
    let mut cmd = Command::new(&shell.program);
    // Script argv and the env vars the scripts consume must use the bash
    // path form (forward slashes): a verbatim/backslash path reaches
    // MSYS bash with its backslashes eaten as escapes.
    cmd.arg(bash_path(&script))
        .env("LAVEROCK_MODELS_DIR", bash_path(&models_root))
        .env("LAVEROCK_SCRIPTS_DIR", bash_path(&script_dir))
        // Let installers fetch the ONNX variant that suits *this* machine
        // (fp32 for a usable GPU or an x86 CPU without AVX2, INT8 otherwise).
        .env("LAVEROCK_ONNX_VARIANT", laverock_core::model_variant())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Pin the venv root when the workspace setting or launcher supplied
    // one; otherwise the scripts default to `<repo>/.tools`.
    if let Some(tools) = &tools_root {
        cmd.env("LAVEROCK_TOOLS_DIR", bash_path(tools));
    }
    // Bundled MinGit: make its bash/coreutils/curl visible to the script and
    // every process it spawns, without relying on the system PATH.
    if let Some(path) = shell.augmented_path() {
        cmd.env("PATH", path);
    }
    for (key, value) in &entry.env {
        cmd.env(key, value);
    }
    for (key, value) in settings.download_env(system.proxy.as_deref(), &system.bypass) {
        cmd.env(key, value);
    }
    if settings.proxy_mode == ProxyMode::Direct {
        // A proxy exported in the server's own environment would
        // otherwise be inherited by the script.
        for key in PROXY_VARS {
            cmd.env_remove(key);
        }
    }

    let network = match (&settings.proxy_mode, &system.proxy) {
        (ProxyMode::System, Some(addr)) => format!("跟随系统代理 {addr}"),
        (ProxyMode::System, None) => "直连（未检测到系统代理）".to_string(),
        (ProxyMode::Manual, _) => format!("手动代理 {}", settings.proxy),
        (ProxyMode::Direct, _) => "直连".to_string(),
    };
    append_log(&jobs, &entry.id, &format!("下载网络：{network}\n"));
    if shell.bundled {
        append_log(
            &jobs,
            &entry.id,
            "命令行环境：内置 MinGit（无需安装 Git for Windows / WSL）\n",
        );
    } else if shell.downloaded {
        append_log(
            &jobs,
            &entry.id,
            "命令行环境：便携 Git（首次安装时下载，无需安装 Git for Windows / WSL）\n",
        );
    }

    #[cfg(unix)]
    {
        // A process group of its own lets cancellation reach curl and the
        // other children the script started.
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    #[cfg(windows)]
    let install_job = InstallJob::create();

    hide_console(&mut cmd);
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            let hint = if cfg!(windows) {
                "（Windows 需要便携 Git 运行库，请检查网络后重试）"
            } else {
                ""
            };
            finish(
                &jobs,
                &entry.id,
                JobStatus::Failed,
                format!("无法启动下载脚本：{e} {hint}\n"),
            );
            return;
        }
    };

    // Join the job before the script can start more processes, so nothing
    // it spawns escapes a later cancellation.
    #[cfg(windows)]
    if let Some(job) = install_job.as_ref() {
        job.assign(child.id());
    }

    let mut pipes: Vec<Box<dyn Read + Send>> = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        pipes.push(Box::new(stdout));
    }
    if let Some(stderr) = child.stderr.take() {
        pipes.push(Box::new(stderr));
    }

    let mut readers = Vec::new();
    for pipe in pipes {
        let jobs = jobs.clone();
        let id = entry.id.clone();
        readers.push(std::thread::spawn(move || pump_pipe(pipe, &jobs, &id)));
    }

    let check: laverock_core::CancelCheck = {
        let cancel = cancel.clone();
        Arc::new(move || cancel.load(Ordering::SeqCst))
    };
    let control = RunControl {
        cancel: Some(check),
        // A multi-gigabyte download over a slow line may legitimately take
        // hours; the scripts' curl stall timeout catches a hung connection.
        timeout: None,
    };
    let status = wait_controlled(&mut child, &control);
    // Closing the job kills any process the tree kill could not see and
    // closes their inherited pipe handles, so the readers reach EOF.
    #[cfg(windows)]
    drop(install_job);
    for reader in readers {
        let _ = reader.join();
    }

    match status {
        Ok(Ended::Cancelled) => finish(
            &jobs,
            &entry.id,
            JobStatus::Cancelled,
            "\n安装已取消，未完成的下载会在下次安装时续传。\n".into(),
        ),
        Ok(Ended::TimedOut(_)) => finish(
            &jobs,
            &entry.id,
            JobStatus::Failed,
            "\n安装超时，已停止下载。\n".into(),
        ),
        Ok(Ended::Exited(status)) if status.success() => {
            set_progress(&jobs, &entry.id, Some("安装完成".to_string()), Some(100.0));
            append_log(&jobs, &entry.id, "\n安装完成。\n");
            // The record is what "verify" and "update available" compare
            // against; failing to write it must not fail the install.
            if let Err(e) = write_install_record(&entry, &script, &models_root) {
                append_log(
                    &jobs,
                    &entry.id,
                    &format!("无法写入安装记录（不影响使用）：{e}\n"),
                );
            }
            match manager.reload() {
                Ok(count) => append_log(
                    &jobs,
                    &entry.id,
                    &format!("引擎注册表已刷新，共 {count} 个引擎。\n"),
                ),
                Err(e) => append_log(
                    &jobs,
                    &entry.id,
                    &format!("引擎刷新失败（重启服务即可）：{e}\n"),
                ),
            }
            finish(&jobs, &entry.id, JobStatus::Done, String::new());
        }
        Ok(Ended::Exited(status)) => finish(
            &jobs,
            &entry.id,
            JobStatus::Failed,
            format!("\n安装失败，退出码 {:?}。\n", status.code()),
        ),
        Err(e) => finish(
            &jobs,
            &entry.id,
            JobStatus::Failed,
            format!("\n等待下载进程失败：{e}\n"),
        ),
    }
}

fn finish(jobs: &Arc<Mutex<HashMap<String, Job>>>, id: &str, status: JobStatus, extra: String) {
    let mut jobs = jobs.lock().expect("jobs lock poisoned");
    if let Some(job) = jobs.get_mut(id) {
        if !extra.is_empty() {
            push_bounded(&mut job.log, &extra);
        }
        job.status = status;
        job.finished_at = Some(now_secs());
    }
}

fn append_log(jobs: &Arc<Mutex<HashMap<String, Job>>>, id: &str, chunk: &str) {
    let mut jobs = jobs.lock().expect("jobs lock poisoned");
    if let Some(job) = jobs.get_mut(id) {
        push_bounded(&mut job.log, chunk);
    }
}

fn set_progress(
    jobs: &Arc<Mutex<HashMap<String, Job>>>,
    id: &str,
    stage: Option<String>,
    progress: Option<f32>,
) {
    let mut jobs = jobs.lock().expect("jobs lock poisoned");
    if let Some(job) = jobs.get_mut(id) {
        if stage.is_some() {
            job.stage = stage;
        }
        if progress.is_some() {
            job.progress = progress.map(|p| p.clamp(0.0, 100.0));
        }
    }
}

/// Read one piped script output stream, splitting on both `\n` and `\r`
/// so both normal log lines and progress-meter redraws are handled.
fn pump_pipe(mut pipe: Box<dyn Read + Send>, jobs: &Arc<Mutex<HashMap<String, Job>>>, id: &str) {
    let mut pending = String::new();
    let mut buf = [0u8; 4096];
    loop {
        match pipe.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                pending.push_str(&String::from_utf8_lossy(&buf[..n]));
                while let Some(pos) = pending.find(['\n', '\r']) {
                    let cr = pending.as_bytes()[pos] == b'\r';
                    let line: String = pending.drain(..=pos).collect();
                    handle_output_line(jobs, id, &line, cr);
                }
                // Meters can emit many redraws; keep the buffer bounded if
                // a script never terminates a line.
                if pending.len() > 8192 {
                    handle_output_line(jobs, id, &std::mem::take(&mut pending), true);
                }
            }
        }
    }
    if !pending.trim().is_empty() {
        handle_output_line(jobs, id, &pending, false);
    }
}

fn handle_output_line(jobs: &Arc<Mutex<HashMap<String, Job>>>, id: &str, raw: &str, cr: bool) {
    let line = raw.trim_matches(['\n', '\r']);
    if let Some(rest) = line.strip_prefix("@@LV ") {
        let mut parts = rest.splitn(2, ' ');
        match (parts.next(), parts.next()) {
            (Some("stage"), Some(label)) if !label.trim().is_empty() => {
                set_progress(jobs, id, Some(label.trim().to_string()), None);
            }
            (Some("progress"), Some(value)) => {
                if let Ok(pct) = value.trim().parse::<f32>() {
                    set_progress(jobs, id, None, Some(pct));
                }
            }
            _ => {}
        }
        return;
    }

    if cr {
        // Progress meters (git/tqdm/pip) redraw with \r. Extract a
        // percentage when possible; drop meter-only redraws otherwise so
        // the visible log is not flooded with control garbage.
        if let Some(pct) = parse_meter(line) {
            set_progress(jobs, id, None, Some(pct));
        } else if looks_like_meter(line) {
            // Not worth logging.
        } else if !line.trim().is_empty() {
            append_log(jobs, id, line);
            append_log(jobs, id, "\n");
        }
    } else if !line.is_empty() {
        append_log(jobs, id, line);
        append_log(jobs, id, "\n");
    }
}

/// Find the first `NN%` / `NN.N%` token in a progress-meter redraw.
fn parse_meter(line: &str) -> Option<f32> {
    let bytes = line.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b != b'%' {
            continue;
        }
        let mut j = i;
        while j > 0 && (bytes[j - 1].is_ascii_digit() || bytes[j - 1] == b'.') {
            j -= 1;
        }
        if j < i {
            if let Ok(value) = line[j..i].parse::<f32>() {
                if (0.0..=100.0).contains(&value) {
                    return Some(value);
                }
            }
        }
    }
    None
}

/// Whether a CR-terminated line is meter-only noise (bar redraws without
/// a percentage token). Percent-bearing redraws are caught by
/// [`parse_meter`] before this runs.
fn looks_like_meter(line: &str) -> bool {
    let t = line.trim();
    if t.is_empty() {
        return true;
    }
    const BARS: [char; 11] = ['█', '▏', '▎', '▍', '▌', '▋', '▊', '▉', '▇', '#', '='];
    let bar_count = t.chars().filter(|c| BARS.contains(c)).count();
    bar_count > 0 && bar_count * 2 >= t.chars().count()
}

fn push_bounded(log: &mut String, chunk: &str) {
    log.push_str(chunk);
    if log.len() > LOG_LIMIT {
        let mut cut = log.len() - LOG_LIMIT;
        while !log.is_char_boundary(cut) {
            cut += 1;
        }
        log.drain(..cut);
    }
}

fn tail(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_string();
    }
    let mut start = text.len() - limit;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_string()
}

fn read_engine_id(manifest: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(manifest).ok()?;
    let parsed: serde_json::Value = serde_json::from_str(&raw).ok()?;
    parsed
        .get("id")?
        .as_str()
        .map(std::string::ToString::to_string)
}

/// Install time from the manifest mtime, for "newest installed" defaults.
fn installed_at(manifest: &Path) -> Option<u64> {
    std::fs::metadata(manifest)
        .and_then(|m| m.modified())
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

/// Hex SHA-256 of a file; `None` when it cannot be read.
fn script_sha256(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    Some(format!("{:x}", Sha256::digest(bytes)))
}

/// Read the record a server install left in `dir`, if any. A record from a
/// newer server (unsupported schema) is treated as absent.
fn read_install_record(dir: &Path) -> Option<InstallRecord> {
    let raw = std::fs::read_to_string(dir.join(INSTALL_RECORD)).ok()?;
    let record: InstallRecord = serde_json::from_str(&raw).ok()?;
    (record.version <= record_version()).then_some(record)
}

/// Write the install record: every file the installer left, its size, and
/// the installer's hash. Called once, after the script exited 0.
fn write_install_record(entry: &CatalogEntry, script: &Path, models_root: &Path) -> Result<()> {
    let dir = models_root.join(&entry.dir);
    if !dir.is_dir() {
        return Ok(());
    }
    let Some(script_sha256) = script_sha256(script) else {
        return Ok(());
    };
    let record = InstallRecord {
        version: record_version(),
        script: entry.script.clone(),
        script_sha256,
        installed_at: now_secs(),
        files: collect_model_files(&dir),
    };
    let encoded = serde_json::to_vec_pretty(&record)
        .map_err(|e| CoreError::Synth(format!("无法编码安装记录：{e}")))?;
    let path = dir.join(INSTALL_RECORD);
    let tmp = dir.join(format!("{INSTALL_RECORD}.tmp-{}", std::process::id()));
    std::fs::write(&tmp, encoded)
        .and_then(|_| std::fs::rename(&tmp, &path))
        .map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            CoreError::Synth(format!("无法写入安装记录：{e}"))
        })
}

/// Relative path -> size for every file under a model directory, excluding
/// the record itself. Paths use `/` on every platform so a record written
/// on one OS stays readable on another.
fn collect_model_files(root: &Path) -> BTreeMap<String, u64> {
    fn walk(base: &Path, dir: &Path, files: &mut BTreeMap<String, u64>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                walk(base, &path, files);
            } else if meta.is_file() {
                let Ok(rel) = path.strip_prefix(base) else {
                    continue;
                };
                let rel = rel.to_string_lossy().replace('\\', "/");
                if rel != INSTALL_RECORD {
                    files.insert(rel, meta.len());
                }
            }
        }
    }
    let mut files = BTreeMap::new();
    walk(root, root, &mut files);
    files
}

/// Compare a model directory with its record. Without a record the check
/// cannot claim completeness; the caller tells the user to reinstall.
fn verify_install(dir: &Path) -> VerifyReport {
    let Some(record) = read_install_record(dir) else {
        return VerifyReport {
            recorded: false,
            ok: true,
            checked: 0,
            missing: Vec::new(),
            changed: Vec::new(),
        };
    };
    let mut missing = Vec::new();
    let mut changed = Vec::new();
    for (rel, size) in &record.files {
        match std::fs::metadata(dir.join(rel)) {
            Ok(meta) if meta.is_file() && meta.len() == *size => {}
            Ok(meta) if meta.is_file() => changed.push(rel.clone()),
            Ok(_) => changed.push(rel.clone()),
            Err(_) => missing.push(rel.clone()),
        }
    }
    VerifyReport {
        recorded: true,
        ok: missing.is_empty() && changed.is_empty(),
        checked: record.files.len(),
        missing,
        changed,
    }
}

/// Why the catalog excludes this model on the current OS, if it does.
fn unsupported_here(entry: &CatalogEntry, lang: &str) -> Option<String> {
    if !entry
        .unsupported_on
        .iter()
        .any(|os| os == std::env::consts::OS)
    {
        return None;
    }
    Some(
        i18n::Message::new(Key::UnsupportedPlatform)
            .arg("model", &entry.name)
            .render(laverock_core::i18n::Lang::parse(lang)),
    )
}

/// Why this machine cannot install the model, when the catalog asks for
/// more memory than it reports. An unreadable total never blocks an
/// install.
fn memory_short(min_gb: Option<f64>, total: Option<u64>, lang: &str) -> Option<String> {
    let (min_gb, total) = (min_gb?, total?);
    let have = total as f64 / (1024.0 * 1024.0 * 1024.0);
    if have >= min_gb {
        return None;
    }
    Some(match lang {
        "en" => {
            format!("Needs about {min_gb:.0} GB of memory; this computer reports {have:.0} GB.")
        }
        _ => format!("需要约 {min_gb:.0} GB 内存；本机约 {have:.0} GB。"),
    })
}

/// Why an installed directory is unusable, if it is. An unparsable
/// manifest counts: the engine never registers in that case, so the
/// model page must offer a reinstall rather than claiming it is fine.
fn manifest_problem(manifest: &Path, lang: &str) -> Option<String> {
    let raw = match std::fs::read_to_string(manifest) {
        Ok(raw) => raw,
        Err(e) => {
            return Some(match lang {
                "en" => format!("cannot read engine.json: {e}"),
                _ => format!("读取 engine.json 失败：{e}"),
            })
        }
    };
    match serde_json::from_str::<laverock_core::Manifest>(&raw) {
        Ok(m) => m
            .problem()
            .map(|p| p.for_lang(lang).to_string())
            .or_else(|| kokoro_fp32_problem(&m, manifest, lang)),
        Err(e) => Some(match lang {
            "en" => format!("engine.json cannot be parsed: {e}"),
            _ => format!("engine.json 无法解析：{e}"),
        }),
    }
}

/// A Kokoro install that only has the INT8 file on a machine that runs the
/// fp32 export faster still works, but the Models page should offer the
/// reinstall that fetches the faster file instead of hiding the option.
fn kokoro_fp32_problem(
    manifest: &laverock_core::Manifest,
    path: &Path,
    lang: &str,
) -> Option<String> {
    let kokoro = manifest.kokoro.as_ref()?;
    if laverock_core::model_variant() != "fp32" {
        return None;
    }
    let installed = kokoro
        .model_fp32
        .as_deref()
        .zip(path.parent())
        .is_some_and(|(rel, dir)| dir.join(rel).is_file());
    if installed {
        return None;
    }
    Some(i18n::Message::new(Key::KokoroFp32Missing).render(laverock_core::i18n::Lang::parse(lang)))
}

fn catalog() -> &'static [CatalogEntry] {
    use std::sync::OnceLock;
    static CATALOG: OnceLock<Vec<CatalogEntry>> = OnceLock::new();
    CATALOG.get_or_init(|| {
        serde_json::from_str(include_str!("../assets/catalog.json")).expect("valid model catalog")
    })
}

/// Catalog blurb for an installed engine, keyed by its model directory
/// (the engine id). `/api/engines` uses this because its manifests do not
/// repeat the text and paired LAN clients cannot read the desktop-only
/// catalog route.
pub fn engine_description(engine_id: &str) -> Option<Localized> {
    catalog()
        .iter()
        .find(|entry| entry.dir == engine_id || entry.id == engine_id)
        .map(|entry| entry.description.clone())
}

/// Locate the repository's `scripts/` directory. Explicit environment
/// first, then the working directory (development), then beside the
/// binary and in the macOS/Windows app resource directories.
pub fn resolve_scripts_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("LAVEROCK_SCRIPTS_DIR") {
        let dir = PathBuf::from(dir);
        if dir.is_dir() {
            return Some(dir);
        }
    }

    let mut candidates = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("scripts"));
        candidates.push(cwd.join("../../scripts"));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("scripts"));
            candidates.push(dir.join("../Resources/scripts"));
            candidates.push(dir.join("../../scripts"));
        }
    }
    candidates.into_iter().find(|dir| dir.is_dir())
}

/// The POSIX shell used to run `download-*.sh`. On Windows the packaged
/// build no longer carries PortableGit: the first install that needs a shell
/// fetches one into the tools directory, so the installer stays small. A
/// developer checkout, a user's Git for Windows and `LAVEROCK_BASH` are
/// reused when present.
struct BashShell {
    program: PathBuf,
    /// MinGit bin directories to prepend to PATH (bash, coreutils, curl…).
    prepend_path: Vec<PathBuf>,
    /// Shipped with the checkout/bundle (developer builds).
    bundled: bool,
    /// Fetched on first use into the tools directory.
    downloaded: bool,
}

impl BashShell {
    fn system() -> Self {
        Self {
            program: PathBuf::from("bash"),
            prepend_path: Vec::new(),
            bundled: false,
            downloaded: false,
        }
    }

    /// PATH with the MinGit bin directories in front, if any.
    fn augmented_path(&self) -> Option<std::ffi::OsString> {
        if self.prepend_path.is_empty() {
            return None;
        }
        let mut entries = self.prepend_path.clone();
        if let Some(cur) = std::env::var_os("PATH") {
            entries.extend(std::env::split_paths(&cur));
        }
        std::env::join_paths(entries).ok()
    }
}

/// `std::fs::canonicalize` returns verbatim paths on Windows
/// (`\\?\C:\…`). Neither the Win32 PATH search nor MSYS bash accepts that
/// prefix (bash's command-line parsing eats the backslashes as escapes and
/// reports `\?C:…: No such file or directory`), so strip it back to the
/// plain `C:\…` form. Verbatim UNC paths (`\\?\UNC\server\share`) become
/// `\\server\share`.
#[cfg(windows)]
fn clean_native(path: PathBuf) -> PathBuf {
    let Some(rest) = path.to_str() else {
        return path;
    };
    if let Some(unc) = rest.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{unc}"));
    }
    match rest.strip_prefix(r"\\?\") {
        Some(rest) => PathBuf::from(rest),
        None => path,
    }
}

#[cfg(not(windows))]
fn clean_native(path: PathBuf) -> PathBuf {
    path
}

/// Path form handed to MSYS bash: drive letter with forward slashes
/// (`E:/workspace/…`). Backslashes in argv or env values reach bash mangled
/// (treated as escape characters), while forward slashes are accepted by
/// both bash/coreutils and the native Windows python the scripts spawn.
#[cfg(windows)]
fn bash_path(path: &Path) -> std::ffi::OsString {
    let cleaned = clean_native(path.to_path_buf());
    std::ffi::OsString::from(cleaned.to_string_lossy().replace('\\', "/"))
}

#[cfg(not(windows))]
fn bash_path(path: &Path) -> std::ffi::OsString {
    path.as_os_str().to_os_string()
}

fn resolve_bash(scripts_dir: &Path, tools_dir: &Path) -> Option<BashShell> {
    if let Some(p) = std::env::var_os("LAVEROCK_BASH") {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Some(BashShell {
                program: p,
                prepend_path: Vec::new(),
                bundled: false,
                downloaded: false,
            });
        }
    }

    if cfg!(windows) {
        let roots = {
            let mut roots = vec![
                (scripts_dir.join("../mingit"), true, false), // packaged resource, sibling of scripts/
                (scripts_dir.join("mingit"), true, false),
                (
                    scripts_dir.join("../crates/laverock-desktop/mingit"),
                    true,
                    false,
                ), // developer checkout
                (tools_dir.join("mingit"), false, true), // fetched on first use
            ];
            if let Ok(exe) = std::env::current_exe() {
                if let Some(dir) = exe.parent() {
                    roots.push((dir.join("mingit"), true, false));
                    roots.push((dir.join("../mingit"), true, false));
                }
            }
            // A user's own Git for Windows is preferred over a bare `bash`:
            // on a machine without Git that name resolves to the WSL launcher
            // in System32, which fails before the script's first line.
            roots.extend(
                git_install_roots()
                    .into_iter()
                    .map(|root| (root, false, false)),
            );
            roots
        };
        for (root, bundled, downloaded) in roots {
            if bash_root_usable(&root) {
                return Some(bash_shell_from(root, bundled, downloaded));
            }
        }
        // Nothing usable yet; the caller may download PortableGit.
        return None;
    }

    Some(BashShell::system())
}

/// A PortableGit root is only usable when the real shell is there too:
/// `bin/bash.exe` is the MSYS launcher and execs `usr/bin/bash.exe`. A tree
/// left by an interrupted copy/extract can have the launcher but not the
/// shell, so checking only `bin/bash.exe` would reuse a broken runtime.
fn bash_root_usable(root: &Path) -> bool {
    root.join("bin/bash.exe").is_file() && root.join("usr/bin/bash.exe").is_file()
}

/// Build the shell handle for a PortableGit/MSYS root, resolving `..` so the
/// PATH entries we hand to children are real. `clean_native` drops
/// canonicalize's `\\?\` prefix, which neither the Win32 PATH search nor bash
/// accepts.
fn bash_shell_from(root: PathBuf, bundled: bool, downloaded: bool) -> BashShell {
    let root = clean_native(std::fs::canonicalize(&root).unwrap_or(root));
    // PortableGit 2.56 ships its mingw tools under ucrt64/, not the older
    // mingw64/; curl/git live in ucrt64/bin. A user's Git for Windows still
    // uses mingw64/.
    let prepend_path = vec![
        root.join("bin"),
        root.join("usr/bin"),
        root.join("mingw64/bin"),
        root.join("ucrt64/bin"),
    ];
    let bash = root.join("bin/bash.exe");
    BashShell {
        program: clean_native(std::fs::canonicalize(&bash).unwrap_or(bash)),
        prepend_path,
        bundled,
        downloaded,
    }
}

/// Git for Windows release used for the on-demand shell.
///
/// The slimmer "MinGit" artifacts (as of Git 2.56) no longer contain bash,
/// curl or tar, so this pins the full PortableGit self-extracting 7z. Its
/// silent switches are `-y` (assume yes) and `-o<dir>` (no space before the
/// path).
const PORTABLE_GIT_VERSION: &str = "2.56.1";
/// SHA-256 of the PortableGit assets we may execute, preferred first. The
/// `.windows.N` suffix is bumped in place by the upstream release, so each
/// revision is pinned separately; a download that does not match is never
/// run.
const PORTABLE_GIT_SHA256: &[(u32, &str)] = &[
    (
        2,
        "61c3b2828a05e801c8b0f70abfd6df3d8af8c25dfd117d96aadb28f6f326f391",
    ),
    (
        1,
        "9dd04a608ceb5f6ab32a73709e0ecb159d211da71b697c45ff81f6dd0c6b49c7",
    ),
];

fn portable_git_asset(version: &str, n: u32) -> String {
    let suffix = if n == 1 {
        String::new()
    } else {
        format!(".{n}")
    };
    format!("PortableGit-{version}{suffix}-64-bit.7z.exe")
}

fn portable_git_url(version: &str, n: u32) -> String {
    format!(
        "https://github.com/git-for-windows/git/releases/download/v{version}.windows.{n}/{}",
        portable_git_asset(version, n)
    )
}

/// Fetch PortableGit into `<tools>/mingit` and return the shell for it.
///
/// Called from an install job on Windows when no shell was found. Progress
/// and failures go to that job; a failure leaves the old fallback (system
/// `bash`) in place, so the install still reports the usual error.
fn download_portable_git(
    tools_dir: &Path,
    jobs: &Arc<Mutex<HashMap<String, Job>>>,
    id: &str,
    proxy: Option<&str>,
) -> std::result::Result<BashShell, String> {
    if !cfg!(windows) {
        return Err("便携 Git 只在 Windows 上需要".to_string());
    }
    let dest = tools_dir.join("mingit");
    if bash_root_usable(&dest) {
        return Ok(bash_shell_from(dest, false, true));
    }

    std::fs::create_dir_all(tools_dir).map_err(|e| format!("无法创建工具目录：{e}"))?;
    let downloads = tools_dir.join(".downloads");
    std::fs::create_dir_all(&downloads).map_err(|e| format!("无法创建下载目录：{e}"))?;
    let archive = downloads.join("PortableGit.7z.exe");
    let _ = std::fs::remove_file(&archive);

    // The pinned release first, then older `.windows.N` revisions (Git for
    // Windows bumps that suffix in place). LAVEROCK_MINGIT_URL points the
    // download at a mirror; it must serve one of the pinned assets, or name
    // its own SHA-256 in LAVEROCK_MINGIT_SHA256.
    let candidates: Vec<(String, Vec<String>)> = match std::env::var("LAVEROCK_MINGIT_URL") {
        Ok(url) if !url.trim().is_empty() => {
            let expected = match std::env::var("LAVEROCK_MINGIT_SHA256") {
                Ok(hash) if !hash.trim().is_empty() => vec![hash.trim().to_ascii_lowercase()],
                _ => PORTABLE_GIT_SHA256
                    .iter()
                    .map(|(_, hash)| hash.to_string())
                    .collect(),
            };
            vec![(url.trim().to_string(), expected)]
        }
        _ => PORTABLE_GIT_SHA256
            .iter()
            .map(|(n, hash)| {
                (
                    portable_git_url(PORTABLE_GIT_VERSION, *n),
                    vec![hash.to_string()],
                )
            })
            .collect(),
    };

    append_log(
        jobs,
        id,
        "首次安装需要便携 Git 运行库，正在下载（约 70 MB）…\n",
    );
    set_progress(
        jobs,
        id,
        Some(Key::StageFetchMinigit.id().to_string()),
        Some(0.0),
    );
    let mut fetched = false;
    let mut last_error = String::new();
    for (url, expected) in &candidates {
        match fetch_to_file(url, &archive, jobs, id, proxy, expected) {
            Ok(()) => {
                fetched = true;
                break;
            }
            Err(e) => {
                last_error = format!("{url}: {e}");
                append_log(jobs, id, &format!("下载失败（{e}），尝试备用地址…\n"));
                let _ = std::fs::remove_file(&archive);
            }
        }
    }
    if !fetched {
        return Err(format!("无法下载便携 Git：{last_error}"));
    }

    set_progress(
        jobs,
        id,
        Some(Key::StageExtractMinigit.id().to_string()),
        None,
    );
    append_log(jobs, id, "解压便携 Git…\n");
    if dest.exists() {
        let _ = std::fs::remove_dir_all(&dest);
    }
    std::fs::create_dir_all(&dest).map_err(|e| format!("无法创建便携 Git 目录：{e}"))?;
    let mut cmd = Command::new(&archive);
    cmd.arg("-y")
        .arg(format!("-o{}", clean_native(dest.clone()).display()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    hide_console(&mut cmd);
    let status = cmd
        .status()
        .map_err(|e| format!("无法运行便携 Git 解压器：{e}"));
    let code = match status {
        Ok(status) => status.code(),
        Err(e) => {
            let _ = std::fs::remove_dir_all(&dest);
            return Err(e);
        }
    };
    // The self-extractor unpacks without printing; give the files a moment to
    // settle before deciding it failed. The launcher alone is not enough:
    // without usr/bin/bash.exe it cannot start a shell.
    for _ in 0..60 {
        if bash_root_usable(&dest) {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    if !bash_root_usable(&dest) {
        let _ = std::fs::remove_dir_all(&dest);
        return Err(format!("便携 Git 解压失败（退出码 {code:?}）"));
    }
    let _ = std::fs::remove_file(&archive);

    append_log(jobs, id, "便携 Git 已就绪。\n");
    Ok(bash_shell_from(dest, false, true))
}

/// Normalize a proxy address for `ureq`. A bare `host:port` is an HTTP
/// proxy; `socks5h://` means SOCKS5 with remote DNS, which ureq spells
/// `socks5://` (it always sends the hostname to the proxy).
pub(crate) fn normalize_proxy(proxy: &str) -> String {
    let proxy = proxy.trim();
    match proxy.find("://") {
        Some(end) => {
            let (scheme, rest) = proxy.split_at(end + 3);
            if scheme.eq_ignore_ascii_case("socks5h://") {
                format!("socks5://{rest}")
            } else {
                proxy.to_string()
            }
        }
        None => format!("http://{proxy}"),
    }
}

/// Stream one URL into `dest`, updating the job's progress from the
/// Content-Length when the server sends one. The bytes must hash to one of
/// `expected`; a mismatch is an error, so the caller never runs a tampered
/// executable.
fn fetch_to_file(
    url: &str,
    dest: &Path,
    jobs: &Arc<Mutex<HashMap<String, Job>>>,
    id: &str,
    proxy: Option<&str>,
    expected: &[String],
) -> std::result::Result<(), String> {
    let mut builder = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(20))
        .timeout_read(Duration::from_secs(60));
    if let Some(proxy) = proxy {
        let proxy = normalize_proxy(proxy);
        builder =
            builder.proxy(ureq::Proxy::new(&proxy).map_err(|e| format!("代理地址无效：{e}"))?);
    }
    let agent = builder.build();

    let response = agent
        .get(url)
        .call()
        .map_err(|e| format!("无法连接下载地址：{e}"))?;
    let total = response
        .header("Content-Length")
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|total| *total > 0);
    let mut reader = response.into_reader();
    let file =
        std::fs::File::create(dest).map_err(|e| format!("无法写入 {}：{e}", dest.display()))?;
    let mut file = std::io::BufWriter::new(file);
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut got = 0u64;
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("下载中断：{e}"))?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])
            .map_err(|e| format!("写入下载文件失败：{e}"))?;
        hasher.update(&buf[..n]);
        got += n as u64;
        if let Some(total) = total {
            let percent = (got as f64 / total as f64 * 100.0).min(100.0) as f32;
            set_progress(
                jobs,
                id,
                Some(Key::StageFetchMinigit.id().to_string()),
                Some(percent),
            );
        }
    }
    file.flush().map_err(|e| format!("写入下载文件失败：{e}"))?;
    if let Some(total) = total {
        if got != total {
            return Err(format!("下载不完整（{got}/{total} 字节）"));
        }
    }
    let digest = format!("{:x}", hasher.finalize());
    if !expected
        .iter()
        .any(|hash| hash.eq_ignore_ascii_case(&digest))
    {
        return Err(format!("文件校验失败（sha256 {digest}），已丢弃，未执行"));
    }
    Ok(())
}

/// Install roots of a Git for Windows the user already has: PATH entries for
/// its `cmd`/`bin` directory, plus the usual install locations.
#[cfg(windows)]
fn git_install_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            // System32's `bash.exe` is the WSL launcher, not a shell that can
            // run these scripts.
            let text = dir.to_string_lossy().to_ascii_lowercase();
            if text.contains(r"\windows\system32") || text.contains(r"\windows\syswow64") {
                continue;
            }
            let name = dir
                .file_name()
                .map(|name| name.to_string_lossy().to_ascii_lowercase());
            if matches!(name.as_deref(), Some("cmd") | Some("bin")) {
                if let Some(root) = dir.parent() {
                    roots.push(root.to_path_buf());
                }
            }
        }
    }
    for var in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(dir) = std::env::var_os(var) {
            roots.push(PathBuf::from(dir).join("Git"));
        }
    }
    if let Some(dir) = std::env::var_os("LOCALAPPDATA") {
        roots.push(PathBuf::from(dir).join("Programs").join("Git"));
    }
    roots
}

#[cfg(not(windows))]
fn git_install_roots() -> Vec<PathBuf> {
    Vec::new()
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_gate_explains_a_short_machine() {
        assert_eq!(memory_short(None, Some(64 << 30), "en"), None);
        assert_eq!(memory_short(Some(16.0), None, "en"), None);
        assert_eq!(memory_short(Some(16.0), Some(64 << 30), "en"), None);
        let msg = memory_short(Some(16.0), Some(8 << 30), "en").expect("short");
        assert!(msg.contains("16") && msg.contains("8"), "{msg}");
        assert!(memory_short(Some(16.0), Some(8 << 30), "zh")
            .unwrap()
            .contains("内存"));
    }

    #[test]
    fn portable_git_hashes_are_sha256() {
        for (n, hash) in PORTABLE_GIT_SHA256 {
            assert_eq!(hash.len(), 64, "asset {n}");
            assert!(
                hash.chars()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
                "asset {n} hash should be lowercase hex"
            );
        }
    }

    #[test]
    fn a_download_must_match_the_pinned_hash() {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;

        let body = b"portable git bytes".to_vec();
        let right = vec![format!("{:x}", Sha256::digest(&body))];
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0u8; 1024];
                let _ = stream.read(&mut request);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                stream.write_all(response.as_bytes()).unwrap();
                stream.write_all(&body).unwrap();
            }
        });

        let jobs = Arc::new(Mutex::new(HashMap::new()));
        let dir = std::env::temp_dir().join(format!("laverock-fetch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("archive.bin");
        let url = format!("http://{addr}/PortableGit.exe");

        let wrong = vec!["0".repeat(64)];
        let error = fetch_to_file(&url, &dest, &jobs, "test", None, &wrong).unwrap_err();
        assert!(error.contains("校验失败"), "{error}");

        fetch_to_file(&url, &dest, &jobs, "test", None, &right).expect("matching hash");

        server.join().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn portable_git_asset_names_match_git_for_windows_releases() {
        // v2.56.1.windows.2 -> PortableGit-2.56.1.2-64-bit.7z.exe
        assert_eq!(
            portable_git_asset("2.56.1", 2),
            "PortableGit-2.56.1.2-64-bit.7z.exe"
        );
        // v2.56.1.windows.1 -> PortableGit-2.56.1-64-bit.7z.exe
        assert_eq!(
            portable_git_asset("2.56.1", 1),
            "PortableGit-2.56.1-64-bit.7z.exe"
        );
        assert_eq!(
            portable_git_url("2.56.1", 2),
            "https://github.com/git-for-windows/git/releases/download/\
             v2.56.1.windows.2/PortableGit-2.56.1.2-64-bit.7z.exe"
        );
    }

    #[test]
    fn proxy_addresses_are_normalized_for_ureq() {
        assert_eq!(normalize_proxy("127.0.0.1:10808"), "http://127.0.0.1:10808");
        assert_eq!(
            normalize_proxy("http://127.0.0.1:10808"),
            "http://127.0.0.1:10808"
        );
        assert_eq!(
            normalize_proxy("socks5://127.0.0.1:1080"),
            "socks5://127.0.0.1:1080"
        );
        // ureq spells remote-DNS SOCKS5 as plain socks5.
        assert_eq!(
            normalize_proxy("socks5h://127.0.0.1:1080"),
            "socks5://127.0.0.1:1080"
        );
        assert_eq!(
            normalize_proxy("SOCKS5H://127.0.0.1:1080"),
            "socks5://127.0.0.1:1080"
        );
        assert_eq!(
            normalize_proxy("  socks5://10.0.0.1:1080  "),
            "socks5://10.0.0.1:1080"
        );
    }

    #[test]
    fn catalog_is_valid() {
        let entries = catalog();
        assert!(entries.len() >= 3);
        for entry in entries {
            assert!(!entry.id.is_empty());
            assert!(!entry.dir.is_empty());
            assert!(entry.script.ends_with(".sh"));
        }
    }

    #[test]
    fn catalog_tasks_match_their_workflows() {
        let task = |id: &str| {
            catalog()
                .iter()
                .find(|e| e.id == id)
                .unwrap_or_else(|| panic!("{id} is cataloged"))
                .task()
        };
        assert_eq!(task("zipvoice"), TaskKind::Tts);
        assert_eq!(task("stt-sensevoice"), TaskKind::Asr);
        assert_eq!(task("ace-step"), TaskKind::Music);
        assert_eq!(task("enhance"), TaskKind::Process);
        // Every entry names its task explicitly so grouping never depends
        // on capability guessing.
        assert!(catalog().iter().all(|e| e.task.is_some()));
    }

    #[test]
    fn every_catalog_entry_has_a_description() {
        for entry in catalog() {
            assert!(
                !entry.description.is_empty(),
                "{} has no description",
                entry.id
            );
        }
        // Engine ids are model directory names, which is what /api/engines
        // passes in; short catalog ids work too.
        let by_dir = engine_description("sherpa-onnx-zipvoice-distill-int8-zh-en-emilia");
        let by_id = engine_description("zipvoice");
        assert!(by_dir.is_some());
        assert_eq!(by_dir, by_id);
        assert_eq!(engine_description("no-such-engine"), None);
    }

    #[test]
    fn catalog_installers_are_bundled() {
        // The packaged app runs installers from Contents/Resources/scripts,
        // so a catalog entry whose script is missing from the Tauri
        // resources fails on every install but the development checkout.
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../../laverock-desktop/tauri.conf.json"))
                .expect("valid tauri config");
        let bundled: Vec<&str> = conf["bundle"]["resources"]
            .as_object()
            .expect("bundle resources")
            .values()
            .filter_map(|value| value.as_str())
            .filter_map(|value| value.strip_prefix("scripts/"))
            .collect();
        for entry in catalog() {
            assert!(
                bundled.contains(&entry.script.as_str()),
                "{} installer {} is not bundled by tauri.conf.json",
                entry.id,
                entry.script
            );
        }
    }

    #[test]
    fn meter_percentages() {
        assert_eq!(
            parse_meter("Receiving objects: 45% (1234/9000)"),
            Some(45.0)
        );
        assert_eq!(
            parse_meter("model.safetensors:  42.5%|████▎ | 700M/1.6G"),
            Some(42.5)
        );
        assert_eq!(
            parse_meter("##################################  41.7%"),
            Some(41.7)
        );
        assert_eq!(parse_meter("plain log line without progress"), None);
        assert_eq!(parse_meter("150% impossible"), None);
    }

    #[test]
    fn progress_markers_and_meters() {
        let jobs: Arc<Mutex<HashMap<String, Job>>> = Arc::new(Mutex::new(HashMap::new()));
        jobs.lock().unwrap().insert("m".to_string(), Job::running());

        handle_output_line(&jobs, "m", "@@LV stage 下载权重\n", false);
        handle_output_line(&jobs, "m", "@@LV progress 33.3\n", false);
        {
            let j = jobs.lock().unwrap();
            let job = j.get("m").unwrap();
            assert_eq!(job.stage.as_deref(), Some("下载权重"));
            assert!((job.progress.unwrap() - 33.3).abs() < 0.01);
            assert!(!job.log.contains("@@LV"));
        }

        // A tqdm-style CR redraw updates the percentage, not the log.
        handle_output_line(&jobs, "m", "file: 80%|████████ | 8/10\r", true);
        {
            let j = jobs.lock().unwrap();
            let job = j.get("m").unwrap();
            assert!((job.progress.unwrap() - 80.0).abs() < 0.01);
            assert!(job.log.is_empty());
        }

        // Plain output survives, including CR-terminated status text.
        handle_output_line(&jobs, "m", "Building voxcpm2-cli ...", false);
        handle_output_line(&jobs, "m", "\n", false);
        {
            let j = jobs.lock().unwrap();
            assert!(j.get("m").unwrap().log.contains("Building voxcpm2-cli"));
        }
    }

    #[test]
    fn tail_respects_char_boundaries() {
        let text = "你好，世界";
        let cut = tail(text, 4);
        assert!(text.ends_with(&cut));
        assert!(cut.chars().count() <= 2);
    }

    // The installer runs download scripts with `bash`, which the Windows
    // CI image does not put on PATH; in-app installs there require Git
    // Bash anyway, so exercise this path on Unix only.
    #[cfg(unix)]
    #[test]
    fn installer_records_output_and_finishes() {
        let base = std::env::temp_dir().join(format!(
            "laverock-models-test-{}-{}",
            std::process::id(),
            now_secs()
        ));
        let models = base.join("models");
        let scripts = base.join("scripts");
        std::fs::create_dir_all(&models).unwrap();
        std::fs::create_dir_all(&scripts).unwrap();

        let script = scripts.join("fake.sh");
        std::fs::write(
            &script,
            "#!/usr/bin/env bash\necho downloading\nmkdir -p \"$LAVEROCK_MODELS_DIR/fake\"\n\
             echo '{\"id\":\"fake\"}' > \"$LAVEROCK_MODELS_DIR/fake/engine.json\"\n",
        )
        .unwrap();

        let settings = Arc::new(SettingsStore::open(&base).unwrap());
        let manager = Arc::new(EngineManager::open(&models).unwrap());
        let jobs: Arc<Mutex<HashMap<String, Job>>> = Arc::new(Mutex::new(HashMap::new()));
        jobs.lock()
            .unwrap()
            .insert("fake".to_string(), Job::running());

        let entry = CatalogEntry {
            id: "fake".to_string(),
            dir: "fake".to_string(),
            name: "Fake".to_string(),
            description: Localized::Translations {
                en: Some("English note".into()),
                zh: Some("中文说明".into()),
            },
            size: String::new(),
            languages: Vec::new(),
            capabilities: Vec::new(),
            license: None,
            min_memory_gb: None,
            task: None,
            script: "fake.sh".to_string(),
            env: BTreeMap::new(),
            note: None,
            unsupported_on: Vec::new(),
            marker: None,
        };
        run_install(
            entry,
            script,
            scripts,
            models.clone(),
            None,
            jobs.clone(),
            settings,
            manager,
            Arc::new(Mutex::new(())),
            Arc::new(AtomicBool::new(false)),
        );

        let jobs = jobs.lock().unwrap();
        let job = jobs.get("fake").unwrap();
        assert_eq!(job.status, JobStatus::Done);
        assert!(job.log.contains("downloading"));
        assert!(job.finished_at.is_some());
        assert!(models.join("fake/engine.json").is_file());

        let _ = std::fs::remove_dir_all(&base);
    }

    // Cancelling must stop the script *and* the children it started, or a
    // curl would keep downloading after the user asked it to stop.
    #[cfg(unix)]
    #[test]
    fn a_cancelled_install_stops_the_script_and_its_children() {
        let base = std::env::temp_dir().join(format!(
            "laverock-cancel-test-{}-{}",
            std::process::id(),
            now_secs()
        ));
        let models = base.join("models");
        let scripts = base.join("scripts");
        std::fs::create_dir_all(models.join("fake")).unwrap();
        std::fs::create_dir_all(&scripts).unwrap();

        // The background job would prove a surviving tree by writing a
        // marker after three seconds; the foreground `sleep` keeps the
        // script alive so cancellation has something to kill.
        let script = scripts.join("slow.sh");
        std::fs::write(
            &script,
            "#!/usr/bin/env bash\n\
             ( sleep 3; echo alive > \"$LAVEROCK_MODELS_DIR/fake/late\" ) &\n\
             sleep 30\n",
        )
        .unwrap();

        let settings = Arc::new(SettingsStore::open(&base).unwrap());
        let manager = Arc::new(EngineManager::open(&models).unwrap());
        let jobs: Arc<Mutex<HashMap<String, Job>>> = Arc::new(Mutex::new(HashMap::new()));
        jobs.lock()
            .unwrap()
            .insert("fake".to_string(), Job::running());
        let cancel = Arc::new(AtomicBool::new(false));

        let entry = CatalogEntry {
            id: "fake".to_string(),
            dir: "fake".to_string(),
            name: "Fake".to_string(),
            description: Localized::Translations {
                en: Some("English note".into()),
                zh: Some("中文说明".into()),
            },
            size: String::new(),
            languages: Vec::new(),
            capabilities: Vec::new(),
            license: None,
            min_memory_gb: None,
            task: None,
            script: "slow.sh".to_string(),
            env: BTreeMap::new(),
            note: None,
            unsupported_on: Vec::new(),
            marker: None,
        };
        let cancel_for_thread = cancel.clone();
        let jobs_for_thread = jobs.clone();
        let thread = std::thread::spawn(move || {
            run_install(
                entry,
                script,
                scripts,
                models.clone(),
                None,
                jobs_for_thread,
                settings,
                manager,
                Arc::new(Mutex::new(())),
                cancel_for_thread,
            );
        });

        std::thread::sleep(Duration::from_millis(500));
        cancel.store(true, Ordering::SeqCst);
        thread.join().unwrap();

        {
            let jobs = jobs.lock().unwrap();
            let job = jobs.get("fake").unwrap();
            assert_eq!(job.status, JobStatus::Cancelled);
            assert!(job.finished_at.is_some());
        }
        // If the group kill had missed the background job, it would write
        // the marker three seconds after it started.
        std::thread::sleep(Duration::from_secs(4));
        assert!(!base.join("models/fake/late").exists());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn clean_native_normalizes_canonicalized_paths() {
        let input = if cfg!(windows) {
            PathBuf::from(r"\\?\E:\workspace\laverock\scripts")
        } else {
            PathBuf::from("/home/laverock/scripts")
        };
        let expected = if cfg!(windows) {
            PathBuf::from(r"E:\workspace\laverock\scripts")
        } else {
            PathBuf::from("/home/laverock/scripts")
        };
        assert_eq!(clean_native(input), expected);

        #[cfg(windows)]
        {
            assert_eq!(
                clean_native(PathBuf::from(r"\\?\UNC\server\share\dir")),
                PathBuf::from(r"\\server\share\dir")
            );
            // Plain paths pass through untouched.
            assert_eq!(
                clean_native(PathBuf::from(r"E:\plain\path")),
                PathBuf::from(r"E:\plain\path")
            );
        }
    }

    #[test]
    fn bash_path_uses_forward_slashes() {
        use std::ffi::OsString;
        let native = if cfg!(windows) {
            PathBuf::from(r"E:\workspace\laverock\models")
        } else {
            PathBuf::from("/home/laverock/models")
        };
        let expected = if cfg!(windows) {
            OsString::from("E:/workspace/laverock/models")
        } else {
            OsString::from("/home/laverock/models")
        };
        assert_eq!(bash_path(&native), expected);
    }

    #[test]
    fn job_stages_translate_and_legacy_text_passes_through() {
        let mut job = Job::running();
        job.stage = Some("stage_download_file name=model.onnx size=12.3%20MB".to_string());
        let en = JobView::localized(&job, "en");
        assert_eq!(
            en.stage.as_deref(),
            Some("Downloading model.onnx (12.3 MB)")
        );
        let zh = JobView::localized(&job, "zh");
        assert_eq!(zh.stage.as_deref(), Some("下载 model.onnx（12.3 MB）"));

        // Stages from older scripts are shown verbatim.
        job.stage = Some("下载权重".to_string());
        assert_eq!(
            JobView::localized(&job, "en").stage.as_deref(),
            Some("下载权重")
        );
    }

    #[test]
    fn localized_text_resolves_per_language() {
        let entry = CatalogEntry {
            id: "x".into(),
            dir: "x".into(),
            name: "X".into(),
            description: Localized::Translations {
                en: Some("English".into()),
                zh: Some("中文".into()),
            },
            size: String::new(),
            languages: Vec::new(),
            capabilities: Vec::new(),
            license: None,
            min_memory_gb: None,
            task: None,
            script: "x.sh".into(),
            env: BTreeMap::new(),
            note: Some(Localized::Translations {
                en: Some("English note".into()),
                zh: Some("中文备注".into()),
            }),
            unsupported_on: Vec::new(),
            marker: None,
        };
        assert_eq!(entry.description.for_lang("en"), "English");
        assert_eq!(entry.description.for_lang("zh"), "中文");
        // Unknown languages fall back to the other translation.
        assert_eq!(entry.description.for_lang("de"), "English");
        assert_eq!(entry.note.as_ref().unwrap().for_lang("en"), "English note");
        // Plain strings (third-party manifests) pass through unchanged.
        let plain = Localized::Text("raw".into());
        assert_eq!(plain.for_lang("zh"), "raw");
    }

    #[test]
    fn kokoro_without_the_fp32_file_is_flagged_where_it_helps() {
        // On AVX2 x86 and Apple Silicon INT8 is the right file, so there is
        // nothing to reinstall.
        if laverock_core::model_variant() != "fp32" {
            return;
        }
        let base = r#"{"id":"k","kind":"kokoro","name":"K","kokoro":{"model":"model.int8.onnx","voices":"voices.bin","tokens":"tokens.txt","data_dir":"espeak-ng-data"}}"#;
        let manifest: laverock_core::Manifest = serde_json::from_str(base).unwrap();
        let path = Path::new("/nonexistent/k/engine.json");
        assert!(kokoro_fp32_problem(&manifest, path, "en").is_some());

        let declared = base.replace(
            r#""model":"model.int8.onnx""#,
            r#""model":"model.int8.onnx","model_fp32":"model.onnx""#,
        );
        let manifest: laverock_core::Manifest = serde_json::from_str(&declared).unwrap();
        assert!(kokoro_fp32_problem(&manifest, path, "en").is_some());
    }

    #[test]
    fn removing_a_model_deletes_its_directory_and_unregisters_it() {
        let base = std::env::temp_dir().join(format!(
            "laverock-remove-test-{}-{}",
            std::process::id(),
            now_secs()
        ));
        let models = base.join("models");
        std::fs::create_dir_all(models.join("manual")).unwrap();
        std::fs::write(
            models.join("manual/engine.json"),
            r#"{"id":"manual","kind":"kokoro","name":"M","kokoro":{
                "model":"m.onnx","voices":"v.bin","tokens":"t.txt","data_dir":"d"}}"#,
        )
        .unwrap();
        let settings = Arc::new(SettingsStore::open(&base).unwrap());
        let manager = Arc::new(EngineManager::open(&models).unwrap());
        let service =
            ModelService::new_multi(vec![models.clone()], None, None, settings, manager.clone());
        assert!(manager.list().iter().any(|e| e.id == "manual"));

        service.remove("manual").unwrap();
        assert!(!models.join("manual").exists());
        assert!(manager.list().is_empty());
        assert!(service.remove("manual").is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn unsupported_models_are_hidden_from_the_engine_list() {
        let base = std::env::temp_dir().join(format!(
            "laverock-hidden-test-{}-{}",
            std::process::id(),
            now_secs()
        ));
        let models = base.join("models");
        std::fs::create_dir_all(&models).unwrap();
        let settings = Arc::new(SettingsStore::open(&base).unwrap());
        let manager = Arc::new(EngineManager::open(&models).unwrap());
        let service = ModelService::new_multi(vec![models.clone()], None, None, settings, manager);

        let hidden = service.hidden_engine_ids();
        if cfg!(windows) {
            assert!(hidden.contains("mosstts"));
        } else {
            assert!(hidden.is_empty(), "nothing is excluded here: {hidden:?}");
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn marker_packs_are_installed_without_a_manifest() {
        // Voice cleanup ships model files and no engine.json; it must not be
        // reported as a broken engine install.
        let base = std::env::temp_dir().join(format!(
            "laverock-marker-test-{}-{}",
            std::process::id(),
            now_secs()
        ));
        let models = base.join("models");
        std::fs::create_dir_all(models.join("enhance")).unwrap();
        std::fs::write(models.join("enhance/bs-roformer.gguf"), b"stub").unwrap();
        let settings = Arc::new(SettingsStore::open(&base).unwrap());
        let manager = Arc::new(EngineManager::open(&models).unwrap());
        let service = ModelService::new_multi(vec![models.clone()], None, None, settings, manager);

        let entry = service
            .list("zh")
            .models
            .into_iter()
            .find(|m| m.id == "enhance")
            .expect("the enhance pack is cataloged");
        assert!(entry.installed);
        assert_eq!(entry.problem, None);

        // Removing the marker file returns it to "not installed" with no error.
        std::fs::remove_file(models.join("enhance/bs-roformer.gguf")).unwrap();
        let entry = service
            .list("zh")
            .models
            .into_iter()
            .find(|m| m.id == "enhance")
            .unwrap();
        assert!(!entry.installed);
        assert_eq!(entry.problem, None);
        let _ = std::fs::remove_dir_all(&base);
    }

    fn temp_models(name: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!(
            "laverock-record-test-{name}-{}-{}",
            std::process::id(),
            now_secs()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        base
    }

    #[test]
    fn verify_reports_missing_and_resized_files_by_name() {
        let base = temp_models("verify");
        let models = base.join("models");
        let scripts = base.join("scripts");
        let dir = models.join("enhance");
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::create_dir_all(&scripts).unwrap();
        std::fs::write(dir.join("bs-roformer.gguf"), b"weights").unwrap();
        std::fs::write(dir.join("sub/extra.bin"), b"abc").unwrap();
        let script = scripts.join("download-enhance.sh");
        std::fs::write(&script, b"echo v1\n").unwrap();
        let entry = catalog()
            .iter()
            .find(|e| e.id == "enhance")
            .cloned()
            .expect("enhance is cataloged");

        // No baseline yet: verification cannot claim anything.
        assert!(!verify_install(&dir).recorded);

        write_install_record(&entry, &script, &models).unwrap();
        let report = verify_install(&dir);
        assert!(report.recorded && report.ok, "{report:?}");
        assert_eq!(report.checked, 2);

        std::fs::remove_file(dir.join("bs-roformer.gguf")).unwrap();
        std::fs::write(dir.join("sub/extra.bin"), b"ab").unwrap();
        let report = verify_install(&dir);
        assert!(!report.ok);
        assert_eq!(report.missing, vec!["bs-roformer.gguf"]);
        assert_eq!(report.changed, vec!["sub/extra.bin"]);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_changed_installer_marks_the_copy_for_update() {
        let base = temp_models("update");
        let models = base.join("models");
        let scripts = base.join("scripts");
        let dir = models.join("enhance");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&scripts).unwrap();
        std::fs::write(dir.join("bs-roformer.gguf"), b"weights").unwrap();
        let script = scripts.join("download-enhance.sh");
        std::fs::write(&script, b"echo v1\n").unwrap();
        let entry = catalog()
            .iter()
            .find(|e| e.id == "enhance")
            .cloned()
            .expect("enhance is cataloged");
        write_install_record(&entry, &script, &models).unwrap();

        let settings = Arc::new(SettingsStore::open(&base).unwrap());
        let manager = Arc::new(EngineManager::open(&models).unwrap());
        let service = ModelService::new_multi(
            vec![models.clone()],
            None,
            Some(scripts.clone()),
            settings,
            manager,
        );
        let view = |service: &ModelService| {
            service
                .list("en")
                .models
                .into_iter()
                .find(|m| m.id == "enhance")
                .expect("the enhance pack is cataloged")
        };
        let before = view(&service);
        assert!(before.recorded);
        assert!(!before.update_available);

        std::fs::write(&script, b"echo v2\n").unwrap();
        let after = view(&service);
        assert!(
            after.update_available,
            "a changed installer means the copy can be updated"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn unsupported_models_are_flagged_only_on_the_listed_os() {
        let mut entry = CatalogEntry {
            id: "m".into(),
            dir: "m".into(),
            name: "M".into(),
            description: Localized::Text(String::new()),
            size: String::new(),
            languages: Vec::new(),
            capabilities: Vec::new(),
            license: None,
            min_memory_gb: None,
            task: None,
            script: "m.sh".into(),
            env: BTreeMap::new(),
            note: None,
            unsupported_on: vec![std::env::consts::OS.to_string()],
            marker: None,
        };
        let reason = unsupported_here(&entry, "en").expect("current OS is listed");
        assert!(reason.contains('M'), "message names the model: {reason}");
        assert!(unsupported_here(&entry, "zh").is_some());

        entry.unsupported_on = vec!["plan9".into()];
        assert_eq!(unsupported_here(&entry, "en"), None);
        entry.unsupported_on.clear();
        assert_eq!(unsupported_here(&entry, "en"), None);
    }
}
