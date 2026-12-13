//! Laverock desktop shell.
//!
//! The shell owns almost nothing: it supervises the local server process,
//! opens a window pointed at that server, and adds the OS-level pieces a
//! browser tab cannot provide — tray menu, hide-on-close, autostart.
//!
//! The UI is the exact same SPA the browser (and later the phone) uses,
//! so there is no second frontend to keep in sync.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::{
    env,
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    thread::sleep,
    time::{Duration, Instant},
};
use tauri::{
    menu::{CheckMenuItem, Menu, MenuItem},
    tray::TrayIconBuilder,
    Manager, RunEvent, WebviewUrl, WebviewWindowBuilder,
};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};
use tauri_plugin_updater::UpdaterExt;

const DEFAULT_URL: &str = "http://127.0.0.1:8787";
const PRERELEASE_MANIFEST: &str =
    "https://github.com/chen3feng/laverock/releases/download/updater/latest.json";
const STABLE_MANIFEST: &str =
    "https://github.com/chen3feng/laverock/releases/download/updater/latest-stable.json";
const RELEASES_URL: &str = "https://github.com/chen3feng/laverock/releases";

struct ServerProcess(Mutex<Option<Child>>);

/// The URL the main window points at. When the preferred port is taken the
/// server moves to a free one, and a failed update must bring it back to
/// the same address or the page loses its backend.
struct CurrentUrl(Mutex<Option<String>>);

/// The proxy fields of `<data>/settings.json`, read by the updater so it
/// follows the same choice as model downloads.
#[derive(Default, serde::Deserialize)]
struct SavedProxySettings {
    #[serde(default)]
    proxy_mode: String,
    #[serde(default)]
    proxy: String,
}

/// How the updater should reach the network, from the saved settings.
enum UpdaterProxy {
    /// The user chose a direct connection; ignore environment proxies.
    Direct,
    /// A manual proxy URL, normalized for the HTTP client.
    Url(String),
}

/// The update returned by the last successful check. `install_update` uses
/// it so the download always matches what the user was shown.
struct PendingUpdate(Mutex<Option<tauri_plugin_updater::Update>>);

#[derive(Clone, Default, serde::Serialize)]
struct DownloadProgress {
    downloaded: u64,
    total: Option<u64>,
}

/// Download progress polled by the SPA while an update installs. Polling
/// keeps the page on the same invoke-only surface as the export commands,
/// instead of depending on Tauri's internal event API.
struct UpdateProgress(Arc<Mutex<DownloadProgress>>);

