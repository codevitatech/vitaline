use std::collections::{HashMap, HashSet};
// Only the Windows/Linux `notch_revealed` field below uses this; on macOS an
// unconditional import is an unused-import warning, and `cargo clippy -- -D
// warnings` (see CONTRIBUTING.md) turns that into a failure.
#[cfg(not(target_os = "macos"))]
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::{Mutex, RwLock};
use tokio::sync::Notify;

use crate::aicmd::ValidCommand;
use crate::model::{AiWorkdir, AppConfig, ProviderKind, Snapshot};
use crate::prompt::{Prepared, Sections};

/// Shared state that lives for the whole app lifetime. Held by Tauri via `manage`.
pub struct AppState {
    pub config: RwLock<AppConfig>,
    pub snapshot: RwLock<Snapshot>,
    /// Provider -> token. A provider with no token entered is absent from the map.
    pub tokens: RwLock<HashMap<ProviderKind, String>>,
    /// Provider -> verified username.
    pub usernames: RwLock<HashMap<ProviderKind, String>>,
    /// Project id -> last reported status. Avoids repeating notifications.
    pub last_status: Mutex<HashMap<String, String>>,
    /// Project id -> previously seen MR iids. Only newly opened ones are notified.
    pub seen_merge_requests: Mutex<HashMap<String, HashSet<u64>>>,
    /// The failure prompt last prepared for the preview. Memory only: never
    /// written to disk or logs, never part of an event payload.
    pub prompt: Mutex<PromptCache>,
    pub http: reqwest::Client,
    /// Wakes the poll loop without waiting (a setting changed, manual refresh).
    pub wake: Arc<Notify>,
    /// Has the notch window been shown once at startup yet? Windows/Linux only;
    /// see `commands::set_notch_size`. macOS keeps calling `window.show()`
    /// directly in `setup()`, this field is never read there.
    ///
    /// On Windows, calling `window.show()` right in `setup()` runs before the
    /// WebView2 controller has attached: the HWND gets marked "visible" but
    /// the webview surface never picks that up, leaving the panel permanently
    /// blank. The first real reveal happens once the frontend has loaded and
    /// calls `set_notch_size` -- the IPC call succeeding is proof the webview
    /// is actually ready.
    #[cfg(not(target_os = "macos"))]
    pub notch_revealed: AtomicBool,
}

/// One preview that offers the hand-off.
#[derive(Debug, Clone, PartialEq)]
pub struct Shown {
    /// The number of the view request; the frontend sends it back.
    pub view: u64,
    pub sections: Sections,
    pub command: ValidCommand,
    pub workdir: AiWorkdir,
    /// The prompt exactly as the preview shows it.
    pub text: String,
    pub fits: bool,
}

/// Holds the latest prepared prompt only; a new one replaces the old.
#[derive(Default)]
pub struct PromptCache {
    last_id: u64,
    latest: Option<(u64, Arc<Prepared>)>,
    /// The number of the newest view request.
    last_view: u64,
    /// What the newest preview of prompt `.0` shows. The hand-off launches
    /// this and nothing else, once.
    shown: Option<(u64, Shown)>,
}

impl PromptCache {
    /// Stores `prepared` as the latest and returns its new id with it.
    pub fn store(&mut self, prepared: Prepared) -> (u64, Arc<Prepared>) {
        self.last_id += 1;
        let prepared = Arc::new(prepared);
        self.latest = Some((self.last_id, prepared.clone()));
        self.shown = None;
        (self.last_id, prepared)
    }

    /// Drops the stored prompt (Labs turned off).
    pub fn clear(&mut self) {
        self.latest = None;
        self.shown = None;
    }

    /// Starts a view request: whatever was shown before can no longer be
    /// launched.
    pub fn begin_view(&mut self) -> u64 {
        self.shown = None;
        self.last_view += 1;
        self.last_view
    }

    /// Records what a preview of prompt `id` shows, unless a newer request or
    /// prompt has come since.
    pub fn record(&mut self, id: u64, shown: Shown) {
        if self.get(id).is_some() && shown.view == self.last_view {
            self.shown = Some((id, shown));
        }
    }

    /// Hands out what the preview shows, once, if it is the one asked for.
    pub fn take(&mut self, id: u64, view: u64, sections: Sections) -> Option<Shown> {
        let (prompt, shown) = self.shown.as_ref()?;
        if *prompt != id || shown.view != view || shown.sections != sections {
            return None;
        }
        self.shown.take().map(|(_, shown)| shown)
    }

