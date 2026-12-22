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

#[test]
fn each_window_may_call_only_its_own_commands() {
    let app = mock_builder()
        .invoke_handler(handler())
        .build(tauri::generate_context!())
        .expect("failed to build the app");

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