/// Save destination chosen up front for an in-flight export. The SPA picks a
/// path before the job starts, then asks `save_export` to write the finished
/// file there, so no save panel appears after a long wait.
struct PendingSave(Mutex<Option<PathBuf>>);

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            None,
        ))
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(ServerProcess(Mutex::new(None)))
        .manage(CurrentUrl(Mutex::new(None)))
        .manage(PendingSave(Mutex::new(None)))
        .manage(PendingUpdate(Mutex::new(None)))
        .manage(UpdateProgress(Arc::new(Mutex::new(
            DownloadProgress::default(),
        ))))
        .invoke_handler(tauri::generate_handler![
            pick_export_path,
            clear_export_path,
            save_export,
            pick_directory,
            check_update,
            install_update,
            update_progress
        ])
        .setup(|app| {
            let base_url = env::var("LAVEROCK_URL").unwrap_or_else(|_| DEFAULT_URL.to_string());
            let addr = parse_addr(&base_url).unwrap_or_else(|| "127.0.0.1:8787".parse().unwrap());

            // Reuse a running server only when it is this same build. A stale
            // server left behind by an older checkout still answers
            // /api/health, and attaching to it would show that build's UI
            // (old layout, no engines) inside the new app.
            let mut url = base_url.clone();
            if !server_is_ours(addr) {
                // Leave whatever holds the preferred port alone — a stale
                // Laverock or an unrelated program — and start ours on a
                // free one, since spawning on an occupied port would only
                // make the server exit.
                let addr = if addr_is_free(addr) {
                    addr
                } else {
                    free_addr(addr)
                };
                match spawn_server(app.handle(), addr) {
                    Ok(child) => {
                        let state = app.state::<ServerProcess>();
                        *state.0.lock().expect("server lock") = Some(child);
                    }
                    Err(e) => eprintln!("cannot start laverock-server: {e}"),
                }
                url = format!("http://{addr}");
            }

            *app.state::<CurrentUrl>().0.lock().expect("url lock") = Some(url.clone());

            let target_addr = parse_addr(&url).unwrap_or(addr);
            let ready = wait_for_server(target_addr, Duration::from_secs(20));
            let target = if ready {
                match url.parse() {
                    Ok(url) => WebviewUrl::External(url),
                    Err(_) => WebviewUrl::App("index.html".into()),
                }
            } else {
                eprintln!("server did not become ready; showing help page");
                WebviewUrl::App("index.html".into())
            };

            let window = WebviewWindowBuilder::new(app, "main", target)
                .title("Laverock")
                .inner_size(1040.0, 800.0)
                .min_inner_size(400.0, 560.0)
                // Ask where to save every download (folder + editable file
                // name) instead of silently writing into ~/Downloads.
                .on_download(|_webview, event| {
                    use tauri::webview::DownloadEvent;
                    match event {
                        DownloadEvent::Requested { destination, .. } => ask_save_path(destination),
                        DownloadEvent::Finished { .. } => true,
                        _ => true,
                    }
                })
                .build()?;

            // Closing the window hides it; quitting happens from the tray.
            let handle = window.clone();
            window.on_window_event(move |event| {
                if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                    api.prevent_close();
                    let _ = handle.hide();
                }
            });

            build_tray(app)?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("failed to build Laverock deskop app")
        .run(|app, event| {
            if let RunEvent::Exit = event {
                let _ = stop_server(app);
            }
        });
}

fn build_tray(app: &tauri::App) -> tauri::Result<()> {
    let autostart_on = app.autolaunch().is_enabled().unwrap_or(false);

    let show = MenuItem::with_id(app, "show", "显示窗口", true, None::<&str>)?;
    let autostart = CheckMenuItem::with_id(
        app,
        "autostart",
        "开机启动",
        true,
        autostart_on,
        None::<&str>,
    )?;
    let data = MenuItem::with_id(app, "data", "打开数据目录", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &autostart, &data, &quit])?;

    let mut builder = TrayIconBuilder::new()
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "show" => {
                if let Some(w) = app.get_webview_window("main") {
                    let _ = w.show();
                    let _ = w.set_focus();
                }
            }
            "autostart" => {
                let ext = app.autolaunch();
                let enabled = ext.is_enabled().unwrap_or(false);
                let _ = if enabled { ext.disable() } else { ext.enable() };
            }
            "data" => {
                if let Ok(dir) = app.path().app_data_dir() {
                    let _ = std::fs::create_dir_all(&dir);
                    open_path(&dir);
                }
            }
            "quit" => app.exit(0),
            _ => {}
        });

    if let Ok(icon) = tauri::image::Image::from_bytes(include_bytes!("../icons/32x32.png")) {
        builder = builder.icon(icon);
    }
    builder.build(app)?;
    Ok(())
}

/// Show the save panel before an export starts and remember the chosen path.
/// Returns the path, or `None` when the user cancels (the export is then
/// abandoned before any encoding work happens). Synchronous on purpose: rfd
/// must run on the main thread, and the panel is modal anyway.
#[tauri::command]
fn pick_export_path(
    suggested_name: String,
    state: tauri::State<'_, PendingSave>,
) -> Option<String> {
    // Never trust a path from the page; keep only the file name.
    let name = Path::new(&suggested_name)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "audiobook".to_string());

    let mut dialog = rfd::FileDialog::new()
        .set_can_create_directories(true)
        .set_file_name(&name);
    if let Some(dir) = downloads_dir() {
        dialog = dialog.set_directory(dir);
    }
    let extension = Path::new(&name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    if !extension.is_empty() {
        dialog = dialog.add_filter(extension.to_ascii_uppercase(), &[extension]);
    }

    let picked = dialog.save_file();
    *state.0.lock().expect("pending save lock") = picked.clone();
    picked.map(|path| path.to_string_lossy().into_owned())
}

