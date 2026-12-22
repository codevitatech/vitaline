//! Data model shared with the frontend. Field names are converted to
//! camelCase; their counterparts live verbatim in `src/types.ts`.

use serde::{Deserialize, Serialize};

/// GitLab status strings (`success`, `failed`, `running`, ...) are carried
/// through as-is. Not converted to an enum because GitLab occasionally adds
/// new statuses, and we don't want an unknown value to blow up the whole
/// snapshot.
pub type Status = String;

/// Supported CI providers. Serialized lowercase in the config; older config
/// files without the field default to GitLab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderKind {
    #[default]
    Gitlab,
    Github,
    Azure,
}

impl ProviderKind {
    pub fn label(self) -> &'static str {
        match self {
            ProviderKind::Gitlab => "GitLab",
            ProviderKind::Github => "GitHub",
            ProviderKind::Azure => "Azure DevOps",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "gitlab" => Some(Self::Gitlab),
            "github" => Some(Self::Github),
            "azure" => Some(Self::Azure),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Ok,
    Bad,
    Busy,
    Warn,
    Idle,
}

pub fn tone_of(status: &str) -> Tone {
    match status {
        "success" => Tone::Ok,
        "failed" => Tone::Bad,
        "running" => Tone::Busy,
        "pending" | "created" | "preparing" | "waiting_for_resource" | "scheduled" => Tone::Warn,
        _ => Tone::Idle,
    }
}

/// Produces a single summary status from a group of job/pipeline statuses.
/// Failed jobs marked `allow_failure` count as success (GitLab does the same).
pub fn aggregate<'a, I>(items: I) -> Status
where
    I: IntoIterator<Item = (&'a str, bool)>,
{
    let (mut any, mut failed, mut running, mut pending) = (false, false, false, false);
    let (mut manual, mut canceled, mut success) = (false, false, false);

    for (status, allow_failure) in items {
        any = true;
        match status {
            "failed" => {
                if allow_failure {
                    success = true;
                } else {
                    failed = true;
                }
            }
            "running" | "canceling" => running = true,
            "pending" | "created" | "preparing" | "waiting_for_resource" | "scheduled" => {
                pending = true
            }
            "manual" => manual = true,
            "canceled" => canceled = true,
            "success" => success = true,
            _ => {}
        }
    }

    if !any {
        return "none".to_string();
    }
    // If anything is still running, the pipeline counts as "running"; a
    // failure elsewhere shows up afterward.
    let result = if running {
        "running"
    } else if failed {
        "failed"
    } else if pending {
        "pending"
    } else if canceled {
        "canceled"
    } else if manual {
        "manual"
    } else if success {
        "success"
    } else {
        "skipped"
    };
    result.to_string()
}

/// Which surface the app shows its status on.
///
/// Exactly one is on screen at a time -- `widget::apply_mode` shows one and
/// hides the other. Older config files without the field default to `Notch`,
/// which is the behavior the app had before the widget existed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DisplayMode {
    #[default]
    Notch,
    Widget,
}

impl DisplayMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "notch" => Some(Self::Notch),
            "widget" => Some(Self::Widget),
            _ => None,
        }
    }
}

/// Where the widget window sits in the window stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WidgetLayer {
    /// Above every other window, the way the notch behaves.
    #[default]
    Front,
    /// Below every normal window: it lives on the desktop and never covers
    /// what you're working on.
    ///
    /// This is `set_always_on_bottom(true)`, which is NOT the literal
    /// wallpaper level -- on macOS it's NSWindow level -1 (tao's
    /// `BelowNormalWindowLevel`), on Windows `HWND_BOTTOM`. Desktop icons
    /// stay below it. The visible behavior is what matters: any app window
    /// covers it, so it's only in view when the desktop is.
    Desktop,
}

