//! Proves the per-window command permissions of `capabilities/*.json` against
//! the real capability set (`generate_context!` reads them and the app
//! manifest from `build.rs`). The commands here are stubs with the real names:
//! the permission check runs before a handler, and only looks at the window's
//! label and the command name.

use tauri::test::{get_ipc_response, mock_builder, INVOKE_KEY};
use tauri::webview::InvokeRequest;
use tauri::{ipc::CallbackFn, ipc::InvokeBody, WebviewUrl, WebviewWindowBuilder};

macro_rules! stubs {
    ($($name:ident),* $(,)?) => {
        $(
            #[tauri::command]
            fn $name() {}
        )*
        fn handler<R: tauri::Runtime>() -> impl Fn(tauri::ipc::Invoke<R>) -> bool + Send + Sync + 'static {
            tauri::generate_handler![$($name),*]
        }
        const ALL: &[&str] = &[$(stringify!($name)),*];
    };
}

stubs!(
    get_config,
    save_config,
    validate_ai_command,
    get_token_states,
    set_token,
    clear_token,
    get_snapshot,
    refresh_now,
    retry_pipeline,
    cancel_pipeline,
    retry_job,
    cancel_job,
    play_job,
    job_trace,
    prepare_failure_prompt,
    build_failure_prompt,
    ask_ai,
    set_notch_size,
    set_notch_visible,
    notch_metrics,
    preview_notch_placement,
    set_display_mode,
    set_widget_visible,
    open_settings,
    open_external,
    quit_app,
    log_path,
);

const NOTCH_AND_WIDGET: &[&str] = &[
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
    "open_external",
    "get_config",
    "open_settings",
    "quit_app",
    "set_display_mode",
];

/// The window -> commands table: what each window's frontend calls.
fn allowed(label: &str) -> Vec<&'static str> {
    let mut v = NOTCH_AND_WIDGET.to_vec();
    match label {
        "notch" => v.extend(["notch_metrics", "set_notch_size", "set_notch_visible"]),
        "widget" => v.push("set_widget_visible"),
        "settings" => {
            v = vec![
                "get_config",
                "save_config",
                "validate_ai_command",
                "get_token_states",
                "set_token",
                "clear_token",
                "log_path",
                "preview_notch_placement",
            ]
        }
        _ => unreachable!(),
    }
    v
}

/// The app's own origin as the webview reports it.
#[cfg(windows)]
const ORIGIN: &str = "http://tauri.localhost";
#[cfg(not(windows))]
const ORIGIN: &str = "tauri://localhost";

fn request(cmd: &str) -> InvokeRequest {
    InvokeRequest {
        cmd: cmd.into(),
        callback: CallbackFn(0),
        error: CallbackFn(1),
        url: ORIGIN.parse().unwrap(),
        body: InvokeBody::default(),
        headers: Default::default(),
        invoke_key: INVOKE_KEY.to_string(),
    }
}

/// `generate_context!` may appear only once in a binary.
fn app() -> tauri::App<tauri::test::MockRuntime> {
    mock_builder()
        .invoke_handler(handler())
        .build(tauri::generate_context!())
        .expect("failed to build the app")
}

#[test]
fn each_window_may_call_only_its_own_commands() {
    let app = app();

    for label in ["notch", "widget", "settings"] {
        let window = WebviewWindowBuilder::new(&app, label, WebviewUrl::default())
            .build()
            .unwrap();
        let allowed = allowed(label);
        for cmd in ALL {
            let res = get_ipc_response(&window, request(cmd));
            if allowed.contains(cmd) {
                assert!(res.is_ok(), "{label} must be allowed {cmd}: {res:?}");
            } else {
                let err = res.expect_err(&format!("{label} must be refused {cmd}"));
                assert!(
                    err.to_string().contains("not allowed"),
                    "{label} / {cmd}: unexpected error {err}"
                );
            }
        }
    }
}

fn sorted(mut v: Vec<String>) -> Vec<String> {
    v.sort();
    v
}

fn expected() -> Vec<String> {
    sorted(ALL.iter().map(|s| s.to_string()).collect())
}