/// Forget a pre-chosen path when the export is cancelled or fails.
#[tauri::command]
fn clear_export_path(state: tauri::State<'_, PendingSave>) {
    *state.0.lock().expect("pending save lock") = None;
}

/// Native folder picker for the settings page (e.g. the models directory).
/// Returns the chosen path, or `None` when the user cancels. Synchronous on
/// purpose, like `pick_export_path`: rfd must run on the main thread.
#[tauri::command]
fn pick_directory(title: Option<String>, initial: Option<String>) -> Option<String> {
    let mut dialog = rfd::FileDialog::new();
    if let Some(title) = title.filter(|title| !title.is_empty()) {
        dialog = dialog.set_title(title);
    }
    if let Some(dir) = initial.map(PathBuf::from).filter(|dir| dir.is_dir()) {
        dialog = dialog.set_directory(dir);
    }
    dialog
        .pick_folder()
        .map(|path| path.to_string_lossy().into_owned())
}

/// Write the finished export to the path chosen by `pick_export_path`.
/// The URL is fetched from the local server and streamed to a `.part` file
/// first, so a failed transfer never leaves a truncated file at the chosen
/// path. Runs on a worker thread: the file can be tens of megabytes.
#[tauri::command(async)]
fn save_export(url: String, state: tauri::State<'_, PendingSave>) -> Result<String, String> {
    let path = state
        .0
        .lock()
        .expect("pending save lock")
        .take()
        .ok_or_else(|| "no save location was chosen".to_string())?;
    if !is_loopback_http_url(&url) {
        return Err(format!("refusing to download {url}"));
    }

    let mut part_name = path.clone().into_os_string();
    part_name.push(".part");
    let part = PathBuf::from(part_name);

    let result = (|| -> Result<(), String> {
        let response = ureq::get(&url)
            .call()
            .map_err(|e| format!("download failed: {e}"))?;
        let mut reader = response.into_reader();
        let mut file = std::fs::File::create(&part)
            .map_err(|e| format!("cannot write {}: {e}", part.display()))?;
        std::io::copy(&mut reader, &mut file).map_err(|e| format!("download failed: {e}"))?;
        file.sync_all()
            .map_err(|e| format!("cannot finish {}: {e}", part.display()))?;
        drop(file);
        #[cfg(windows)]
        let _ = std::fs::remove_file(&path);
        std::fs::rename(&part, &path)
            .map_err(|e| format!("cannot save {}: {e}", path.display()))?;
        Ok(())
    })();

    if result.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    result.map(|()| path.to_string_lossy().into_owned())
}

/// Check GitHub for a newer build. `allow_prerelease` picks the manifest
/// written by pre-release or stable publishes, so a user who only wants
/// stable releases is never offered an alpha.
#[tauri::command]
async fn check_update(
    app: tauri::AppHandle,
    state: tauri::State<'_, PendingUpdate>,
    allow_prerelease: bool,
) -> Result<Option<serde_json::Value>, String> {
    let endpoint = manifest_url(allow_prerelease);
    let endpoint = tauri::Url::parse(&endpoint).map_err(|e| e.to_string())?;
    let mut builder = app
        .updater_builder()
        .endpoints(vec![endpoint])
        .map_err(|e| e.to_string())?;
    match updater_proxy(&app) {
        Some(UpdaterProxy::Direct) => builder = builder.no_proxy(),
        Some(UpdaterProxy::Url(proxy)) => {
            let proxy = tauri::Url::parse(&proxy).map_err(|e| e.to_string())?;
            builder = builder.proxy(proxy);
        }
        // System (default): the updater's client follows the environment.
        None => {}
    }
    let updater = builder.build().map_err(|e| e.to_string())?;

    let update = match updater.check().await {
        Ok(update) => update,
        // The stable manifest does not exist until a stable release ships.
        Err(tauri_plugin_updater::Error::ReleaseNotFound) if !allow_prerelease => None,
        Err(e) => return Err(e.to_string()),
    };
    *state.0.lock().expect("pending update lock") = update.clone();
    Ok(update.map(|update| {
        serde_json::json!({
            "version": update.version,
            "current_version": update.current_version,
            "body": update.body,
            "date": update.date.map(|date| date.to_string()),
            "url": RELEASES_URL,
        })
    }))
}

