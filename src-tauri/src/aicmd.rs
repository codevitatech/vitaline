//! Validation of the user's AI tool command (Settings > Labs).
//!
//! The command is a list of arguments, one per line, and exactly one line is
//! `{prompt}`. Saving the settings stores the command as typed; this module is
//! the judge the settings window asks while the user types and the hand-off
//! asks again before every launch, so the UI only shows the result and never
//! decides. Nothing here starts the tool: it only finds the program and checks
//! the arguments.
//!
//! Platform differences (Windows paths, `PATHEXT`) live in plain functions
//! that take the platform as a parameter and are chosen with `cfg!`, so they
//! compile and are tested on every host.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::path::{Path, PathBuf};

/// The line that is replaced by the prompt when the tool is started.
pub const PROMPT_PLACEHOLDER: &str = "{prompt}";

/// Size limits for the command; `AppConfig::sanitized` drops a longer one.
pub const MAX_COMMAND_LINES: usize = 64;
pub const MAX_LINE_BYTES: usize = 4096;

/// How long the login shell may take to print its `PATH`, and how much of its
/// output is read (macOS only; the cap is also used by the tests).
#[cfg(target_os = "macos")]
const LOGIN_SHELL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);
#[cfg(target_os = "macos")]
const LOGIN_SHELL_MAX_BYTES: u64 = 64 * 1024;

/// A user-facing validation message, shown as is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandError(String);

impl fmt::Display for CommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CommandError {}

/// A command that passed every rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidCommand {
    /// Absolute path of the program.
    pub program: PathBuf,
    /// The remaining lines, `{prompt}` still in place.
    pub args: Vec<String>,
    /// File stem of the first line (`claude.exe` becomes `claude`).
    pub tool_name: String,
}

// The lists below are a guardrail, not a security boundary: a wrapper such as
// `sh -c` gets past any list. The hand-off shows the user the whole command,
// with keys masked, before it runs. Names are compared after `normalize`, so
// `--approval-mode`, `--approvalMode` and `--approval_mode` are one flag.

/// Flags that let the tool act without asking, refused in any form
/// (`--yolo`, `--yolo=true`).
const REFUSED_FLAGS: &[&str] = &[
    "dangerouslyskippermissions",
    "allowdangerouslyskippermissions",
    "trustalltools",
    "yolo",
    "dangerouslybypassapprovalsandsandbox",
    "fullauto",
    "allowalltools",
];

/// Flags refused only with one of these (normalized) values. Short flags keep
/// their dash.
const REFUSED_FLAG_VALUES: &[(&str, &[&str])] = &[
    ("permissionmode", &["bypasspermissions", "acceptedits"]),
    ("approvalmode", &["yolo", "autoedit"]),
    ("mode", &["auto", "acceptedits"]),
    ("askforapproval", &["never"]),
    ("-a", &["never"]),
    ("sandbox", &["dangerfullaccess"]),
    ("-s", &["dangerfullaccess"]),
];

pub fn validate(argv: &[String]) -> Result<ValidCommand, CommandError> {
    let windows = cfg!(windows);
    validate_with(argv, &search_dirs(), pathext(windows).as_deref(), windows)
}

/// Why a Windows batch file (`.bat`, `.cmd`) cannot be the tool: std refuses a
/// batch-file argument with a line break, and every prompt has several lines.
/// `None` for anything else, and on other platforms.
pub fn batch_refusal(program: &Path, windows: bool) -> Option<String> {
    let name = program.file_name()?.to_string_lossy();
    let lower = name.to_ascii_lowercase();
    (windows && (lower.ends_with(".cmd") || lower.ends_with(".bat"))).then(|| {
        format!(
            "{name} is a batch file, which cannot take a multi-line prompt. Use the tool's .exe, \
             or put node.exe on the first line and the script's full path on the next."
        )
    })
}