#[test]
fn handler_list_in_lib_rs_matches() {
    let src = include_str!("../src/lib.rs");
    let body = src
        .split("generate_handler![")
        .nth(1)
        .expect("generate_handler![ not found in lib.rs")
        .split(']')
        .next()
        .unwrap();
    let names: Vec<String> = body
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            s.strip_prefix("commands::")
                .unwrap_or_else(|| panic!("unexpected entry in generate_handler!: {s:?}"))
                .to_string()
        })
        .collect();
    assert!(!names.is_empty(), "no commands parsed from lib.rs");
    assert_eq!(sorted(names), expected());
}

#[test]
fn manifest_list_in_build_rs_matches() {
    let src = include_str!("../build.rs");
    let body = src
        .split("const COMMANDS: &[&str] = &[")
        .nth(1)
        .expect("COMMANDS not found in build.rs")
        .split("];")
        .next()
        .unwrap();
    let names: Vec<String> = body
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            s.strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or_else(|| panic!("unexpected entry in COMMANDS: {s:?}"))
                .to_string()
        })
        .collect();
    assert!(!names.is_empty(), "no commands parsed from build.rs");
    assert_eq!(sorted(names), expected());
}

/// Window plugin commands, those that change a window and most that read one.
/// The test below proves that these are refused (but the widget's two), not
/// that every command of the plugin is: a command missing from the list, or
/// added by a new Tauri version, is not called. What rules those out is
/// `the_capability_files_grant_exactly_this`, since no file names a permission
/// or a set that could grant them.
const WINDOW_COMMANDS: &[&str] = &[
    "create",
    "get_all_windows",
    "scale_factor",
    "inner_position",
    "outer_position",
    "inner_size",
    "outer_size",
    "is_visible",
    "title",
    "current_monitor",
    "available_monitors",
    "cursor_position",
    "center",
    "set_title",
    "show",
    "hide",
    "close",
    "destroy",
    "set_size",
    "set_position",
    "set_focus",
    "set_focusable",
    "set_fullscreen",
    "set_always_on_top",
    "set_always_on_bottom",
    "set_visible_on_all_workspaces",
    "set_skip_taskbar",
    "set_ignore_cursor_events",
    "set_cursor_position",
    "set_cursor_grab",
    "set_decorations",
    "set_min_size",
    "set_max_size",
    "minimize",
    "maximize",
    "toggle_maximize",
    "internal_toggle_maximize",
    "start_dragging",
    "start_resize_dragging",
];

#[test]
fn no_window_may_call_a_core_window_command_but_the_widgets_two() {
    let app = app();

    for label in ["notch", "widget", "settings"] {
        let window = WebviewWindowBuilder::new(&app, label, WebviewUrl::default())
            .build()
            .unwrap();
        for cmd in WINDOW_COMMANDS {
            let res = get_ipc_response(&window, request(&format!("plugin:window|{cmd}")));
            let refused = res
                .as_ref()
                .err()
                .is_some_and(|e| e.to_string().contains("not allowed"));
            let drag = matches!(*cmd, "start_dragging" | "start_resize_dragging");
            assert_eq!(
                refused,
                !(label == "widget" && drag),
                "{label} / {cmd}: {res:?}"
            );
        }
        // What `listen` and its unlisten call.
        for cmd in ["listen", "unlisten"] {
            let res = get_ipc_response(&window, request(&format!("plugin:event|{cmd}")));
            let refused = res
                .as_ref()
                .err()
                .is_some_and(|e| e.to_string().contains("not allowed"));
            assert!(!refused, "{label} must be allowed event {cmd}: {res:?}");
        }
        // The frontend never emits.
        for cmd in ["emit", "emit_to"] {
            let res = get_ipc_response(&window, request(&format!("plugin:event|{cmd}")));
            let refused = res
                .as_ref()
                .err()
                .is_some_and(|e| e.to_string().contains("not allowed"));
            assert!(refused, "{label} must be refused event {cmd}: {res:?}");
        }
    }
}