/// Geometry and appearance of the widget window.
///
/// Position is stored in LOGICAL points, not physical pixels: the same
/// numbers then land in the same visual spot when the display's scale factor
/// changes (or the widget is dragged to a monitor with a different one).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WidgetConfig {
    /// Top-left corner. `None` until the widget has been placed once; the
    /// first launch derives a spot from the screen's work area (see
    /// `widget::placement`).
    #[serde(default)]
    pub x: Option<i32>,
    #[serde(default)]
    pub y: Option<i32>,
    #[serde(default = "default_widget_width")]
    pub width: u32,
    #[serde(default = "default_widget_height")]
    pub height: u32,
    #[serde(default)]
    pub layer: WidgetLayer,
    /// Background opacity, 0.35..=1.0. Only the panel's BACKGROUND fades;
    /// text and status colors stay fully opaque (see `--widget-opacity` in
    /// styles.css), so a see-through widget is still readable.
    #[serde(default = "default_widget_opacity")]
    pub opacity: f64,
}

/// Smallest size the widget can be dragged down to. Below this the header
/// tools wrap and the rows stop being readable.
pub const WIDGET_MIN_WIDTH: u32 = 260;
pub const WIDGET_MIN_HEIGHT: u32 = 120;
/// Upper bound purely as a guard against a nonsense value in a hand-edited
/// config file. Deliberately well beyond any usable widget size: the clamp
/// also runs over geometry the user produced by DRAGGING, so a bound anywhere
/// near a real screen's width would silently shrink their window on the next
/// launch.
pub const WIDGET_MAX_WIDTH: u32 = 4000;
pub const WIDGET_MAX_HEIGHT: u32 = 4000;
pub const WIDGET_MIN_OPACITY: f64 = 0.35;

/// Bounds on how often the providers may be polled.
///
/// The floor is a rate limit, not a taste. One GitHub project costs four
/// requests per cycle (repo metadata, open PRs, the latest run, that run's
/// jobs), and GitHub allows an authenticated account 5,000 REST requests an
/// hour. At the old five-second floor that is 2,880 requests an hour for a
/// SINGLE project: two watched GitHub repos and the account is over the
/// limit and rate-limited out of the app that is supposed to be watching
/// them. Fifteen seconds holds one project to 960 an hour, so five of them
/// still fit under the cap with room left for whatever else uses the token.
///
/// The ceiling is an hour, past which the app has stopped being a status
/// display.
pub const MIN_POLL_SECONDS: u64 = 15;
pub const MAX_POLL_SECONDS: u64 = 3600;

/// Bar width on a screen with no physical notch, in logical pixels.
///
/// A notched Mac ignores this: there the pill's width is MEASURED from its
/// own content plus the width of the hole in the display. Off a notched
/// screen there is no such box to measure -- the collapsed pill lays its dot
/// and counters out with `space-between` across the full bar, and the
/// wrappers that would have been measured are `display: contents`, which have
/// no box at all. So the width is a number rather than a measurement, and
/// therefore something the user gets to choose: it is the footprint the bar
/// keeps over whatever is underneath it.
pub const NOTCH_MIN_WIDTH: u32 = 240;
pub const NOTCH_MAX_WIDTH: u32 = 900;

fn default_notch_width() -> u32 {
    240
}

/// How far down the notch can be pushed from the top edge.
pub const TOP_OFFSET_MAX: i32 = 400;
/// Bound on `horizontal_offset`, either way. Only a guard against a nonsense
/// value in a hand-edited file: the bound that decides where the bar actually
/// lands is applied at placement time against the real work area (see
/// `notch::place`), which is what lets a deliberately huge value mean "as far
/// over as this screen allows".
pub const HORIZONTAL_OFFSET_LIMIT: i32 = 20_000;

fn default_widget_width() -> u32 {
    340
}

fn default_widget_height() -> u32 {
    300
}

fn default_widget_opacity() -> f64 {
    0.94
}