/// The manifest for the selected channel. The environment override mirrors
/// the server's and is handy for testing an update against a local file
/// server (the updater only accepts HTTP in debug builds).
fn manifest_url(allow_prerelease: bool) -> String {
    let (key, fallback) = if allow_prerelease {
        ("LAVEROCK_UPDATE_MANIFEST", PRERELEASE_MANIFEST)
    } else {
        ("LAVEROCK_UPDATE_MANIFEST_STABLE", STABLE_MANIFEST)
    };
    env::var(key).unwrap_or_else(|_| fallback.to_string())
}

/// Proxy choice from the app's saved settings. `None` means "follow the
/// environment/system", which is the updater's default.
fn updater_proxy(app: &tauri::AppHandle) -> Option<UpdaterProxy> {
    let data_dir = resolve_data_dir(app)?;
    let raw = std::fs::read_to_string(data_dir.join("settings.json")).ok()?;
    let settings: SavedProxySettings = serde_json::from_str(&raw).ok()?;
    match settings.proxy_mode.as_str() {
        "direct" => Some(UpdaterProxy::Direct),
        "manual" => {
            let proxy = settings.proxy.trim();
            (!proxy.is_empty()).then(|| UpdaterProxy::Url(normalize_proxy(proxy)))
        }
        _ => None,
    }
}