/// Why `emit_config` sends one stripped copy instead of a copy per window: the
/// frontend's `listen` names no target, which registers it as `Any`, and Tauri
/// delivers every `emit_to` to such a listener, whoever it is addressed to
/// (`match_any_or_filter` in tauri's `event/listener.rs`, the same test for
/// webview and Rust listeners). If this test starts to fail, that changed.
#[test]
fn an_untargeted_listener_receives_an_emit_to_for_any_window() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tauri::{Emitter, Listener};

    let app = app();
    let heard = Arc::new(AtomicUsize::new(0));
    let count = heard.clone();
    app.listen_any("probe", move |_| {
        count.fetch_add(1, Ordering::SeqCst);
    });

    for label in ["notch", "widget", "settings"] {
        app.emit_to(label, "probe", ()).unwrap();
    }

    assert_eq!(heard.load(Ordering::SeqCst), 3);
}

/// File name, identifier, windows and sorted permissions of every file in
/// `capabilities/`.
const CAPABILITIES: &[(&str, &str, &[&str], &[&str])] = &[
    (
        "default.json",
        "default",
        &["notch", "widget", "settings"],
        &["core:event:allow-listen", "core:event:allow-unlisten"],
    ),
    (
        "notch.json",
        "notch",
        &["notch"],
        &[
            "allow-ask-ai",
            "allow-build-failure-prompt",
            "allow-cancel-job",
            "allow-cancel-pipeline",
            "allow-get-config",
            "allow-get-snapshot",
            "allow-job-trace",
            "allow-notch-metrics",
            "allow-open-external",
            "allow-open-settings",
            "allow-play-job",
            "allow-prepare-failure-prompt",
            "allow-quit-app",
            "allow-refresh-now",
            "allow-retry-job",
            "allow-retry-pipeline",
            "allow-set-display-mode",
            "allow-set-notch-size",
            "allow-set-notch-visible",
        ],
    ),
    (
        "settings.json",
        "settings",
        &["settings"],
        &[
            "allow-clear-token",
            "allow-get-config",
            "allow-get-token-states",
            "allow-log-path",
            "allow-preview-notch-placement",
            "allow-save-config",
            "allow-set-token",
            "allow-validate-ai-command",
        ],
    ),
    (
        "widget.json",
        "widget",
        &["widget"],
        &[
            "allow-ask-ai",
            "allow-build-failure-prompt",
            "allow-cancel-job",
            "allow-cancel-pipeline",
            "allow-get-config",
            "allow-get-snapshot",
            "allow-job-trace",
            "allow-open-external",
            "allow-open-settings",
            "allow-play-job",
            "allow-prepare-failure-prompt",
            "allow-quit-app",
            "allow-refresh-now",
            "allow-retry-job",
            "allow-retry-pipeline",
            "allow-set-display-mode",
            "allow-set-widget-visible",
            "core:window:allow-start-dragging",
            "core:window:allow-start-resize-dragging",
        ],
    ),
];

#[test]
fn the_capability_files_grant_exactly_this() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("capabilities");
    let strings = |value: &serde_json::Value| -> Vec<String> {
        value
            .as_array()
            .expect("a list")
            .iter()
            .map(|v| v.as_str().expect("a plain name").to_string())
            .collect()
    };

    let mut files = Vec::new();
    for entry in std::fs::read_dir(&dir).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        let (_, identifier, windows, permissions) = CAPABILITIES
            .iter()
            .find(|c| c.0 == name)
            .unwrap_or_else(|| panic!("unknown file in capabilities/: {name}"));
        let text = std::fs::read_to_string(dir.join(&name)).unwrap();
        let file: serde_json::Value = serde_json::from_str(&text).unwrap();
        // Each would widen or move who gets the permissions.
        for key in ["remote", "webviews", "platforms", "local"] {
            assert!(file.get(key).is_none(), "{name} must not set {key}");
        }
        assert_eq!(file["identifier"], *identifier, "{name}");
        assert_eq!(strings(&file["windows"]), *windows, "{name}");
        assert_eq!(
            sorted(strings(&file["permissions"])),
            *permissions,
            "{name}"
        );
        files.push(name);
    }
    assert_eq!(files.len(), CAPABILITIES.len(), "{files:?}");
}