    /// The prepared prompt with this id, if it is still the latest.
    pub fn get(&self, id: u64) -> Option<Arc<Prepared>> {
        self.latest
            .as_ref()
            .filter(|(latest, _)| *latest == id)
            .map(|(_, p)| p.clone())
    }
}

impl AppState {
    pub fn new(config: AppConfig, tokens: HashMap<ProviderKind, String>) -> Self {
        let http = crate::http_policy::client_builder()
            .redirect(crate::http_policy::redirect_policy())
            .build()
            // Not `unwrap_or_default`: a default client follows every redirect.
            .inspect_err(|e| crate::log::line(&format!("HTTP client could not be built: {e}")))
            .expect("Failed to build the HTTP client");

        Self {
            config: RwLock::new(config),
            snapshot: RwLock::new(Snapshot::default()),
            tokens: RwLock::new(tokens),
            usernames: RwLock::new(HashMap::new()),
            last_status: Mutex::new(HashMap::new()),
            seen_merge_requests: Mutex::new(HashMap::new()),
            prompt: Mutex::new(PromptCache::default()),
            http,
            wake: Arc::new(Notify::new()),
            #[cfg(not(target_os = "macos"))]
            notch_revealed: AtomicBool::new(false),
        }
    }

    /// Clamped again here rather than trusted from the config: this is the
    /// value that actually decides how hard the providers get hit, and it is
    /// read straight off the live config, which a `set_display_mode` or a
    /// tray toggle can write without going through `sanitized`.
    pub fn poll_interval(&self) -> Duration {
        Duration::from_secs(self.config.read().poll_seconds.clamp(
            crate::model::MIN_POLL_SECONDS,
            crate::model::MAX_POLL_SECONDS,
        ))
    }

    /// Re-run the poll loop immediately.
    pub fn wake(&self) {
        self.wake.notify_waiters();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prompt::{prepare, PromptInput};

    fn prepared(job: &str) -> Prepared {
        prepare(PromptInput {
            provider: "GitLab".into(),
            project: "group/app".into(),
            pipeline_id: 1,
            git_ref: "main".into(),
            sha: "0123456789abcdef".into(),
            commit_title: None,
            job_name: job.into(),
            stage: "test".into(),
            duration_s: None,
            log: "boom\n".into(),
            ci_definition: None,
            changed_files: None,
        })
    }

    #[test]
    fn the_prompt_cache_keeps_only_the_latest() {
        let mut cache = PromptCache::default();
        assert!(cache.get(1).is_none());
        let (first, _) = cache.store(prepared("one"));
        assert!(cache.get(first).is_some());
        let (second, _) = cache.store(prepared("two"));
        assert_ne!(first, second);
        assert!(cache.get(first).is_none(), "the older prompt is dropped");
        assert!(cache.get(second).is_some());
        cache.clear();
        assert!(cache.get(second).is_none(), "clear drops the prompt");
    }

    #[test]
    fn a_preview_is_launched_once_and_only_as_shown() {
        let sections = Sections::default();
        let shown = |view| Shown {
            view,
            sections,
            command: ValidCommand {
                program: "/bin/tool".into(),
                args: vec!["{prompt}".into()],
                tool_name: "tool".into(),
            },
            workdir: AiWorkdir::Temp,
            text: "boom".into(),
            fits: true,
        };
        let mut cache = PromptCache::default();
        let (id, _) = cache.store(prepared("one"));

        let old = cache.begin_view();
        let new = cache.begin_view();
        cache.record(id, shown(old));
        assert!(cache.take(id, old, sections).is_none(), "an older request");

        cache.record(id, shown(new));
        let other = Sections {
            log_tail: !sections.log_tail,
            ..sections
        };
        assert!(cache.take(id, new, other).is_none(), "other sections");
        assert!(cache.take(id + 1, new, sections).is_none());
        assert_eq!(cache.take(id, new, sections), Some(shown(new)));
        assert!(cache.take(id, new, sections).is_none(), "one launch");

        let last = cache.begin_view();
        cache.record(id, shown(last));
        cache.begin_view();
        assert!(cache.take(id, last, sections).is_none(), "a newer request");
        let next = cache.begin_view();
        cache.record(id, shown(next));
        cache.clear();
        assert!(cache.take(id, next, sections).is_none());
    }
}