/// Match the server's normalization: a bare `host:port` is an HTTP proxy
/// and `socks5h://` is the remote-DNS spelling of `socks5://`.
fn normalize_proxy(proxy: &str) -> String {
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

/// Download and install the update found by `check_update`, then relaunch.
/// Progress is exposed through `update_progress` for the page to poll.
#[tauri::command]
async fn install_update(
    app: tauri::AppHandle,
    state: tauri::State<'_, PendingUpdate>,
    progress: tauri::State<'_, UpdateProgress>,
) -> Result<(), String> {
    let update = state
        .0
        .lock()
        .expect("pending update lock")
        .clone()
        .ok_or_else(|| "no update is pending".to_string())?;

    let progress = progress.0.clone();
    *progress.lock().expect("update progress lock") = DownloadProgress::default();

    let bytes = update
        .download(
            |chunk, total| {
                let mut progress = progress.lock().expect("update progress lock");
                progress.downloaded += chunk as u64;
                if total.is_some() {
                    progress.total = total;
                }
            },
            || {},
        )
        .await
        .map_err(|e| e.to_string())?;

    // The installer replaces the sidecar server's binary too, so stop it
    // before touching the app bundle. If installation fails, bring it back
    // at the address the open page is using, so the window keeps working.
    let stopped = stop_server(&app);
    if let Err(e) = update.install(&bytes) {
        if stopped {
            let current = app
                .state::<CurrentUrl>()
                .0
                .lock()
                .expect("url lock")
                .clone();
            let addr = current
                .as_deref()
                .and_then(parse_addr)
                .or_else(|| parse_addr(DEFAULT_URL))
                .expect("default server address");
            if let Ok(child) = spawn_server(&app, addr) {
                *app.state::<ServerProcess>().0.lock().expect("server lock") = Some(child);
            }
        }
        return Err(e.to_string());
    }

    // Windows' installer exits the app after launching itself; macOS has
    // swapped the bundle in place and needs a relaunch.
    #[cfg(not(windows))]
    app.restart();

    #[cfg(windows)]
    Ok(())
}

#[tauri::command]
fn update_progress(progress: tauri::State<'_, UpdateProgress>) -> serde_json::Value {
    let progress = progress.0.lock().expect("update progress lock");
    let percent = progress
        .total
        .filter(|total| *total > 0)
        .map(|total| (progress.downloaded as f64 / total as f64 * 100.0).min(100.0));
    serde_json::json!({
        "downloaded": progress.downloaded,
        "total": progress.total,
        "percent": percent,
    })
}

/// Stop the server this shell started, if any. Returns whether a process
/// was actually stopped: an attached server (started elsewhere) is left
/// alone, and a failed update then has nothing to restart.
fn stop_server(app: &tauri::AppHandle) -> bool {
    let Some(mut child) = app
        .state::<ServerProcess>()
        .0
        .lock()
        .expect("server lock")
        .take()
    else {
        return false;
    };
    let _ = child.kill();
    let _ = child.wait();
    true
}

/// Only the local server may be downloaded from: the SPA is served over
/// loopback HTTP, and this keeps a compromised page from turning the shell
/// into a file fetcher for arbitrary hosts.
///
/// Parsed rather than sliced: in `http://127.0.0.1:8787@evil.com/x` the
/// part before `@` is userinfo and the request goes to `evil.com`, so a
/// textual host check would be bypassed.
fn is_loopback_http_url(url: &str) -> bool {
    let Ok(url) = tauri::Url::parse(url) else {
        return false;
    };
    url.scheme() == "http"
        && url.username().is_empty()
        && url.password().is_none()
        && matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
}

fn downloads_dir() -> Option<PathBuf> {
    let home = env::var_os("HOME").or_else(|| env::var_os("USERPROFILE"))?;
    let dir = PathBuf::from(home).join("Downloads");
    dir.is_dir().then_some(dir)
}

/// Present a native "Save As" panel prefilled with the download's
/// suggested directory and file name. Runs inside wry's download-started
/// hook, which is invoked on the main thread, so the modal blocks until
/// the user chooses. `false` cancels the download.
fn ask_save_path(destination: &mut PathBuf) -> bool {
    let Some(file_name) = destination.file_name().map(|s| s.to_owned()) else {
        return true;
    };
    let mut dialog = rfd::FileDialog::new()
        .set_can_create_directories(true)
        .set_file_name(file_name.to_string_lossy().as_ref());
    if let Some(dir) = destination.parent() {
        dialog = dialog.set_directory(dir);
    }
    let extension = destination
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    if !extension.is_empty() {
        let label = extension.to_ascii_uppercase();
        dialog = dialog.add_filter(label, &[extension]);
    }
    match dialog.save_file() {
        Some(path) => {
            *destination = path;
            true
        }
        None => false,
    }
}

fn open_path(path: &Path) {
    #[cfg(target_os = "macos")]
    let _ = Command::new("open").arg(path).spawn();
    #[cfg(target_os = "windows")]
    let _ = Command::new("explorer").arg(path).spawn();
    #[cfg(target_os = "linux")]
    let _ = Command::new("xdg-open").arg(path).spawn();
}

/// Start `laverock-server`, pointing it at the model and data directories.
fn spawn_server(app: &tauri::AppHandle, addr: SocketAddr) -> Result<Child, String> {
    let bin = server_binary().ok_or_else(|| {
        "laverock-server not found (build it with `cargo build -p laverock-server`, \
         or set LAVEROCK_SERVER_BIN)"
            .to_string()
    })?;

    let data_dir = resolve_data_dir(app).unwrap_or_else(|| PathBuf::from("data"));
    let _ = std::fs::create_dir_all(&data_dir);

    let mut cmd = Command::new(&bin);
    cmd.env("LAVEROCK_DATA_DIR", &data_dir)
        .env("LAVEROCK_HOST", addr.ip().to_string())
        .env("LAVEROCK_PORT", addr.port().to_string())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());

    if env::var_os("LAVEROCK_MODELS_DIR").is_none() {
        // Packaged builds keep models in the user's data directory, never
        // in the (read-only) app bundle or next to a development checkout.
        let models = if cfg!(debug_assertions) {
            find_models_dir(&bin).unwrap_or_else(|| data_dir.join("models"))
        } else {
            data_dir.join("models")
        };
        let _ = std::fs::create_dir_all(&models);
        cmd.env("LAVEROCK_MODELS_DIR", models);
    }
    if env::var_os("LAVEROCK_SCRIPTS_DIR").is_none() {
        if let Some(scripts) = find_scripts_dir(&bin) {
            cmd.env("LAVEROCK_SCRIPTS_DIR", scripts);
        }
    }
    // Packaged builds keep the app bundle read-only-ish, so build tools
    // and virtualenvs live in the user's data directory.
    if env::var_os("LAVEROCK_TOOLS_DIR").is_none() && !cfg!(debug_assertions) {
        let tools = data_dir.join("tools");
        let _ = std::fs::create_dir_all(&tools);
        cmd.env("LAVEROCK_TOOLS_DIR", tools);
    }
    if let Some(parent) = bin.parent() {
        cmd.current_dir(parent);
    }

    cmd.spawn()
        .map_err(|e| format!("spawn {}: {e}", bin.display()))
}