impl WidgetConfig {
    /// This config with `x`, `y`, `width` and `height` taken from `live`.
    ///
    /// Geometry is owned by the WINDOW, not by the settings form. The form
    /// round-trips the whole config, so it sends back the position and size
    /// it read when it was opened -- values that are stale the moment the
    /// widget has been dragged since. Saving would then undo the drag, and
    /// silently: nothing moves on screen, the old spot only comes back at the
    /// next launch. `widget.rs` is the only writer for these four; `layer`
    /// and `opacity` are the form's to set and are kept from `self`.
    pub fn keeping_geometry_of(self, live: &Self) -> Self {
        Self {
            x: live.x,
            y: live.y,
            width: live.width,
            height: live.height,
            ..self
        }
    }
}

impl Default for WidgetConfig {
    fn default() -> Self {
        Self {
            x: None,
            y: None,
            width: default_widget_width(),
            height: default_widget_height(),
            layer: WidgetLayer::default(),
            opacity: default_widget_opacity(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WatchedProject {
    /// GitLab: numeric id or "group/project"; GitHub: "owner/repo";
    /// Azure: "Project" or "Project/DefinitionId".
    pub id: String,
    #[serde(default)]
    pub provider: ProviderKind,
    #[serde(default)]
    pub git_ref: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppConfig {
    pub gitlab_url: String,
    /// https://api.github.com for github.com; https://host/api/v3 for GHES
    #[serde(default = "default_github_url")]
    pub github_url: String,
    /// https://dev.azure.com/organization — required if Azure is used.
    #[serde(default)]
    pub azure_org_url: String,
    #[serde(default)]
    pub watched: Vec<WatchedProject>,
    #[serde(default = "default_poll")]
    pub poll_seconds: u64,
    #[serde(default = "yes")]
    pub notify_on_failure: bool,
    #[serde(default = "yes")]
    pub notify_on_recovery: bool,
    #[serde(default = "yes")]
    pub start_collapsed: bool,
    #[serde(default = "yes")]
    pub show_on_all_spaces: bool,
    #[serde(default)]
    pub top_offset: i32,
    /// Bar width on a screen with no physical notch; see `NOTCH_MIN_WIDTH`.
    #[serde(default = "default_notch_width")]
    pub notch_width: u32,
    /// How far the notch is nudged left (negative) or right (positive) of the
    /// horizontal center, in logical pixels. `0` is dead center, which is
    /// where the app has always put it.
    ///
    /// Centered is the worst place for it on a screen with no physical notch:
    /// that is where a maximized browser keeps its tab strip and address bar,
    /// and the window swallows clicks over its whole rect, so it is not only
    /// in the way visually. A notched Mac ignores this -- the panel is
    /// aligned to the hole in the display, and nothing else is a legal
    /// position for it.
    ///
    /// Measured from the CENTER rather than from an edge so that the default
    /// can be `0`: there is no pixel value that means "centered" on every
    /// screen, so an offset from the left edge would have had to move every
    /// existing user's notch to say what it says today.
    #[serde(default)]
    pub horizontal_offset: i32,
    /// Also watch open merge requests (one extra request per project).
    #[serde(default = "yes")]
    pub watch_merge_requests: bool,
    #[serde(default = "yes")]
    pub notify_on_new_merge_request: bool,
    /// Only notify about MRs opened against the project's watched branch.
    ///
    /// Has no effect while the project's "branch" field is empty; when it's
    /// set, MRs whose `target_branch` doesn't match are silently skipped
    /// (they still show up in the panel, they just don't produce a
    /// notification/ticker entry).
    #[serde(default = "yes")]
    pub notify_only_watched_branch_mr: bool,
    /// Notch or widget; see `DisplayMode`.
    #[serde(default)]
    pub display_mode: DisplayMode,
    #[serde(default)]
    pub widget: WidgetConfig,
    /// Experiments that are off until the user turns them on.
    #[serde(default)]
    pub labs: LabsConfig,
}

/// Settings > Labs. Stored as the user typed it: `aicmd::validate` is the
/// judge, while the user types and again before every hand-off, so a config
/// holding a refused command still loads and the settings window shows why.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LabsConfig {
    /// "AI help for failed jobs".
    pub ai_help: bool,
    /// The user's AI tool: program first, then one argument per entry.
    pub ai_command: Vec<String>,
    pub ai_workdir: AiWorkdir,
}

/// Where the AI tool is started.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum AiWorkdir {
    /// A new empty folder each time.
    #[default]
    Temp,
    /// A folder the user chose.
    Folder { path: String },
}

fn default_poll() -> u64 {
    30
}

fn default_github_url() -> String {
    "https://api.github.com".to_string()
}

fn yes() -> bool {
    true
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            gitlab_url: "https://gitlab.com".to_string(),
            github_url: default_github_url(),
            azure_org_url: String::new(),
            watched: Vec::new(),
            poll_seconds: default_poll(),
            notify_on_failure: true,
            notify_on_recovery: true,
            start_collapsed: true,
            show_on_all_spaces: true,
            top_offset: 0,
            horizontal_offset: 0,
            notch_width: default_notch_width(),
            watch_merge_requests: true,
            notify_on_new_merge_request: true,
            notify_only_watched_branch_mr: true,
            display_mode: DisplayMode::default(),
            widget: WidgetConfig::default(),
            labs: LabsConfig::default(),
        }
    }
}

impl AppConfig {
    /// The settings as the window `label` may see them: whole for the settings
    /// window; for any other window only what the notch and the widget use,
    /// over the defaults. An allow list, so that a new setting is held back
    /// until a surface needs it. A copy for a webview only, never to be saved.
    ///
    /// The AI command, which may hold a key the user typed, and the folder it
    /// runs in are held back too. The failure preview (`with_handoff` in
    /// `commands.rs`) still shows the notch and the widget the command, with
    /// keys masked, and the folder: the user must see what will run.
    pub fn for_window(&self, label: &str) -> AppConfig {
        if label == crate::notch::SETTINGS_LABEL {
            return self.clone();
        }
        AppConfig {
            notch_width: self.notch_width,
            widget: self.widget,
            display_mode: self.display_mode,
            labs: LabsConfig {
                ai_help: self.labs.ai_help,
                ..LabsConfig::default()
            },
            ..AppConfig::default()
        }
    }