/// `validate` with the search path and the platform given, so tests need no
/// real environment.
fn validate_with(
    argv: &[String],
    path_var: &OsStr,
    pathext: Option<&str>,
    windows: bool,
) -> Result<ValidCommand, CommandError> {
    let first = match argv.first() {
        Some(first) if !first.trim().is_empty() => first,
        _ => {
            return Err(CommandError(
                "Enter your AI tool's command, one argument per line".to_string(),
            ))
        }
    };
    if too_long(argv) {
        return Err(CommandError(format!(
            "The command is too long: at most {MAX_COMMAND_LINES} lines of {MAX_LINE_BYTES} bytes"
        )));
    }
    let args = &argv[1..];

    check_flags(args)?;

    if argv.iter().filter(|l| *l == PROMPT_PLACEHOLDER).count() != 1 {
        return Err(CommandError(
            "One line must be exactly {prompt}, once".to_string(),
        ));
    }

    let tool_name = Path::new(first.trim())
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| first.trim().to_string());
    match find_program(first.trim(), path_var, pathext, windows) {
        Some(program) => {
            if let Some(refusal) = batch_refusal(&program, windows) {
                return Err(CommandError(refusal));
            }
            Ok(ValidCommand {
                program,
                args: args.to_vec(),
                tool_name,
            })
        }
        None => Err(CommandError(format!(
            "{tool_name} was not found on this computer"
        ))),
    }
}

/// Refuses arguments that let the tool act without asking. The hand-off helper
/// checks again just before it starts the tool.
pub fn check_flags(args: &[String]) -> Result<(), CommandError> {
    match refused_flag(args) {
        Some(flag) => Err(CommandError(format!(
            "{flag} lets the tool act without asking; remove it"
        ))),
        None => Ok(()),
    }
}

/// Whether the command is over the size limits.
pub fn too_long(argv: &[String]) -> bool {
    argv.len() > MAX_COMMAND_LINES || argv.iter().any(|l| l.len() > MAX_LINE_BYTES)
}

/// Lower case without `-` and `_`: one spelling for kebab, snake and camel
/// case flags and values.
fn normalize(raw: &str) -> String {
    raw.chars()
        .filter(|c| *c != '-' && *c != '_')
        .flat_map(char::to_lowercase)
        .collect()
}

/// The refused flag as shown to the user, or `None`: the name for a flag with
/// its value on the next line, the whole line for a joined form or a cluster.
fn refused_flag(args: &[String]) -> Option<String> {
    for (i, arg) in args.iter().enumerate() {
        let arg = arg.trim();
        if !arg.starts_with('-') {
            continue;
        }
        let (name, joined) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (arg, None),
        };
        // A short flag cluster such as `-dy` carries `-y`. Longer single-dash
        // words (`-type`, `-verbosity`) are Go-style long flags, not clusters.
        if !name.starts_with("--")
            && (2..=4).contains(&name.len())
            && name[1..].chars().all(|c| c.is_ascii_alphabetic())
            && name[1..].contains('y')
        {
            return Some(arg.to_string());
        }
        // Codex sets approval and sandbox through `-c key=value`; the value
        // may follow on the next line, after `=`, or touch the flag.
        let config_value = if name == "-c" || name == "--config" {
            joined.or_else(|| args.get(i + 1).map(|v| v.as_str()))
        } else if name.starts_with("-c") && !name.starts_with("--") {
            Some(&arg[2..])
        } else {
            None
        };
        if config_value.is_some_and(sets_unsafe_config) {
            return Some(if joined.is_some() || name.len() > 2 {
                arg.to_string()
            } else {
                name.to_string()
            });
        }
        let key = match name.strip_prefix("--") {
            Some(long) => normalize(long),
            None => name.to_string(),
        };
        if REFUSED_FLAGS.contains(&key.as_str()) {
            return Some(arg.to_string());
        }
        for (flag, values) in REFUSED_FLAG_VALUES {
            // A short flag with its value attached: `-anever`.
            if !flag.starts_with("--")
                && flag.len() == 2
                && name.len() > 2
                && name.starts_with(flag)
                && values.contains(&normalize(&name[2..]).as_str())
            {
                return Some(arg.to_string());
            }
            if key != *flag {
                continue;
            }
            match joined {
                Some(value) if values.contains(&normalize(value).as_str()) => {
                    return Some(arg.to_string());
                }
                None => {
                    let next = args.get(i + 1).map(|v| normalize(v));
                    if next.is_some_and(|v| values.contains(&v.as_str())) {
                        return Some(name.to_string());
                    }
                }
                Some(_) => {}
            }
        }
    }
    None
}

