// Don't open a background console window in release builds on Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // The AI hand-off runs in its own window as `--ai-handoff <dir>`: handled
    // before `run()`, so the app and its single-instance plugin never start.
    let mut args = std::env::args_os().skip(1).peekable();
    // The release build on Windows has no console of its own.
    vitaline_lib::attach_helper_console(args.peek());
    if let Some(code) = vitaline_lib::helper_mode(args) {
        std::process::exit(code);
    }
    vitaline_lib::run()
}
