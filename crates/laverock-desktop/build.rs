fn main() {
    // The SPA is served by the local HTTP server, so its origin is remote as
    // far as Tauri is concerned. App commands are only reachable from a
    // remote origin when the app defines a permission for them, so the export
    // save commands are declared here and granted in capabilities/default.json.
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(
        tauri_build::AppManifest::new().commands(&[
            "pick_export_path",
            "clear_export_path",
            "save_export",
            "pick_directory",
            "check_update",
            "install_update",
            "update_progress",
        ]),
    ))
    .expect("failed to run tauri-build");
}