/// Whether a `-c key=value` override turns off approvals or the sandbox.
fn sets_unsafe_config(value: &str) -> bool {
    let squashed: String = value
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '"' && *c != '\'')
        .collect();
    let squashed = normalize(&squashed);
    squashed.contains("approvalpolicy=never") || squashed.contains("sandboxmode=dangerfullaccess")
}

/// A Windows drive path (`C:\x`, `C:/x`).
fn is_drive_path(name: &str) -> bool {
    let b = name.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
}

/// An absolute path is used as is; a bare name is searched in `path_var`. A
/// relative path with a separator is never resolved: it would depend on the
/// folder the app happens to run in.
///
/// Windows refuses network and device paths (`\\host\share`, `\\?\`, `\\.\`):
/// looking at a UNC path opens a connection that sends the user's credentials
/// to that host. A bare name with a `:` (`D:evil.exe`) is drive-relative and
/// would make `join` replace the folder.
fn find_program(
    name: &str,
    path_var: &OsStr,
    pathext: Option<&str>,
    windows: bool,
) -> Option<PathBuf> {
    if windows {
        // Only a drive path is absolute here. Any other name that starts with
        // a separator, in either direction and in any mix (`\\host`, `//host`,
        // `/\host`, `\?\`), is a network or device path, or rooted on the
        // current drive, and none of those are looked at.
        if name.starts_with('\\') || name.starts_with('/') {
            return None;
        }
        if is_drive_path(name) {
            let path = Path::new(name);
            return is_runnable(path).then(|| path.to_path_buf());
        }
        if name.contains(':') {
            return None;
        }
    }
    let path = Path::new(name);
    if path.is_absolute() {
        return is_runnable(path).then(|| path.to_path_buf());
    }
    if name.contains('/') || name.contains('\\') {
        return None;
    }
    let exts: Vec<&str> = pathext
        .map(|p| p.split(';').filter(|e| !e.is_empty()).collect())
        .unwrap_or_default();
    for dir in std::env::split_paths(path_var) {
        if !dir.is_absolute() {
            continue;
        }
        let mut candidates = Vec::new();
        if pathext.is_some() {
            // Windows: a file without a runnable extension cannot be started
            // (npm leaves an extensionless shell shim next to its .cmd).
            let lower = name.to_ascii_lowercase();
            if exts
                .iter()
                .any(|e| lower.ends_with(&e.to_ascii_lowercase()))
            {
                candidates.push(dir.join(name));
            }
            candidates.extend(exts.iter().map(|ext| dir.join(format!("{name}{ext}"))));
        } else {
            candidates.push(dir.join(name));
        }
        if let Some(found) = candidates
            .into_iter()
            .find(|c| c.is_absolute() && is_runnable(c))
        {
            // The candidate carries PATHEXT's spelling (`claude.EXE`); show
            // and run the file as it is named on disk.
            return Some(if pathext.is_some() {
                spelled_as_on_disk(&found)
            } else {
                found
            });
        }
    }
    None
}

/// `path` with its file name as the folder spells it, matched without regard
/// to ASCII case; `path` itself when the folder cannot be read or holds no
/// such entry. Only the last component is looked up.
fn spelled_as_on_disk(path: &Path) -> PathBuf {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return path.to_path_buf();
    };
    let wanted = name.to_string_lossy();
    std::fs::read_dir(dir)
        .ok()
        .and_then(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name())
                .find(|entry| entry.to_string_lossy().eq_ignore_ascii_case(&wanted))
        })
        .map(|real| dir.join(real))
        .unwrap_or_else(|| path.to_path_buf())
}

fn is_runnable(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

/// `PATHEXT` on Windows (with the usual default), `None` elsewhere.
fn pathext(windows: bool) -> Option<String> {
    windows.then(|| std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string()))
}

/// The process `PATH`, plus the login shell's on macOS.
fn search_dirs() -> OsString {
    let dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    // Shadowed, not `mut`: only macOS adds to the list, and an unused `mut`
    // fails clippy on the other platforms.
    #[cfg(target_os = "macos")]
    let dirs = {
        let mut dirs = dirs;
        if let Some(login) = login_shell_path() {
            dirs.extend(std::env::split_paths(login));
        }
        dirs
    };
    std::env::join_paths(dirs).unwrap_or_default()
}

