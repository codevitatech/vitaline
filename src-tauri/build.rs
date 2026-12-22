// Every `#[tauri::command]` the frontend may call is listed here, which turns
// on per-command permissions: a command nobody allows in a capability is
// refused for every window. The webviews of the notch and widget render
// untrusted server text, so each window is allowed only the commands its own
// frontend calls (see `capabilities/`).
//
// Adding a command: register it in `generate_handler!` (lib.rs), add it to
// COMMANDS below, and add `allow-<command-with-dashes>` to exactly the
// capability files of the windows whose frontend calls it. Token and settings
// writes belong to `settings.json` only.
const COMMANDS: &[&str] = &[
    "get_config",
    "save_config",
    "validate_ai_command",
    "get_token_states",
    "set_token",
    "clear_token",
    "get_snapshot",
    "refresh_now",
    "retry_pipeline",
    "cancel_pipeline",
    "retry_job",
    "cancel_job",
    "play_job",
    "job_trace",
    "prepare_failure_prompt",
    "build_failure_prompt",
    "ask_ai",
    "set_notch_size",
    "set_notch_visible",
    "notch_metrics",
    "preview_notch_placement",
    "set_display_mode",
    "set_widget_visible",
    "open_settings",
    "open_external",
    "quit_app",
    "log_path",
];

fn main() {
    tauri_build::try_build(
        tauri_build::Attributes::new()
            .windows_attributes(windows_attributes())
            .app_manifest(tauri_build::AppManifest::new().commands(COMMANDS)),
    )
    .expect("failed to run tauri-build");
}

// On Windows, tauri-build embeds its application manifest (Common Controls
// v6) only in the app binary. A test binary that links `tauri` then fails to
// load (STATUS_ENTRYPOINT_NOT_FOUND), because comctl32 v5 lacks the entry
// points tauri imports. So the manifest is embedded by the linker instead, in
// every binary of this package, tests included. `windows-app-manifest.xml` is
// tauri-build 2.6.3's default manifest, unchanged; keep it in step with the
// tauri-build version in Cargo.lock. Other targets keep the default attributes,
// which they ignore, and get no link arguments.
fn windows_attributes() -> tauri_build::WindowsAttributes {
    // The link arguments are MSVC linker syntax; a GNU Windows target keeps
    // the default.
    let target = |key: &str| std::env::var(key).unwrap_or_default();
    if target("CARGO_CFG_TARGET_OS") != "windows" || target("CARGO_CFG_TARGET_ENV") != "msvc" {
        return tauri_build::WindowsAttributes::new();
    }
    let manifest = std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap())
        .join("windows-app-manifest.xml");
    println!("cargo:rerun-if-changed={}", manifest.display());
    println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg=/MANIFESTINPUT:{}", manifest.display());
    // Without this the linker adds a UAC block (asInvoker) that the manifest
    // tauri-build embeds does not have.
    println!("cargo:rustc-link-arg=/MANIFESTUAC:NO");
    tauri_build::WindowsAttributes::new_without_app_manifest()
}