/// Development builds share the repository's `data/` directory with the
/// standalone server; release builds keep user data in the OS app-data
/// directory.
fn default_data_dir(app: &tauri::AppHandle) -> Option<PathBuf> {
    if cfg!(debug_assertions) {
        return Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../data"));
    }
    app.path().app_data_dir().ok()
}

/// Data directory the server will use, so the updater reads the same
/// `settings.json` the user edits in the UI.
fn resolve_data_dir(app: &tauri::AppHandle) -> Option<PathBuf> {
    env::var("LAVEROCK_DATA_DIR")
        .ok()
        .map(PathBuf::from)
        .or_else(|| default_data_dir(app))
}

fn server_binary() -> Option<PathBuf> {
    if let Ok(p) = env::var("LAVEROCK_SERVER_BIN") {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
        eprintln!(
            "LAVEROCK_SERVER_BIN does not point to a file: {}",
            p.display()
        );
    }

    let exe = env::current_exe().ok()?;
    let exe_dir = exe.parent()?;
    let ext = if cfg!(windows) { ".exe" } else { "" };

    let mut candidates = Vec::new();

    // Bundled next to the app binary (ad-hoc layouts and development).
    candidates.push(exe_dir.join(format!("laverock{ext}")));
    candidates.push(exe_dir.join("../Resources").join(format!("laverock{ext}")));

    // Tauri sidecar: the CLI appends the target triple to the file name.
    if let Some(triple) = option_env!("TAURI_ENV_TARGET_TRIPLE") {
        candidates.push(exe_dir.join(format!("laverock-{triple}{ext}")));
        candidates.push(
            exe_dir
                .join("../Resources")
                .join(format!("laverock-{triple}{ext}")),
        );
    }
    // Fallback: any `laverock-<triple>` sibling (except the shell itself).
    if let Ok(entries) = std::fs::read_dir(exe_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let stem = name.strip_suffix(ext).unwrap_or(&name);
            if stem.starts_with("laverock-") && stem != "laverock-desktop" && entry.path().is_file()
            {
                candidates.push(entry.path());
            }
        }
    }

    // Development: <workspace>/target/{debug,release}/laverock. A packaged
    // app must never reach back into a checkout that happened to build it.
    if cfg!(debug_assertions) {
        for profile in ["debug", "release"] {
            candidates.push(
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../../target")
                    .join(profile)
                    .join(format!("laverock{ext}")),
            );
        }
    }

    candidates.into_iter().find(|p| p.is_file())
}

/// Locate the workspace `models` directory for development runs. Release
/// builds ignore it and use the app-data directory instead.
fn find_models_dir(bin: &Path) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(dir) = bin.parent() {
        candidates.push(dir.join("models"));
        candidates.push(dir.join("../../models"));
        candidates.push(dir.join("../Resources/models"));
    }
    if cfg!(debug_assertions) {
        candidates.push(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../models")
                .to_path_buf(),
        );
    }
    candidates.into_iter().find(|p| p.is_dir())
}

/// Locate `scripts/`: bundled app resources when packaged, the checkout
/// when running from `target/`.
fn find_scripts_dir(bin: &Path) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(dir) = bin.parent() {
        // macOS app bundle: Contents/MacOS -> Contents/Resources/scripts;
        // Windows/Linux installs put resources next to the executable.
        candidates.push(dir.join("scripts"));
        candidates.push(dir.join("../Resources/scripts"));
        candidates.push(dir.join("../../scripts"));
    }
    if cfg!(debug_assertions) {
        candidates.push(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../scripts")
                .to_path_buf(),
        );
    }
    candidates.into_iter().find(|p| p.is_dir())
}

fn parse_addr(url: &str) -> Option<SocketAddr> {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .unwrap_or(url);
    let authority = rest.split('/').next()?;
    let host_port = if authority.contains(':') {
        authority.to_string()
    } else {
        format!("{authority}:8787")
    };
    host_port.parse().ok()
}