/// The login shell's `PATH`, read once per run: the settings window validates
/// on every pause in typing, and a shell start must not repeat that often.
#[cfg(target_os = "macos")]
fn login_shell_path() -> Option<&'static OsString> {
    static PATH: std::sync::OnceLock<Option<OsString>> = std::sync::OnceLock::new();
    PATH.get_or_init(read_login_shell_path).as_ref()
}

/// A GUI app on macOS gets a minimal `PATH`, so Homebrew and npm folders are
/// missing. The command is fixed text; `$SHELL` is only the program. Not
/// built or run on other platforms, and never in tests.
///
/// The output is read on its own thread under a deadline: a profile that
/// leaves a background process holding stdout would block a plain read for
/// ever. The shell gets its own process group so the timeout can end its
/// children too.
#[cfg(target_os = "macos")]
fn read_login_shell_path() -> Option<OsString> {
    use std::io::Read;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let shell = PathBuf::from(std::env::var_os("SHELL")?);
    if !shell.is_absolute() {
        return None;
    }
    let mut child = Command::new(shell)
        .args(["-l", "-c", "printf %s \"$PATH\""])
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    // The reader appends to a shared buffer, so what arrived before the
    // deadline is kept even when the pipe never closes.
    let buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let (tx, rx) = std::sync::mpsc::channel();
    let reader_buf = std::sync::Arc::clone(&buf);
    std::thread::spawn(move || {
        let mut chunk = [0u8; 4096];
        while let Ok(n) = stdout.read(&mut chunk) {
            let Ok(mut out) = reader_buf.lock() else {
                break;
            };
            if n == 0 || out.len() as u64 > LOGIN_SHELL_MAX_BYTES {
                break;
            }
            out.extend_from_slice(&chunk[..n]);
        }
        let _ = tx.send(());
    });
    let finished = rx.recv_timeout(LOGIN_SHELL_TIMEOUT).is_ok();

    // On a timeout the group is killed even when the shell itself has
    // already exited: a profile may have left a background process holding
    // stdout. While any member lives the group id stays the shell's pid, so
    // it cannot belong to anyone else. After a normal end nothing is left.
    if !finished || child.try_wait().ok().flatten().is_none() {
        let _ = Command::new("/bin/kill")
            .args(["-KILL", "--", &format!("-{}", child.id())])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = child.kill();
    }
    let _ = child.wait();

    let out = buf.lock().ok()?.clone();
    if out.len() as u64 > LOGIN_SHELL_MAX_BYTES {
        return None;
    }
    // Shell start-up files may print text first; the PATH is the last line.
    let text = String::from_utf8(out).ok()?;
    let line = text.lines().last()?.trim();
    (!line.is_empty()).then(|| OsString::from(line))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    /// A folder holding fake executables, removed on drop.
    struct Bin(PathBuf);

    impl Bin {
        fn new(tag: &str, files: &[&str]) -> Self {
            let dir =
                std::env::temp_dir().join(format!("vitaline-aicmd-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            for f in files {
                let p = dir.join(f);
                std::fs::write(&p, "#!/bin/sh\n").unwrap();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
                }
            }
            Bin(dir)
        }

        fn path(&self) -> OsString {
            self.0.clone().into_os_string()
        }
    }

    impl Drop for Bin {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn err(argv: &[&str], bin: &Bin, pathext: Option<&str>) -> String {
        validate_with(&lines(argv), &bin.path(), pathext, pathext.is_some())
            .unwrap_err()
            .to_string()
    }

    #[test]
    fn empty_command_asks_for_one() {
        let bin = Bin::new("empty", &[]);
        let msg = "Enter your AI tool's command, one argument per line";
        assert_eq!(err(&[], &bin, None), msg);
        assert_eq!(err(&["  ", "{prompt}"], &bin, None), msg);
    }

    #[test]
    fn refused_flags_are_named() {
        let bin = Bin::new("refused", &["claude"]);
        let cases: &[(&[&str], &str)] = &[
            (
                &["claude", "--dangerously-skip-permissions", "{prompt}"],
                "--dangerously-skip-permissions",
            ),
            (
                &["claude", "--allow-dangerously-skip-permissions", "{prompt}"],
                "--allow-dangerously-skip-permissions",
            ),
            (
                &[
                    "claude",
                    "--permission-mode",
                    "bypassPermissions",
                    "{prompt}",
                ],
                "--permission-mode",
            ),
            (
                &["claude", "--permission-mode", "acceptEdits", "{prompt}"],
                "--permission-mode",
            ),
            (
                &["claude", "--permission-mode=bypassPermissions", "{prompt}"],
                "--permission-mode=bypassPermissions",
            ),
            (
                &["claude", "--permission-mode=acceptEdits", "{prompt}"],
                "--permission-mode=acceptEdits",
            ),
            (
                &["tool", "--trust-all-tools", "{prompt}"],
                "--trust-all-tools",
            ),
            (&["tool", "--yolo", "{prompt}"], "--yolo"),
            (&["tool", "-y", "{prompt}"], "-y"),
            (
                &["tool", "--approval-mode", "yolo", "{prompt}"],
                "--approval-mode",
            ),
            (
                &["tool", "--approval-mode=auto_edit", "{prompt}"],
                "--approval-mode=auto_edit",
            ),
            (&["tool", "--mode", "auto", "{prompt}"], "--mode"),
            (
                &["tool", "--mode=accept-edits", "{prompt}"],
                "--mode=accept-edits",
            ),
        ];
        for (argv, flag) in cases {
            assert_eq!(
                err(argv, &bin, None),
                format!("{flag} lets the tool act without asking; remove it"),
                "{argv:?}"
            );
        }
    }

    #[test]
    fn safe_values_of_guarded_flags_pass() {
        let bin = Bin::new("safe", &["claude"]);
        for argv in [
            ["claude", "--permission-mode", "plan", "{prompt}"],
            ["claude", "--permission-mode=plan", "{prompt}", "--x"],
        ] {
            assert!(
                validate_with(&lines(&argv), &bin.path(), None, false).is_ok(),
                "{argv:?}"
            );
        }
    }

    #[test]
    fn prompt_must_be_one_whole_line() {
        let bin = Bin::new("prompt", &["claude"]);
        let msg = "One line must be exactly {prompt}, once";
        assert_eq!(err(&["claude", "-p"], &bin, None), msg);
        assert_eq!(err(&["claude", "{prompt}", "{prompt}"], &bin, None), msg);
        assert_eq!(err(&["claude", "--x={prompt}"], &bin, None), msg);
        assert_eq!(err(&["claude", "ask {prompt}"], &bin, None), msg);
    }

    #[test]
    fn refused_flag_is_reported_before_a_missing_prompt() {
        let bin = Bin::new("order", &[]);
        assert_eq!(
            err(&["nope", "--yolo"], &bin, None),
            "--yolo lets the tool act without asking; remove it"
        );
    }

    #[test]
    fn missing_program_is_named_by_its_stem() {
        let bin = Bin::new("missing", &[]);
        assert_eq!(
            err(&["nope.exe", "{prompt}"], &bin, None),
            "nope was not found on this computer"
        );
        assert_eq!(
            err(&["./relative/tool", "{prompt}"], &bin, None),
            "tool was not found on this computer"
        );
    }

    #[test]
    fn finds_a_program_on_the_path() {
        let bin = Bin::new("onpath", &["claude"]);
        let ok = validate_with(
            &lines(&["claude", "-p", "{prompt}"]),
            &bin.path(),
            None,
            false,
        )
        .unwrap();
        assert_eq!(ok.program, bin.0.join("claude"));
        assert_eq!(ok.args, lines(&["-p", "{prompt}"]));
        assert_eq!(ok.tool_name, "claude");
    }

    #[test]
    fn absolute_path_is_used_as_is() {
        let bin = Bin::new("abs", &["claude.exe"]);
        let abs = bin.0.join("claude.exe");
        let argv = lines(&[abs.to_str().unwrap(), "{prompt}"]);
        let ok = validate_with(&argv, OsStr::new(""), None, false).unwrap();
        assert_eq!(ok.program, abs);
        assert_eq!(ok.tool_name, "claude");
        let gone = bin.0.join("gone");
        let argv = lines(&[gone.to_str().unwrap(), "{prompt}"]);
        assert_eq!(
            validate_with(&argv, OsStr::new(""), None, false)
                .unwrap_err()
                .to_string(),
            "gone was not found on this computer"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_file_that_is_not_executable_is_not_found() {
        let bin = Bin::new("noexec", &[]);
        std::fs::write(bin.0.join("tool"), "x").unwrap();
        assert_eq!(
            err(&["tool", "{prompt}"], &bin, None),
            "tool was not found on this computer"
        );
    }

    #[test]
    fn pathext_supplies_the_extension() {
        // Lower case on both sides: Linux file systems are case-sensitive.
        let bin = Bin::new("pathext", &["claude.exe", "other"]);
        let ext = Some(".com;.exe;.cmd");
        let ok = validate_with(&lines(&["claude", "{prompt}"]), &bin.path(), ext, true).unwrap();
        assert_eq!(ok.program, bin.0.join("claude.exe"));
        assert_eq!(ok.tool_name, "claude");
        // An extensionless file is not runnable when PATHEXT is in force.
        assert_eq!(
            err(&["other", "{prompt}"], &bin, ext),
            "other was not found on this computer"
        );
        // The full file name works when its extension is listed.
        assert!(validate_with(&lines(&["claude.exe", "{prompt}"]), &bin.path(), ext, true).is_ok());
    }

    #[test]
    fn a_batch_file_is_refused_on_windows_and_only_there() {
        let bin = Bin::new("batch", &["claude.cmd", "old.bat"]);
        let ext = Some(".exe;.cmd;.bat");
        for (name, file) in [("claude", "claude.cmd"), ("old.bat", "old.bat")] {
            assert_eq!(
                validate_with(&lines(&[name, "{prompt}"]), &bin.path(), ext, true)
                    .unwrap_err()
                    .to_string(),
                format!(
                    "{file} is a batch file, which cannot take a multi-line prompt. Use the \
                     tool's .exe, or put node.exe on the first line and the script's full path \
                     on the next."
                )
            );
        }
        assert_eq!(batch_refusal(Path::new("x/tool.exe"), true), None);
        assert_eq!(batch_refusal(Path::new("x/tool.cmd"), false), None);
    }

    #[test]
    fn windows_refuses_network_device_and_drive_relative_names() {
        let bin = Bin::new("winpaths", &["evil.exe"]);
        let ext = Some(".exe");
        for name in [
            "\\\\host\\share\\a.exe",
            "//host/share/a.exe",
            "\\\\?\\C:\\a.exe",
            "\\\\.\\pipe\\a",
            "D:evil.exe",
            "/\\host\\share\\a.exe",
            "\\/host/share/a.exe",
            "/rooted/on/this/drive.exe",
        ] {
            assert!(
                err(&[name, "{prompt}"], &bin, ext).ends_with("was not found on this computer"),
                "{name}"
            );
        }
        // A drive path is looked at, but this host has no such file.
        assert!(err(&["C:\\nope\\a.exe", "{prompt}"], &bin, ext).contains("not found"));
    }

    // The tests below use the real Windows `PATH` and `PATHEXT` through
    // `validate`, which the settings window calls; the others pass them in.

    #[cfg(windows)]
    fn real(argv: &[&str]) -> Result<ValidCommand, CommandError> {
        validate(&lines(argv))
    }

    #[cfg(windows)]
    #[test]
    fn windows_finds_a_system_program_on_the_real_path() {
        // Assumes a standard Windows: `SystemRoot` set and `cmd.exe` in it.
        // Which `cmd.exe` the search finds depends on the machine's `PATH`,
        // so a bare name only has to resolve to some absolute `cmd.exe`.
        let system = std::env::var("SystemRoot")
            .map(|root| Path::new(&root).join("System32").join("cmd.exe"))
            .expect("SystemRoot is set on Windows");
        // A drive path is used as typed, so its `/` stay.
        let same = |p: &Path| {
            p.to_string_lossy()
                .replace('/', "\\")
                .eq_ignore_ascii_case(&system.to_string_lossy())
        };
        for name in ["cmd", "cmd.exe", "CMD"] {
            let ok = real(&[name, "{prompt}"]).unwrap_or_else(|e| panic!("{name}: {e}"));
            let found = ok.program.to_string_lossy().to_ascii_lowercase();
            assert!(
                ok.program.is_absolute() && found.ends_with("\\cmd.exe"),
                "{name}: {}",
                ok.program.display()
            );
            assert_eq!(ok.tool_name.to_ascii_lowercase(), "cmd");
        }
        let abs = system.to_str().unwrap();
        assert!(same(&real(&[abs, "{prompt}"]).unwrap().program));
        // Forward slashes are a drive path too.
        assert!(same(
            &real(&[abs.replace('\\', "/").as_str(), "{prompt}"])
                .unwrap()
                .program
        ));
    }

    #[cfg(windows)]
    #[test]
    fn windows_refuses_the_npm_cmd_shim_with_the_real_pathext() {
        // npm puts an extensionless shell script next to `claude.cmd`; only
        // the .cmd can be started on Windows, and a batch file cannot take the
        // prompt. Needs `.CMD` in the machine's `PATHEXT`.
        let bin = Bin::new("npmshim", &["claude", "claude.cmd"]);
        let ext = pathext(true);
        if !ext
            .as_deref()
            .is_some_and(|e| e.to_ascii_lowercase().split(';').any(|x| x == ".cmd"))
        {
            eprintln!("skipped: PATHEXT has no .CMD on this machine: {ext:?}");
            return;
        }
        let refused = validate_with(
            &lines(&["claude", "{prompt}"]),
            &bin.path(),
            ext.as_deref(),
            true,
        )
        .unwrap_err()
        .to_string();
        assert!(
            refused
                .to_ascii_lowercase()
                .starts_with("claude.cmd is a batch file"),
            "{refused}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_refuses_network_and_device_paths_with_the_real_environment() {
        for name in [
            "\\\\host\\share\\a.exe",
            "//host/share/a.exe",
            "\\\\?\\C:\\Windows\\System32\\cmd.exe",
            "\\\\.\\C:\\Windows\\System32\\cmd.exe",
            "C:cmd.exe",
            "\\Windows\\System32\\cmd.exe",
        ] {
            let msg = real(&[name, "{prompt}"]).unwrap_err().to_string();
            assert!(
                msg.ends_with("was not found on this computer"),
                "{name}: {msg}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_a_folder_is_not_runnable() {
        // The `not(unix)` arm of `is_runnable`: any file runs, a folder does not.
        let bin = Bin::new("folder", &["tool.exe"]);
        std::fs::create_dir(bin.0.join("dir.exe")).unwrap();
        // A fixed PATHEXT: this test is about files and folders, not the
        // machine's extension list.
        let ext = Some(".exe;.cmd".to_string());
        assert!(validate_with(
            &lines(&["tool", "{prompt}"]),
            &bin.path(),
            ext.as_deref(),
            true
        )
        .is_ok());
        assert_eq!(
            err(&["dir", "{prompt}"], &bin, ext.as_deref()),
            "dir was not found on this computer"
        );
    }

    #[test]
    fn the_found_program_keeps_its_spelling_on_disk() {
        let bin = Bin::new("spelling", &["Claude.exe"]);
        // Linux file systems are case-sensitive: there the candidate must
        // already exist with that spelling, so only the lookup is tested.
        assert_eq!(
            spelled_as_on_disk(&bin.0.join("claude.EXE")),
            bin.0.join("Claude.exe")
        );
        assert_eq!(
            spelled_as_on_disk(&bin.0.join("gone.exe")),
            bin.0.join("gone.exe")
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_shows_the_file_name_not_the_pathext_spelling() {
        let bin = Bin::new("pathextcase", &["tool.exe"]);
        let ok = validate_with(
            &lines(&["tool", "{prompt}"]),
            &bin.path(),
            Some(".COM;.EXE;.CMD"),
            true,
        )
        .unwrap();
        assert_eq!(ok.program, bin.0.join("tool.exe"));
    }

    #[test]
    fn drive_paths_are_recognised() {
        assert!(is_drive_path("C:\\tools\\a.exe"));
        assert!(is_drive_path("d:/tools/a.exe"));
        assert!(!is_drive_path("D:evil.exe"));
        assert!(!is_drive_path("\\\\host\\share"));
    }

    #[test]
    fn more_refused_forms() {
        let bin = Bin::new("refused2", &["tool"]);
        let cases: &[(&[&str], &str)] = &[
            (&["tool", "--yolo=true", "{prompt}"], "--yolo=true"),
            (
                &["tool", "--dangerously-skip-permissions=true", "{prompt}"],
                "--dangerously-skip-permissions=true",
            ),
            (
                &["tool", "--trust-all-tools=1", "{prompt}"],
                "--trust-all-tools=1",
            ),
            (&["tool", "-dy", "{prompt}"], "-dy"),
            (&["tool", "-sy", "{prompt}"], "-sy"),
            (
                &["tool", "--approvalMode", "yolo", "{prompt}"],
                "--approvalMode",
            ),
            (
                &["tool", "--permissionMode=bypassPermissions", "{prompt}"],
                "--permissionMode=bypassPermissions",
            ),
            (
                &[
                    "tool",
                    "--dangerously-bypass-approvals-and-sandbox",
                    "{prompt}",
                ],
                "--dangerously-bypass-approvals-and-sandbox",
            ),
            (&["tool", "--full-auto", "{prompt}"], "--full-auto"),
            (
                &["tool", "--ask-for-approval", "never", "{prompt}"],
                "--ask-for-approval",
            ),
            (&["tool", "-a", "never", "{prompt}"], "-a"),
            (
                &["tool", "--sandbox", "danger-full-access", "{prompt}"],
                "--sandbox",
            ),
            (&["tool", "-s", "danger-full-access", "{prompt}"], "-s"),
            (
                &["tool", "--sandbox=danger-full-access", "{prompt}"],
                "--sandbox=danger-full-access",
            ),
            (&["tool", "-anever", "{prompt}"], "-anever"),
            (
                &["tool", "-sdanger-full-access", "{prompt}"],
                "-sdanger-full-access",
            ),
            (&["tool", "-c", "approval_policy=never", "{prompt}"], "-c"),
            (
                &[
                    "tool",
                    "--config",
                    "sandbox_mode=\"danger-full-access\"",
                    "{prompt}",
                ],
                "--config",
            ),
            (
                &["tool", "--config=approval_policy=\"never\"", "{prompt}"],
                "--config=approval_policy=\"never\"",
            ),
            (
                &["tool", "-capproval_policy=never", "{prompt}"],
                "-capproval_policy=never",
            ),
            (
                &["tool", "--allow-all-tools", "{prompt}"],
                "--allow-all-tools",
            ),
        ];
        for (argv, flag) in cases {
            assert_eq!(
                err(argv, &bin, None),
                format!("{flag} lets the tool act without asking; remove it"),
                "{argv:?}"
            );
        }
        // Safe neighbours still pass.
        let safe: [&[&str]; 6] = [
            &["tool", "--sandbox", "read-only", "{prompt}"],
            &["tool", "-a", "on-request", "{prompt}"],
            &["tool", "-i", "{prompt}"],
            &["tool", "-type", "x", "{prompt}"],
            &["tool", "-system", "-verbosity", "{prompt}"],
            &["tool", "-c", "model=\"o3\"", "{prompt}"],
        ];
        for argv in safe {
            assert!(
                validate_with(&lines(argv), &bin.path(), None, false).is_ok(),
                "{argv:?}"
            );
        }
    }

    #[test]
    fn oversized_commands_are_refused() {
        let bin = Bin::new("big", &["tool"]);
        let mut many = vec!["tool".to_string()];
        many.extend((0..MAX_COMMAND_LINES).map(|_| "a".to_string()));
        many.push("{prompt}".to_string());
        assert!(validate_with(&many, &bin.path(), None, false)
            .unwrap_err()
            .to_string()
            .starts_with("The command is too long"));
        let long = vec![
            "tool".to_string(),
            "x".repeat(MAX_LINE_BYTES + 1),
            "{prompt}".to_string(),
        ];
        assert!(too_long(&long));
        assert!(!too_long(&lines(&["tool", "{prompt}"])));
    }
}