    /// Clamps user-supplied values to sane ranges.
    pub fn sanitized(mut self) -> Self {
        self.gitlab_url = self.gitlab_url.trim().trim_end_matches('/').to_string();
        if self.gitlab_url.is_empty() {
            self.gitlab_url = "https://gitlab.com".to_string();
        }
        self.github_url = self.github_url.trim().trim_end_matches('/').to_string();
        if self.github_url.is_empty() {
            self.github_url = default_github_url();
        }
        self.azure_org_url = self.azure_org_url.trim().trim_end_matches('/').to_string();
        self.poll_seconds = self.poll_seconds.clamp(MIN_POLL_SECONDS, MAX_POLL_SECONDS);
        self.top_offset = self.top_offset.clamp(0, TOP_OFFSET_MAX);
        self.horizontal_offset = self
            .horizontal_offset
            .clamp(-HORIZONTAL_OFFSET_LIMIT, HORIZONTAL_OFFSET_LIMIT);
        self.notch_width = self.notch_width.clamp(NOTCH_MIN_WIDTH, NOTCH_MAX_WIDTH);
        self.widget.width = self.widget.width.clamp(WIDGET_MIN_WIDTH, WIDGET_MAX_WIDTH);
        self.widget.height = self
            .widget
            .height
            .clamp(WIDGET_MIN_HEIGHT, WIDGET_MAX_HEIGHT);
        // `f64::clamp` propagates NaN instead of rejecting it, and a NaN
        // opacity reaches CSS as an invalid custom property -- the widget
        // would render with no background at all. A non-finite value here can
        // only come from a hand-edited config file, so fall back to opaque.
        self.widget.opacity = if self.widget.opacity.is_finite() {
            self.widget.opacity.clamp(WIDGET_MIN_OPACITY, 1.0)
        } else {
            1.0
        };
        // A command over the size limits is dropped, not cut: a cut command
        // would be a different command. Empty means "copy the prompt only".
        if crate::aicmd::too_long(&self.labs.ai_command) {
            self.labs.ai_command.clear();
        }
        self.watched.retain(|p| !p.id.trim().is_empty());
        for p in &mut self.watched {
            p.id = p.id.trim().trim_matches('/').to_string();
            p.git_ref = p.git_ref.take().filter(|s| !s.trim().is_empty());
            p.label = p.label.take().filter(|s| !s.trim().is_empty());
        }
        self
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobInfo {
    pub id: u64,
    pub name: String,
    pub stage: String,
    pub status: Status,
    pub allow_failure: bool,
    pub duration: Option<f64>,
    pub web_url: String,
    pub finished_at: Option<String>,
    /// The downstream pipeline this job triggered, if it's a bridge job; `None` otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub downstream: Option<DownstreamInfo>,
}

/// The downstream (child or multi-project) pipeline triggered by a bridge job.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownstreamInfo {
    pub id: u64,
    pub status: Status,
    pub web_url: String,
    pub git_ref: Option<String>,
    /// The downstream pipeline's own jobs, split into stages.
    ///
    /// Shown read-only: these jobs may belong to a different project that
    /// isn't itself in the watched list, so retry/cancel/log commands don't
    /// work for them.
    pub stages: Vec<StageInfo>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StageInfo {
    pub name: String,
    pub status: Status,
    pub jobs: Vec<JobInfo>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PipelineInfo {
    pub project_id: String,
    pub project_name: String,
    pub project_url: String,
    pub id: u64,
    pub git_ref: String,
    pub sha: String,
    pub status: Status,
    pub source: Option<String>,
    pub web_url: String,
    pub created_at: Option<String>,
    pub duration: Option<f64>,
    pub triggered_by: Option<String>,
    pub commit_title: Option<String>,
    pub stages: Vec<StageInfo>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeRequestInfo {
    pub iid: u64,
    pub title: String,
    pub author: Option<String>,
    pub source_branch: String,
    pub target_branch: String,
    pub web_url: String,
    pub created_at: Option<String>,
    pub draft: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectSnapshot {
    pub project: WatchedProject,
    pub pipeline: Option<PipelineInfo>,
    #[serde(default)]
    pub merge_requests: Vec<MergeRequestInfo>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub projects: Vec<ProjectSnapshot>,
    pub overall: Status,
    pub fetched_at: String,
    pub configured: bool,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            projects: Vec::new(),
            overall: "none".to_string(),
            fetched_at: String::new(),
            configured: false,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenState {
    pub present: bool,
    pub username: Option<String>,
}

/// Token status for all three providers together; the settings screen shows this.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenStates {
    pub gitlab: TokenState,
    pub github: TokenState,
    pub azure: TokenState,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_list_gives_none() {
        assert_eq!(aggregate(Vec::<(&str, bool)>::new()), "none");
    }

    #[test]
    fn running_job_shadows_failed() {
        assert_eq!(
            aggregate([("failed", false), ("running", false)]),
            "running"
        );
    }

    #[test]
    fn allow_failure_absorbs_failure() {
        assert_eq!(aggregate([("failed", true), ("success", false)]), "success");
    }

    #[test]
    fn real_failure_wins() {
        assert_eq!(aggregate([("failed", false), ("success", false)]), "failed");
    }

    #[test]
    fn success_when_all_succeed() {
        assert_eq!(
            aggregate([("success", false), ("skipped", false)]),
            "success"
        );
    }

    /// A config file written before the widget existed has neither
    /// `displayMode` nor `widget`; it must still load, and it must keep the
    /// notch as the active surface.
    #[test]
    fn config_without_widget_fields_defaults_to_notch() {
        let config: AppConfig = serde_json::from_str(r#"{"gitlabUrl":"https://gitlab.com"}"#)
            .expect("a pre-widget config should still deserialize");
        assert_eq!(config.display_mode, DisplayMode::Notch);
        assert_eq!(config.widget.layer, WidgetLayer::Front);
        assert_eq!(config.widget.x, None);
        assert_eq!(config.widget.width, default_widget_width());
    }

    /// A config file written before Labs existed has no `labs`; it must load
    /// with every experiment off, and a saved one must read back unchanged.
    #[test]
    fn labs_config_defaults_and_round_trips() {
        let old: AppConfig = serde_json::from_str(r#"{"gitlabUrl":"https://gitlab.com"}"#)
            .expect("a pre-labs config should still deserialize");
        assert_eq!(old.labs, LabsConfig::default());
        assert!(!old.labs.ai_help);
        assert!(old.labs.ai_command.is_empty());
        assert_eq!(old.labs.ai_workdir, AiWorkdir::Temp);

        let config = AppConfig {
            labs: LabsConfig {
                ai_help: true,
                ai_command: vec!["claude".into(), "{prompt}".into()],
                ai_workdir: AiWorkdir::Folder {
                    path: "/work".into(),
                },
            },
            ..AppConfig::default()
        };
        let json = serde_json::to_value(&config).unwrap();
        assert_eq!(
            json["labs"]["aiWorkdir"],
            serde_json::json!({"kind": "folder", "path": "/work"})
        );
        let back: AppConfig = serde_json::from_value(json).unwrap();
        assert_eq!(back.labs, config.labs);
        let temp = serde_json::to_value(LabsConfig::default()).unwrap();
        assert_eq!(temp["aiWorkdir"], serde_json::json!({"kind": "temp"}));
    }

    #[test]
    fn the_notch_and_the_widget_get_only_the_settings_they_use() {
        // Every field away from its default, and no `..`: a new field does not
        // compile until it is set here.
        let config = AppConfig {
            gitlab_url: "https://gitlab.example.com".into(),
            github_url: "https://github.example.com".into(),
            azure_org_url: "https://dev.azure.com/org".into(),
            watched: vec![serde_json::from_value(serde_json::json!({"id": "1"})).unwrap()],
            poll_seconds: 99,
            notify_on_failure: false,
            notify_on_recovery: false,
            start_collapsed: false,
            show_on_all_spaces: false,
            top_offset: 5,
            horizontal_offset: 7,
            notch_width: default_notch_width() + 10,
            watch_merge_requests: false,
            notify_on_new_merge_request: false,
            notify_only_watched_branch_mr: false,
            display_mode: DisplayMode::Widget,
            widget: WidgetConfig {
                opacity: 0.5,
                ..WidgetConfig::default()
            },
            labs: LabsConfig {
                ai_help: true,
                ai_command: vec!["claude".into(), "{prompt}".into()],
                ai_workdir: AiWorkdir::Folder {
                    path: "/work".into(),
                },
            },
        };
        let all = serde_json::to_value(&config).unwrap();
        let defaults = serde_json::to_value(AppConfig::default()).unwrap();
        for (name, value) in all.as_object().unwrap() {
            assert_ne!(value, &defaults[name], "{name} is at its default");
        }
        assert_eq!(
            serde_json::to_value(config.for_window("settings")).unwrap(),
            all
        );

        let mut expected = defaults;
        for name in ["notchWidth", "widget", "displayMode"] {
            expected[name] = all[name].clone();
        }
        expected["labs"]["aiHelp"] = all["labs"]["aiHelp"].clone();
        for label in ["notch", "widget", "anything-else", ""] {
            let copy = serde_json::to_value(config.for_window(label)).unwrap();
            assert_eq!(copy, expected, "{label}");
        }
        // The original is untouched: it is what gets saved.
        assert_eq!(serde_json::to_value(&config).unwrap(), all);
    }

    #[test]
    fn oversized_ai_command_is_dropped() {
        let config = AppConfig {
            labs: LabsConfig {
                ai_command: vec!["x".repeat(crate::aicmd::MAX_LINE_BYTES + 1)],
                ..LabsConfig::default()
            },
            ..AppConfig::default()
        };
        assert!(config.sanitized().labs.ai_command.is_empty());
    }

    /// Everything on the widget's config except the field under test.
    fn with_widget(widget: WidgetConfig) -> AppConfig {
        AppConfig {
            widget,
            ..AppConfig::default()
        }
    }

    #[test]
    fn widget_geometry_is_clamped() {
        let config = with_widget(WidgetConfig {
            width: 10,
            height: 99_999,
            ..WidgetConfig::default()
        })
        .sanitized();
        assert_eq!(config.widget.width, WIDGET_MIN_WIDTH);
        assert_eq!(config.widget.height, WIDGET_MAX_HEIGHT);
    }

    #[test]
    fn widget_opacity_is_clamped() {
        let opacity_after = |opacity: f64| {
            with_widget(WidgetConfig {
                opacity,
                ..WidgetConfig::default()
            })
            .sanitized()
            .widget
            .opacity
        };

        assert_eq!(opacity_after(0.0), WIDGET_MIN_OPACITY);
        assert_eq!(opacity_after(4.0), 1.0);
        // NaN would reach CSS as an invalid value and leave the widget with
        // no background; it falls back to fully opaque instead.
        assert_eq!(opacity_after(f64::NAN), 1.0);
    }

    /// Saving the settings must not move the widget: the form's copy of the
    /// geometry is whatever it read when it was opened, and the window has
    /// been dragged since.
    #[test]
    fn saving_settings_keeps_the_widgets_own_geometry() {
        let live = WidgetConfig {
            x: Some(200),
            y: Some(80),
            width: 420,
            height: 500,
            layer: WidgetLayer::Front,
            opacity: 0.94,
        };
        // What the settings form sends back: the geometry it opened with,
        // plus the two fields the user actually changed there.
        let from_form = WidgetConfig {
            x: Some(1500),
            y: Some(20),
            width: 340,
            height: 300,
            layer: WidgetLayer::Desktop,
            opacity: 0.5,
        };

        let merged = from_form.keeping_geometry_of(&live);

        assert_eq!((merged.x, merged.y), (live.x, live.y));
        assert_eq!((merged.width, merged.height), (live.width, live.height));
        // The form still owns these two, or the settings screen would do
        // nothing at all.
        assert_eq!(merged.layer, WidgetLayer::Desktop);
        assert_eq!(merged.opacity, 0.5);
    }

    /// A config written before the notch could be moved keeps it centered,
    /// and an absurd hand-edited value can't overflow the placement math.
    #[test]
    fn horizontal_offset_defaults_to_centered_and_is_bounded() {
        let config: AppConfig = serde_json::from_str(r#"{"gitlabUrl":"https://gitlab.com"}"#)
            .expect("a config without the field should still load");
        assert_eq!(config.horizontal_offset, 0);

        let clamped = |offset: i32| {
            AppConfig {
                horizontal_offset: offset,
                ..AppConfig::default()
            }
            .sanitized()
            .horizontal_offset
        };
        assert_eq!(clamped(-500), -500);
        assert_eq!(clamped(i32::MIN), -HORIZONTAL_OFFSET_LIMIT);
        assert_eq!(clamped(i32::MAX), HORIZONTAL_OFFSET_LIMIT);
    }

    /// The bar can't be narrowed until its own counters clip, and a config
    /// written before it was adjustable gets the default rather than a zero.
    /// The floor exists to keep the app from rate-limiting its own token; a
    /// config file that asks for a faster poll than that has to come back
    /// slowed down, not honored.
    #[test]
    fn poll_interval_is_clamped() {
        let clamped = |seconds: u64| {
            AppConfig {
                poll_seconds: seconds,
                ..AppConfig::default()
            }
            .sanitized()
            .poll_seconds
        };

        assert_eq!(clamped(1), MIN_POLL_SECONDS);
        assert_eq!(clamped(0), MIN_POLL_SECONDS);
        assert_eq!(clamped(u64::MAX), MAX_POLL_SECONDS);
        assert_eq!(clamped(120), 120);
        // The default has to sit inside its own bounds, or every fresh
        // install would be corrected on its first save.
        assert_eq!(clamped(default_poll()), default_poll());
    }

    #[test]
    fn notch_width_is_clamped() {
        let config: AppConfig = serde_json::from_str(r#"{"gitlabUrl":"https://gitlab.com"}"#)
            .expect("a config without the field should still load");
        assert_eq!(config.notch_width, default_notch_width());

        let clamped = |width: u32| {
            AppConfig {
                notch_width: width,
                ..AppConfig::default()
            }
            .sanitized()
            .notch_width
        };
        assert_eq!(clamped(0), NOTCH_MIN_WIDTH);
        assert_eq!(clamped(u32::MAX), NOTCH_MAX_WIDTH);
        assert_eq!(clamped(520), 520);
    }

    #[test]
    fn display_mode_round_trips_through_its_config_string() {
        assert_eq!(DisplayMode::parse("widget"), Some(DisplayMode::Widget));
        assert_eq!(DisplayMode::parse("notch"), Some(DisplayMode::Notch));
        assert_eq!(DisplayMode::parse("Widget"), None);
        // The `parse` strings and serde's `rename_all` have to agree, or the
        // tray would write a mode the config file can't read back.
        assert_eq!(
            serde_json::to_string(&DisplayMode::Widget).unwrap(),
            "\"widget\""
        );
    }

    #[test]
    fn tones() {
        assert_eq!(tone_of("success"), Tone::Ok);
        assert_eq!(tone_of("failed"), Tone::Bad);
        assert_eq!(tone_of("running"), Tone::Busy);
        assert_eq!(tone_of("pending"), Tone::Warn);
        assert_eq!(tone_of("something-else"), Tone::Idle);
    }

    /// Every field a 0.2.1 config file holds, none at its default, so that a
    /// dropped or renamed field cannot hide behind `#[serde(default)]`.
    #[test]
    fn a_0_2_1_config_keeps_every_setting_and_saves_back_without_loss() {
        let old = serde_json::json!({
            "gitlabUrl": "http://gitlab.corp.example",
            "githubUrl": "https://ghe.example.com/api/v3",
            "azureOrgUrl": "https://dev.azure.com/org",
            "watched": [
                {"id": "group/app", "provider": "gitlab", "gitRef": "main", "label": "Uygulama ✓"},
                {"id": "o/r", "provider": "github", "gitRef": null, "label": null},
                {"id": "Project/12", "provider": "azure", "gitRef": "dev", "label": "a"}
            ],
            "pollSeconds": 45,
            "notifyOnFailure": false,
            "notifyOnRecovery": false,
            "startCollapsed": false,
            "showOnAllSpaces": false,
            "topOffset": 6,
            "notchWidth": 520,
            "horizontalOffset": -120,
            "watchMergeRequests": false,
            "notifyOnNewMergeRequest": false,
            "notifyOnlyWatchedBranchMr": false,
            "displayMode": "widget",
            "widget": {
                "x": -40, "y": 80, "width": 420, "height": 500,
                "layer": "desktop", "opacity": 0.5
            }
        });
        let config = serde_json::from_value::<AppConfig>(old.clone())
            .unwrap()
            .sanitized();
        assert_eq!(config.labs, LabsConfig::default());

        let mut saved = serde_json::to_value(&config).unwrap();
        let labs = saved.as_object_mut().unwrap().remove("labs").unwrap();
        assert_eq!(labs["aiHelp"], serde_json::json!(false));
        assert_eq!(saved, old);
    }
}