/// Ask the server on `addr` for its health document. `None` when nothing
/// answers or the answer is not Laverock's.
fn health(addr: SocketAddr) -> Option<serde_json::Value> {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(400)).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(800)));
    let _ = stream.write_all(b"GET /api/health HTTP/1.0\r\nHost: localhost\r\n\r\n");
    let mut response = String::new();
    let _ = stream.read_to_string(&mut response);
    let (head, body) = response.split_once("\r\n\r\n")?;
    if !(head.starts_with("HTTP/1.0 200") || head.starts_with("HTTP/1.1 200")) {
        return None;
    }
    serde_json::from_str(body.trim()).ok()
}

fn http_ok(addr: SocketAddr) -> bool {
    health(addr).is_some()
}

/// Whether the server on `addr` is the same build as this shell. Builds
/// older than the version field report nothing, which counts as foreign.
fn server_is_ours(addr: SocketAddr) -> bool {
    health(addr)
        .and_then(|h| h.get("version")?.as_str().map(str::to_owned))
        .is_some_and(|version| version == env!("CARGO_PKG_VERSION"))
}

/// Whether nothing is listening on `addr`. Bind-and-drop, like
/// [`free_addr`]: the brief window only races with another process grabbing
/// the same port.
fn addr_is_free(addr: SocketAddr) -> bool {
    std::net::TcpListener::bind(addr).is_ok()
}

/// A free loopback port, for when the preferred one belongs to a foreign
/// server. Bind-and-drop: the window before the spawn is tiny and only
/// races with another process grabbing the same ephemeral port.
fn free_addr(preferred: SocketAddr) -> SocketAddr {
    std::net::TcpListener::bind(SocketAddr::new(preferred.ip(), 0))
        .and_then(|listener| listener.local_addr())
        .unwrap_or(preferred)
}

fn wait_for_server(addr: SocketAddr, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if http_ok(addr) {
            return true;
        }
        sleep(Duration::from_millis(150));
    }
    false
}

#[cfg(test)]
mod tests {
    use super::{is_loopback_http_url, normalize_proxy};

    #[test]
    fn proxy_urls_are_normalized_for_the_updater() {
        assert_eq!(normalize_proxy("127.0.0.1:7890"), "http://127.0.0.1:7890");
        assert_eq!(
            normalize_proxy("http://127.0.0.1:7890"),
            "http://127.0.0.1:7890"
        );
        assert_eq!(
            normalize_proxy("socks5h://127.0.0.1:1080"),
            "socks5://127.0.0.1:1080"
        );
        assert_eq!(
            normalize_proxy("SOCKS5H://127.0.0.1:1080"),
            "socks5://127.0.0.1:1080"
        );
    }

    #[test]
    fn accepts_loopback_export_urls() {
        assert!(is_loopback_http_url(
            "http://127.0.0.1:8787/api/audiobooks/b/files/book.mp3?v=1"
        ));
        assert!(is_loopback_http_url("http://localhost:8787/x"));
        assert!(is_loopback_http_url("http://[::1]:8787/x"));
        // A fallback port is still the local server.
        assert!(is_loopback_http_url("http://127.0.0.1:54321/api/x"));
    }

    #[test]
    fn rejects_non_loopback_urls() {
        assert!(!is_loopback_http_url("https://127.0.0.1:8787/x"));
        assert!(!is_loopback_http_url("http://example.com/x"));
        assert!(!is_loopback_http_url("http://127.0.0.1.evil.com/x"));
        assert!(!is_loopback_http_url("file:///etc/passwd"));
    }

    #[test]
    fn rejects_loopback_lookalikes_with_userinfo() {
        // `127.0.0.1:8787` here is userinfo; the request would go to evil.com.
        assert!(!is_loopback_http_url("http://127.0.0.1:8787@evil.com/x"));
        assert!(!is_loopback_http_url("http://user:pass@127.0.0.1:8787/x"));
        assert!(!is_loopback_http_url("http://localhost@evil.com/x"));
        assert!(!is_loopback_http_url("http://[::1]@evil.com/x"));
    }
}
