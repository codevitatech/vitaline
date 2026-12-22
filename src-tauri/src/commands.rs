//! Commands the frontend calls via `invoke`.
//!
//! All of them return the error as a `String`; on the JS side `errorText()`
//! shows it directly.

use tauri::{AppHandle, Emitter, Manager, Runtime, State};

use crate::http_limit::Trace;
use crate::model::{self, AppConfig, DisplayMode, ProviderKind, Snapshot, TokenState, TokenStates};
use crate::providers::{self, Client, PromptSections};
use crate::state::{AppState, Shown};
use crate::{aicmd, config, handoff, notch, prompt, refresh, secrets, widget};

/// Emitted after the config changes, so surfaces that render FROM it (the
/// widget's opacity, the settings window's mode radio) can follow along
/// instead of only seeing the value they were opened with.
pub const CONFIG_EVENT: &str = "config://updated";

/// Writes the error to both the terminal and the frontend. While running
/// `npm run app` we want a failed action to leave a trace in the terminal;
/// otherwise the only evidence is a small red line that vanishes in the panel.
fn fail<E: std::fmt::Display>(context: &str, err: E) -> String {
    let message = format!("{context}: {err}");
    crate::log::line(&message);
    message
}

fn parse_provider(raw: &str) -> Result<ProviderKind, String> {
    ProviderKind::parse(raw).ok_or_else(|| format!("Unknown provider: {raw}"))
}

/// Client ready for the watched project's provider. Returns an error if the
/// project isn't in the list (e.g. removed from settings).
fn client_for_project(app: &AppHandle, project_id: &str) -> Result<Client, String> {
    let state = app.state::<AppState>();
    let kind = state
        .config
        .read()
        .watched
        .iter()
        .find(|p| p.id == project_id)
        .map(|p| p.provider)
        .ok_or_else(|| format!("Project isn't in the watched list: {project_id}"))?;
    providers::client_for(&state, kind).map_err(|e| fail("Client could not be prepared", e))
}

// ------------------------------------------------------------------ settings --

/// What the settings window shows under the AI tool field.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AiCommandFound {
    program: String,
    tool_name: String,
}

/// Only the settings window may change settings or ask about the AI command.
/// The notch and widget render text from servers, so a script that got into
/// them must not be able to store a command that a later hand-off would run.
fn allowed_caller(label: &str) -> bool {
    label == notch::SETTINGS_LABEL
}

const SETTINGS_ONLY: &str = "Settings can only be changed from the settings window";

/// Checks the AI tool command. The result is the message the UI shows: the UI
/// never decides. May wait up to 3 s for the login shell, hence the blocking
/// task.
#[tauri::command]
pub async fn validate_ai_command(
    window: tauri::WebviewWindow,
    argv: Vec<String>,
) -> Result<AiCommandFound, String> {
    if !allowed_caller(window.label()) {
        return Err(SETTINGS_ONLY.to_string());
    }
    tauri::async_runtime::spawn_blocking(move || aicmd::validate(&argv))
        .await
        .map_err(|e| fail("The command could not be checked", e))?
        .map(|ok| AiCommandFound {
            program: ok.program.to_string_lossy().into_owned(),
            tool_name: ok.tool_name,
        })
        .map_err(|e| e.to_string())
}

/// Tells the windows that the settings changed. What is sent is the notch's
/// copy, the allow list of `AppConfig::for_window`, to every window, the
/// settings window included: the frontend listens without a target, and such a
/// listener gets every event whatever window it is addressed to, so a whole copy
/// sent to the settings window alone would reach the others too. The settings
/// window takes only the display mode from this event and reads the rest with
/// `get_config`.
pub fn emit_config<R: Runtime>(app: &AppHandle<R>, config: &AppConfig) {
    let _ = app.emit(CONFIG_EVENT, config.for_window(notch::LABEL));
}

#[tauri::command]
pub fn get_config(window: tauri::WebviewWindow, state: State<'_, AppState>) -> AppConfig {
    state.config.read().for_window(window.label())
}

#[tauri::command]
pub async fn save_config(
    app: AppHandle,
    window: tauri::WebviewWindow,
    mut config: AppConfig,
) -> Result<AppConfig, String> {
    if !allowed_caller(window.label()) {
        return Err(SETTINGS_ONLY.to_string());
    }
    let (clean, previous_mode) = {
        let state = app.state::<AppState>();
        let mut live = state.config.write();

        // The widget's geometry belongs to the WINDOW, not to this payload;
        // see `WidgetConfig::keeping_geometry_of`. Applied inside the write
        // guard, and before `sanitized`, so a `Moved` event can't land
        // between reading the live values and storing them, and so a
        // hand-edited config still gets clamped on the way through.
        config.widget = config.widget.keeping_geometry_of(&live.widget);

        let clean = config.sanitized();
        let previous_mode = live.display_mode;
        let was_on = live.labs.ai_help;
        *live = clean.clone();
        // Turning AI help off drops the prepared prompt from memory.
        if was_on && !clean.labs.ai_help {
            state.prompt.lock().clear();
        }
        (clean, previous_mode)
    };
    crate::log::line(&format!(
        "save_config started: gitlab_url={}, watched={}",
        clean.gitlab_url,
        clean.watched.len()
    ));
    config::save(&app, &clean).map_err(|e| fail("Settings could not be saved", e))?;

    // Window behavior depends on the settings; apply it right away.
    if let Some(window) = notch::window(&app) {
        notch::apply_behaviour(&window, clean.show_on_all_spaces);
        // Only the top offset can have changed here, so we re-place at the
        // size the frontend last reported. Reading it back off the window
        // instead would lose the panel rect -- and with it the hover zone.
        notch::replace(&window, notch::Placement::of(&clean));
    }

    // Only switch surfaces if the MODE itself changed. `apply_mode` reveals
    // whichever surface is chosen, and saving unrelated settings must not do
    // that: a notch the user had hidden would pop back open every time they
    // pressed Save.
    if previous_mode != clean.display_mode {
        widget::apply_mode(&app);
    } else {
        widget::refresh_from_config(&app);
    }

    emit_config(&app, &clean);
    app.state::<AppState>().wake();
    crate::log::line("save_config finished");
    Ok(clean)
}

// -------------------------------------------------------------------- token --

fn token_state_of(state: &AppState, kind: ProviderKind) -> TokenState {
    TokenState {
        present: state.tokens.read().contains_key(&kind),
        username: state.usernames.read().get(&kind).cloned(),
    }
}

#[tauri::command]
pub fn get_token_states(state: State<'_, AppState>) -> TokenStates {
    TokenStates {
        gitlab: token_state_of(&state, ProviderKind::Gitlab),
        github: token_state_of(&state, ProviderKind::Github),
        azure: token_state_of(&state, ProviderKind::Azure),
    }
}

#[tauri::command]
pub async fn set_token(
    app: AppHandle,
    provider: String,
    token: String,
) -> Result<TokenState, String> {
    let kind = parse_provider(&provider)?;
    let token = token.trim().to_string();
    if token.is_empty() {
        return Err("Token cannot be empty.".to_string());
    }
    crate::log::line(&format!("set_token started: provider={}", kind.label()));

    // Verify before saving: don't silently store a wrong token. The token is
    // placed in state temporarily; it's rolled back if verification fails.
    let previous = {
        let state = app.state::<AppState>();
        // Drop the result into an intermediate variable to release the guard
        // before `state` goes out of scope.
        let previous = state.tokens.write().insert(kind, token.clone());
        previous
    };

    let verification = {
        let state = app.state::<AppState>();
        match providers::client_for(&state, kind) {
            Ok(client) => client.current_user().await.map_err(|e| e.to_string()),
            Err(message) => Err(message),
        }
    };

    let username = match verification {
        Ok(username) => username,
        Err(err) => {
            // Roll back the token that failed verification.
            let state = app.state::<AppState>();
            let mut tokens = state.tokens.write();
            match previous {
                Some(old) => {
                    tokens.insert(kind, old);
                }
                None => {
                    tokens.remove(&kind);
                }
            }
            return Err(fail("Token could not be verified", err));
        }
    };

    secrets::set(&app, kind, &token).map_err(|e| fail("Token could not be saved", e))?;

    let state = app.state::<AppState>();
    state.usernames.write().insert(kind, username.clone());
    state.wake();
    crate::log::line(&format!("set_token finished: provider={}", kind.label()));

    Ok(TokenState {
        present: true,
        username: Some(username),
    })
}

#[tauri::command]
pub fn clear_token(app: AppHandle, provider: String) -> Result<TokenState, String> {
    let kind = parse_provider(&provider)?;
    secrets::clear(&app, kind).map_err(|e| fail("Token could not be removed", e))?;
    let state = app.state::<AppState>();
    state.tokens.write().remove(&kind);
    state.usernames.write().remove(&kind);
    state.wake();
    Ok(TokenState {
        present: false,
        username: None,
    })
}

// ----------------------------------------------------------------- snapshot --

#[tauri::command]
pub fn get_snapshot(state: State<'_, AppState>) -> Snapshot {
    state.snapshot.read().clone()
}

#[tauri::command]
pub async fn refresh_now(app: AppHandle) -> Result<Snapshot, String> {
    Ok(refresh::refresh_and_publish(&app).await)
}

// ---------------------------------------------------------------- actions --

#[tauri::command]
pub async fn retry_pipeline(
    app: AppHandle,
    project_id: String,
    pipeline_id: u64,
) -> Result<(), String> {
    let client = client_for_project(&app, &project_id)?;
    client
        .retry_pipeline(&project_id, pipeline_id)
        .await
        .map_err(|e| fail("Pipeline could not be retried", e))
}

#[tauri::command]
pub async fn cancel_pipeline(
    app: AppHandle,
    project_id: String,
    pipeline_id: u64,
) -> Result<(), String> {
    let client = client_for_project(&app, &project_id)?;
    client
        .cancel_pipeline(&project_id, pipeline_id)
        .await
        .map_err(|e| fail("Pipeline could not be canceled", e))
}

#[tauri::command]
pub async fn retry_job(app: AppHandle, project_id: String, job_id: u64) -> Result<(), String> {
    let client = client_for_project(&app, &project_id)?;
    client
        .retry_job(&project_id, job_id)
        .await
        .map_err(|e| fail("Job could not be retried", e))
}

#[tauri::command]
pub async fn cancel_job(app: AppHandle, project_id: String, job_id: u64) -> Result<(), String> {
    let client = client_for_project(&app, &project_id)?;
    client
        .cancel_job(&project_id, job_id)
        .await
        .map_err(|e| fail("Job could not be canceled", e))
}

#[tauri::command]
pub async fn play_job(app: AppHandle, project_id: String, job_id: u64) -> Result<(), String> {
    let client = client_for_project(&app, &project_id)?;
    client
        .play_job(&project_id, job_id)
        .await
        .map_err(|e| fail("Job could not be started", e))
}

#[tauri::command]
pub async fn job_trace(
    app: AppHandle,
    project_id: String,
    pipeline_id: u64,
    job_id: u64,
) -> Result<String, String> {
    let client = client_for_project(&app, &project_id)?;
    let trace = client
        .job_trace(&project_id, pipeline_id, job_id)
        .await
        .map_err(|e| fail("Job log could not be fetched", e))?;
    // Up to 2 MiB of string work: off the async threads.
    tauri::async_runtime::spawn_blocking(move || view_log(trace))
        .await
        .map_err(|e| fail("Job log could not be shown", e))
}

/// How much of a log the log view shows: its last lines.
const TRACE_TAIL_LINES: usize = 200;

/// The log as the log view shows it: cut to its end, then cleaned.
pub(crate) fn view_log(trace: Trace) -> String {
    let tail = crate::http_limit::last_lines(trace, TRACE_TAIL_LINES);
    crate::prompt::clean::clean_log(&tail)
}

// ------------------------------------------------------------- AI prompt --

/// The text the preview shows and Copy copies, with the numbers around it.
#[derive(serde::Serialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PromptView {
    prompt_id: u64,
    text: String,
    bytes: usize,
    cap_bytes: usize,
    masked: usize,
    hidden_removed: usize,
    trimmed_tail: bool,
    dropped: Vec<&'static str>,
    fits: bool,
    /// The sections this text was built with.
    sections: SectionsArg,
    sections_available: SectionsArg,
    /// Why a fetched section is not available.
    section_notes: prompt::SectionNotes,
    /// False on a platform without a hand-off: the button is not shown.
    handoff_supported: bool,
    /// What "Ask <tool>" would run; `None` while the saved command is not valid.
    handoff: Option<HandoffInfo>,
}

/// What the preview shows before the user hands the prompt off.
#[derive(serde::Serialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HandoffInfo {
    /// Names this preview; `ask_ai` sends it back.
    launch_id: u64,
    tool_name: String,
    /// The program and arguments on one escaped line, `{prompt}` as typed and
    /// plain keys masked (`handoff::display_command`).
    command: String,
    /// The user's folder; `None` for a new empty one.
    workdir: Option<String>,
}

/// What `ask_ai` started.
#[derive(serde::Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Asked {
    tool_name: String,
    bytes: usize,
}

/// The optional sections, as the frontend names them.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SectionsArg {
    context: bool,
    error_lines: bool,
    log_tail: bool,
    ci_definition: bool,
    changed_files: bool,
}

impl From<SectionsArg> for prompt::Sections {
    fn from(s: SectionsArg) -> Self {
        prompt::Sections {
            context: s.context,
            error_lines: s.error_lines,
            log_tail: s.log_tail,
            ci_definition: s.ci_definition,
            changed_files: s.changed_files,
        }
    }
}

impl From<prompt::Sections> for SectionsArg {
    fn from(s: prompt::Sections) -> Self {
        SectionsArg {
            context: s.context,
            error_lines: s.error_lines,
            log_tail: s.log_tail,
            ci_definition: s.ci_definition,
            changed_files: s.changed_files,
        }
    }
}

fn require_ai_help(state: &AppState) -> Result<(), String> {
    if state.config.read().labs.ai_help {
        Ok(())
    } else {
        Err("AI help is off".to_string())
    }
}

/// Maps the job in the snapshot onto the prompt input, with the raw `log`.
fn prompt_input(
    snapshot: &Snapshot,
    project_id: &str,
    pipeline_id: u64,
    job_id: u64,
    log: String,
) -> Result<prompt::PromptInput, String> {
    let project = snapshot
        .projects
        .iter()
        .find(|p| p.project.id == project_id)
        .ok_or_else(|| format!("Project isn't in the watched list: {project_id}"))?;
    // A failed poll has no pipeline; the log view stays open through it.
    let pipeline = project.pipeline.as_ref().ok_or(
        "The pipeline could not be read in the last refresh; try again after the next one",
    )?;
    if pipeline.id != pipeline_id {
        return Err("The pipeline is no longer the latest one".to_string());
    }
    let job = pipeline
        .stages
        .iter()
        .flat_map(|s| &s.jobs)
        .find(|j| j.id == job_id)
        .ok_or("The job is no longer in the pipeline")?;
    if job.status != "failed" {
        return Err("Only a failed job has a failure prompt".to_string());
    }
    Ok(prompt::PromptInput {
        provider: project.project.provider.label().to_string(),
        project: pipeline.project_name.clone(),
        pipeline_id: pipeline.id,
        git_ref: pipeline.git_ref.clone(),
        sha: pipeline.sha.clone(),
        commit_title: pipeline.commit_title.clone(),
        job_name: job.name.clone(),
        stage: job.stage.clone(),
        duration_s: job.duration,
        log,
        ci_definition: None,
        changed_files: None,
    })
}

/// Puts the fetched sections into `input`; the notes say why one has no data.
fn fill_sections(input: &mut prompt::PromptInput, fetched: PromptSections) -> prompt::SectionNotes {
    let mut notes = prompt::SectionNotes::default();
    match fetched.ci_definition {
        Ok(text) if !text.trim().is_empty() => input.ci_definition = Some(text),
        Ok(_) => notes.ci_definition = Some("The CI file is empty".to_string()),
        Err(why) => notes.ci_definition = Some(why),
    }
    match fetched.changed_files {
        Ok(files) if !files.is_empty() => input.changed_files = Some(files),
        Ok(_) => notes.changed_files = Some("The commit changed no files".to_string()),
        Err(why) => notes.changed_files = Some(why),
    }
    notes
}

fn view_of(id: u64, prepared: &prompt::Prepared, sections: prompt::Sections) -> PromptView {
    let r = prepared.build(&sections, prompt::platform_cap());
    PromptView {
        prompt_id: id,
        text: r.text,
        bytes: r.bytes,
        cap_bytes: r.cap_bytes,
        masked: r.masked,
        hidden_removed: r.hidden_removed,
        trimmed_tail: r.trimmed_tail,
        dropped: r.dropped,
        fits: r.fits,
        sections: sections.into(),
        sections_available: prepared.sections_available().into(),
        section_notes: prepared.notes().clone(),
        handoff_supported: handoff::offered(),
        handoff: None,
    }
}

/// Adds what "Ask <tool>" would run to `view`, and records the whole preview
/// as number `request`, so `ask_ai` runs only what the user saw. Checking the
/// command may wait for the login shell, hence the blocking task.
async fn with_handoff(
    app: &AppHandle,
    mut view: PromptView,
    request: u64,
) -> Result<PromptView, String> {
    if !view.handoff_supported {
        return Ok(view);
    }
    let labs = app.state::<AppState>().config.read().labs.clone();
    let argv = labs.ai_command;
    let command = tauri::async_runtime::spawn_blocking(move || aicmd::validate(&argv))
        .await
        .map_err(|e| fail("The command could not be checked", e))?;
    let Ok(command) = command else {
        return Ok(view);
    };
    let workdir = labs.ai_workdir;
    view.handoff = Some(HandoffInfo {
        launch_id: request,
        tool_name: command.tool_name.clone(),
        command: handoff::display_command(&command),
        workdir: match &workdir {
            model::AiWorkdir::Temp => None,
            model::AiWorkdir::Folder { path } => Some(format!("{path:?}")),
        },
    });
    let shown = record_of(cfg!(windows), &mut view, command, workdir, request);
    app.state::<AppState>()
        .prompt
        .lock()
        .record(view.prompt_id, shown);
    Ok(view)
}

/// What `ask_ai` will run for `view`. One decision sets both `view.fits`, which
/// enables the preview's Ask button, and `Shown.fits`, which `ask_ai` checks.
fn record_of(
    windows: bool,
    view: &mut PromptView,
    command: aicmd::ValidCommand,
    workdir: model::AiWorkdir,
    request: u64,
) -> Shown {
    view.fits = handoff::ask_fits(windows, view.fits, &command, &view.text);
    Shown {
        view: request,
        sections: view.sections.into(),
        command,
        workdir,
        text: view.text.clone(),
        fits: view.fits,
    }
}

/// The sections a preview starts with: the defaults, minus what has no data.
fn default_sections(prepared: &prompt::Prepared) -> prompt::Sections {
    let (d, a) = (prompt::Sections::default(), prepared.sections_available());
    prompt::Sections {
        context: d.context,
        error_lines: d.error_lines && a.error_lines,
        log_tail: d.log_tail && a.log_tail,
        ci_definition: d.ci_definition && a.ci_definition,
        changed_files: d.changed_files && a.changed_files,
    }
}

/// Stores the prompt as the latest and builds its first view.
fn view_of_new(
    state: &AppState,
    prepared: prompt::Prepared,
    sections: prompt::Sections,
) -> PromptView {
    let (id, prepared) = state.prompt.lock().store(prepared);
    view_of(id, &prepared, sections)
}

/// Only this much of the raw log is read into a prompt: the end of it.
const MAX_RAW_LOG_BYTES: usize = 2 * 1024 * 1024;

/// The last `max` bytes of `text`, starting at a line boundary.
fn last_lines(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut start = text.len() - max;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    // A cut inside a line drops that partial line; a cut exactly at a line
    // start keeps it.
    if text.as_bytes()[start - 1] == b'\n' {
        return &text[start..];
    }
    match text[start..].find('\n') {
        Some(i) => &text[start + i + 1..],
        None => "",
    }
}

/// The log as a prompt reads it: all that was kept, not only what the log view
/// shows, so that an early error is found.
pub(crate) fn prompt_log(trace: Trace) -> String {
    trace.whole(|text| last_lines(text, MAX_RAW_LOG_BYTES))
}

/// Builds the failure prompt of one failed job. It fetches the raw provider
/// log itself, once: the cleaned text the log modal shows must not be cleaned
/// again, which would strip a program's own leading timestamps. The changed
/// files and the CI definition are fetched alongside, only here.
#[tauri::command]
pub async fn prepare_failure_prompt(
    app: AppHandle,
    project_id: String,
    pipeline_id: u64,
    job_id: u64,
) -> Result<PromptView, String> {
    require_ai_help(&app.state::<AppState>())?;
    // The snapshot check comes first: no request for a job that is gone.
    let mut input = prompt_input(
        &app.state::<AppState>().snapshot.read(),
        &project_id,
        pipeline_id,
        job_id,
        String::new(),
    )?;
    let client = client_for_project(&app, &project_id)?;
    let (raw, fetched) = tokio::join!(
        client.job_trace(&project_id, pipeline_id, job_id),
        client.prompt_sections(&project_id, &input.sha, &input.job_name),
    );
    let raw = raw.map_err(|e| fail("Job log could not be fetched", e))?;
    let notes = fill_sections(&mut input, fetched);
    // Cleaning and redacting a large log is CPU work: off the async threads.
    let prepared = tauri::async_runtime::spawn_blocking(move || {
        input.log = prompt_log(raw);
        prompt::prepare(input)
    })
    .await
    .map_err(|e| fail("Prompt could not be prepared", e))?
    .with_notes(notes);
    let state = app.state::<AppState>();
    require_ai_help(&state)?;
    let sections = default_sections(&prepared);
    let view = view_of_new(&state, prepared, sections);
    let request = state.prompt.lock().begin_view();
    with_handoff(&app, view, request).await
}

/// Rebuilds the latest prepared prompt for other sections. No network.
#[tauri::command]
pub async fn build_failure_prompt(
    app: AppHandle,
    prompt_id: u64,
    sections: SectionsArg,
) -> Result<PromptView, String> {
    let state = app.state::<AppState>();
    require_ai_help(&state)?;
    let (prepared, request) = {
        let mut cache = state.prompt.lock();
        let prepared = cache.get(prompt_id).ok_or(PROMPT_OUT_OF_DATE)?;
        (prepared, cache.begin_view())
    };
    let view = view_of(prompt_id, &prepared, sections.into());
    with_handoff(&app, view, request).await
}

const PROMPT_OUT_OF_DATE: &str = "The prompt is out of date; open it again";
const TOO_LARGE: &str = "Too large for the command line; copy it instead.";
const HANDOFF_CHANGED: &str = "The preview or the AI tool settings changed; check it and try again";

/// Starts the user's AI tool with the prompt the preview shows. The frontend
/// only names the preview (`launch_id`); the text, sections, command and folder
/// are the ones recorded for it, and the saved settings must still agree.
#[tauri::command]
pub async fn ask_ai(
    app: AppHandle,
    prompt_id: u64,
    sections: SectionsArg,
    launch_id: u64,
) -> Result<Asked, String> {
    let state = app.state::<AppState>();
    require_ai_help(&state)?;
    let launch = handoff::launcher()?;
    let labs = state.config.read().labs.clone();
    let shown = {
        let mut cache = state.prompt.lock();
        cache.get(prompt_id).ok_or(PROMPT_OUT_OF_DATE)?;
        cache
            .take(prompt_id, launch_id, sections.into())
            .ok_or(HANDOFF_CHANGED)?
    };
    tauri::async_runtime::spawn_blocking(move || {
        // Not the error's text: it can quote the command as typed.
        let command = aicmd::validate(&labs.ai_command).map_err(|_| HANDOFF_CHANGED.to_string())?;
        if command != shown.command || labs.ai_workdir != shown.workdir {
            return Err(HANDOFF_CHANGED.to_string());
        }
        let workdir = handoff::resolve_workdir(&shown.workdir)?;
        if !shown.fits {
            return Err(TOO_LARGE.to_string());
        }
        handoff::sweep_stale();
        // The message already says what failed.
        handoff::start(launch, &command, workdir, &shown.text).inspect_err(|e| {
            crate::log::line(&format!("ai hand-off failed: {e}"));
        })?;
        crate::log::line("ai hand-off: window opened");
        Ok(Asked {
            tool_name: command.tool_name,
            bytes: shown.text.len(),
        })
    })
    .await
    .map_err(|e| fail("The AI tool could not be opened", e))?
}

// ------------------------------------------------------------------ window --

#[tauri::command]
pub fn set_notch_size(
    app: AppHandle,
    width: u32,
    height: u32,
    hover: Option<notch::HoverRect>,
    region: Option<notch::HoverRect>,
    spring: Option<bool>,
    expanded: Option<bool>,
) -> Result<notch::NotchSpace, String> {
    let Some(window) = notch::window(&app) else {
        return Ok(notch::NotchSpace::default());
    };
    let placement = notch::Placement::of(&app.state::<AppState>().config.read());
    // `region` is the part of the window that is painted and clickable
    // (Windows only); `place` applies it. The answer is the room the frontend
    // lays the Windows panel out in (zeros on macOS and Linux).
    notch::remember_region(region, spring.unwrap_or(false), expanded.unwrap_or(false));
    let space = notch::place(&window, width.max(1), height.max(1), placement, hover);

    // Windows/Linux only: macOS already calls show() directly in setup().
    // First size report: the frontend being able to call this IPC is proof
    // the webview has actually loaded. See `AppState::notch_revealed`.
    #[cfg(not(target_os = "macos"))]
    {
        let state = app.state::<AppState>();
        // In widget mode the notch webview still runs -- it stays loaded so
        // switching back is instant -- and it still reports its size. That
        // report must NOT be the thing that shows a window the user chose not
        // to have on screen.
        let wanted = state.config.read().display_mode == DisplayMode::Notch;
        if wanted
            && !state
                .notch_revealed
                .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            let _ = window.show();
        }
    }
    Ok(space)
}

/// Moves the notch WITHOUT saving anything.
///
/// The two placement sliders call this on every step, so the bar travels
/// under the cursor instead of only jumping once Save is pressed. Nothing is
/// written to disk and the live config isn't touched either: Save is still
/// what makes it real, and closing the settings window without saving puts
/// the bar back (see `notch::open_settings`).
///
/// The values are clamped exactly the way `AppConfig::sanitized` clamps them,
/// so the preview can never show a position that saving would refuse.
///
/// Sync rather than async: this runs on every step of a drag and only moves a
/// window. Hopping onto the async pool per step would cost more than the work.
#[tauri::command]
pub fn preview_notch_placement(
    app: AppHandle,
    top_offset: i32,
    horizontal_offset: i32,
) -> Result<(), String> {
    let Some(window) = notch::window(&app) else {
        return Ok(());
    };
    notch::replace(
        &window,
        notch::Placement {
            top_offset: top_offset.clamp(0, model::TOP_OFFSET_MAX),
            horizontal_offset: horizontal_offset.clamp(
                -model::HORIZONTAL_OFFSET_LIMIT,
                model::HORIZONTAL_OFFSET_LIMIT,
            ),
        },
    );
    Ok(())
}

// ------------------------------------------------------------------ widget --

/// Switches between the notch and the widget, and persists the choice.
///
/// MUST BE ASYNC, for the same reason `open_settings` is: switching to widget
/// mode builds a window on first use, and a sync command blocks the main
/// thread the webview needs to start on.
#[tauri::command]
pub async fn set_display_mode(app: AppHandle, mode: String) -> Result<(), String> {
    let mode = DisplayMode::parse(&mode).ok_or_else(|| format!("Unknown display mode: {mode}"))?;

    let changed = {
        let state = app.state::<AppState>();
        let mut config = state.config.write();
        let changed = config.display_mode != mode;
        config.display_mode = mode;
        changed
    };
    if !changed {
        return Ok(());
    }

    let config = app.state::<AppState>().config.read().clone();
    config::save(&app, &config).map_err(|e| fail("Display mode could not be saved", e))?;
    widget::apply_mode(&app);
    emit_config(&app, &config);
    Ok(())
}

/// Hides the widget (its own Hide button) or brings it back (the tray menu).
/// Async because showing it may have to create the window first.
#[tauri::command]
pub async fn set_widget_visible(app: AppHandle, visible: bool) -> Result<(), String> {
    widget::set_visible(&app, visible).map_err(|e| fail("Widget could not be shown", e))
}

/// The screen's real notch dimensions. The frontend sizes the pill from
/// this: the area behind the notch is a physical hole, nothing drawn there
/// is visible.
#[tauri::command]
pub fn notch_metrics(app: AppHandle) -> notch::NotchMetrics {
    let Some(window) = notch::window(&app) else {
        return notch::NotchMetrics::default();
    };
    notch::metrics(&window)
}

#[tauri::command]
pub fn set_notch_visible(app: AppHandle, visible: bool) -> Result<(), String> {
    let Some(window) = notch::window(&app) else {
        return Ok(());
    };
    // Neither is a plain show()/hide(): the window's membership in the
    // special notch space has to be managed by hand, otherwise it either
    // drops below the menu bar when it comes back, or stops receiving mouse
    // events.
    let _ = window;
    if visible {
        notch::reveal(&app);
    } else {
        notch::conceal(&app);
    }
    Ok(())
}

/// MUST BE ASYNC. Sync commands run on Tauri's main thread, and creating a
/// window requires the message loop to keep spinning. When this was sync,
/// clicking "Settings" from the notch panel had the IPC call block the main
/// thread, the webview couldn't start, and the window opened pure white.
/// Called from the tray menu it looked fine, because there the IPC call
/// doesn't get in the way.
#[tauri::command]
pub async fn open_settings(app: AppHandle) -> Result<(), String> {
    notch::open_settings(&app).map_err(|e| fail("Settings window could not be opened", e))
}

/// Opens a link in the user's default browser.
#[tauri::command]
pub fn open_external(url: String) -> Result<(), String> {
    // http(s) only; don't let an arbitrary string from the webview launch
    // something else.
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err("Only http/https addresses can be opened.".to_string());
    }
    opener::open_browser(&url).map_err(|e| fail("Link could not be opened", e))
}

/// Full path to the log file; shown on the settings screen.
#[tauri::command]
pub fn log_path(app: AppHandle) -> String {
    crate::log::path(&app)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "(not found)".to_string())
}

#[tauri::command]
pub fn quit_app(app: AppHandle) {
    app.exit(0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aicmd::ValidCommand;

    #[test]
    fn the_config_event_never_carries_the_ai_command() {
        use std::sync::{Arc, Mutex};
        use tauri::Listener;

        let app = tauri::test::mock_app();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = seen.clone();
        // Registered like the frontend's `listen` without a target (`Any`),
        // which receives every event whatever it is addressed to.
        app.listen_any(CONFIG_EVENT, move |event| {
            sink.lock().unwrap().push(event.payload().to_string());
        });
        let mut config = AppConfig::default();
        config.labs.ai_command = vec!["claude".into(), "--api-key=typed-by-the-user".into()];
        config.labs.ai_workdir = model::AiWorkdir::Folder {
            path: "/home/me/private".into(),
        };
        config.gitlab_url = "https://gitlab.internal.example".into();

        emit_config(app.handle(), &config);

        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1, "{seen:?}");
        let sent: AppConfig = serde_json::from_str(&seen[0]).unwrap();
        assert!(sent.labs.ai_command.is_empty());
        assert_eq!(sent.labs.ai_workdir, model::AiWorkdir::default());
        assert_eq!(sent.gitlab_url, AppConfig::default().gitlab_url);
    }

    #[test]
    fn the_log_view_shows_at_most_200_lines_under_the_marker_of_a_capped_log() {
        let text: String = (1..=500).map(|i| format!("line {i}\n")).collect();
        for cut in [false, true] {
            let view = view_log(Trace::of(&text, cut));
            let lines: Vec<&str> = view.lines().collect();
            assert_eq!(lines.len(), 201, "{cut}");
            assert_eq!((lines[1], lines[200]), ("line 301", "line 500"), "{cut}");
            assert_eq!(lines[0].contains("earlier output omitted"), cut);
        }
    }

    #[test]
    fn only_the_settings_window_may_change_settings() {
        assert!(allowed_caller("settings"));
        for label in ["notch", "widget", "", "Settings", "settings2"] {
            assert!(!allowed_caller(label), "{label}");
        }
    }

    #[test]
    fn a_section_without_data_says_why() {
        let mut input = prompt_input(&snapshot_with("failed"), "42", 7, 1, "boom".into()).unwrap();
        let why = "Not available for GitHub".to_string();
        let notes = fill_sections(
            &mut input,
            PromptSections {
                ci_definition: Err(why.clone()),
                changed_files: Ok(vec!["src/a.rs".into()]),
            },
        );
        assert_eq!(notes.ci_definition, Some(why));
        assert_eq!(notes.changed_files, None);
        let prepared = prompt::prepare(input.clone()).with_notes(notes.clone());
        let available = prepared.sections_available();
        assert!(!available.ci_definition && available.changed_files);
        let view = view_of(1, &prepared, default_sections(&prepared));
        assert_eq!(view.section_notes, notes);
        assert!(!view.text.contains("src/a.rs"), "changed files start off");

        let empty = fill_sections(
            &mut input,
            PromptSections {
                ci_definition: Ok("\n".into()),
                changed_files: Ok(Vec::new()),
            },
        );
        assert_eq!(empty.ci_definition.as_deref(), Some("The CI file is empty"));
        assert_eq!(
            empty.changed_files.as_deref(),
            Some("The commit changed no files")
        );
    }

    fn snapshot_with(status: &str) -> Snapshot {
        use crate::model::{JobInfo, PipelineInfo, ProjectSnapshot, StageInfo, WatchedProject};
        let job = |id: u64, name: &str, status: &str| JobInfo {
            id,
            name: name.into(),
            stage: "test".into(),
            status: status.into(),
            allow_failure: false,
            duration: Some(83.4),
            web_url: String::new(),
            finished_at: None,
            downstream: None,
        };
        Snapshot {
            projects: vec![ProjectSnapshot {
                project: WatchedProject {
                    id: "42".into(),
                    provider: ProviderKind::Github,
                    git_ref: None,
                    label: None,
                },
                pipeline: Some(PipelineInfo {
                    project_id: "42".into(),
                    project_name: "group/app".into(),
                    project_url: String::new(),
                    id: 7,
                    git_ref: "main".into(),
                    sha: "0123456789abcdef".into(),
                    status: "failed".into(),
                    source: None,
                    web_url: String::new(),
                    created_at: None,
                    duration: None,
                    triggered_by: None,
                    commit_title: Some("Fix it".into()),
                    stages: vec![StageInfo {
                        name: "test".into(),
                        status: "failed".into(),
                        jobs: vec![job(1, "unit", status), job(2, "lint", "success")],
                    }],
                }),
                merge_requests: vec![],
                error: None,
            }],
            ..Snapshot::default()
        }
    }

    #[test]
    fn labs_off_refuses_prompts() {
        let state = AppState::new(AppConfig::default(), Default::default());
        assert_eq!(require_ai_help(&state), Err("AI help is off".to_string()));
        state.config.write().labs.ai_help = true;
        assert!(require_ai_help(&state).is_ok());
    }

    #[test]
    fn a_huge_log_is_cut_at_a_line_boundary() {
        assert_eq!(last_lines("a\nb\n", 100), "a\nb\n");
        // Cut inside "bbb": the partial line goes.
        assert_eq!(last_lines("aaa\nbbb\nccc\n", 6), "ccc\n");
        // Cut exactly at a line start: that line stays.
        assert_eq!(last_lines("aaa\nbbb\nccc\n", 8), "bbb\nccc\n");
        assert_eq!(last_lines("aaa\nbbb\nccc\n", 7), "ccc\n");
        assert_eq!(last_lines("no newline at all", 4), "");
        assert_eq!(last_lines("éééé\nx\n", 3), "x\n");
    }

    #[test]
    fn the_snapshot_maps_onto_the_prompt_input() {
        let i = prompt_input(&snapshot_with("failed"), "42", 7, 1, "raw log".into()).unwrap();
        assert_eq!(i.provider, "GitHub");
        assert_eq!(i.project, "group/app");
        assert_eq!((i.pipeline_id, i.git_ref.as_str()), (7, "main"));
        assert_eq!(i.commit_title.as_deref(), Some("Fix it"));
        assert_eq!((i.job_name.as_str(), i.stage.as_str()), ("unit", "test"));
        assert_eq!(i.duration_s, Some(83.4));
        assert_eq!(i.log, "raw log");
        assert!(i.ci_definition.is_none() && i.changed_files.is_none());
    }

    #[test]
    fn a_prompt_input_needs_the_current_failed_job() {
        let snap = snapshot_with("failed");
        assert!(prompt_input(&snap, "other", 7, 1, String::new()).is_err());
        let refusal = |s: &Snapshot, pipeline| {
            prompt_input(s, "42", pipeline, 1, String::new())
                .err()
                .unwrap_or_default()
        };
        assert!(refusal(&snap, 8).contains("no longer the latest"));
        let mut failed_poll = snapshot_with("failed");
        failed_poll.projects[0].pipeline = None;
        assert!(refusal(&failed_poll, 7).contains("could not be read"));
        assert!(prompt_input(&snap, "42", 7, 9, String::new()).is_err());
        assert!(prompt_input(&snap, "42", 7, 2, String::new()).is_err());
        assert!(prompt_input(&snapshot_with("running"), "42", 7, 1, String::new()).is_err());
    }

    #[test]
    fn the_first_view_leaves_out_sections_without_data() {
        let input = prompt_input(&snapshot_with("failed"), "42", 7, 1, "ERROR boom\n".into());
        let prepared = prompt::prepare(input.unwrap());
        let s = default_sections(&prepared);
        assert!(s.context && s.error_lines && s.log_tail);
        assert!(!s.ci_definition && !s.changed_files);
        let view = view_of(3, &prepared, s);
        assert_eq!(view.prompt_id, 3);
        assert!(view.text.contains("ERROR boom") && view.fits);
        assert!(!view.sections_available.ci_definition);
        assert_eq!(view.handoff_supported, handoff::offered());
        assert!(view.handoff.is_none());
    }

    #[test]
    fn the_preview_and_ask_agree_on_what_fits() {
        let input = prompt_input(&snapshot_with("failed"), "42", 7, 1, "ERROR boom\n".into());
        let prepared = prompt::prepare(input.unwrap());
        let command = ValidCommand {
            program: "tool".into(),
            args: vec!["{prompt}".to_string()],
            tool_name: "tool".to_string(),
        };
        // Within the Windows byte cap, but twice as long once escaped.
        let quotes = "\"".repeat(17_000);
        assert!(quotes.len() <= prompt::CAP_WINDOWS);
        for (windows, text, expected) in [
            (true, quotes.as_str(), false),
            (false, quotes.as_str(), true),
            (true, "short", true),
            (false, "short", true),
        ] {
            let mut view = view_of(3, &prepared, default_sections(&prepared));
            view.text = text.to_string();
            let shown = record_of(windows, &mut view, command.clone(), Default::default(), 9);
            // `ask_ai` refuses on `Shown.fits`; the button follows `view.fits`.
            assert_eq!((view.fits, shown.fits), (expected, expected), "{windows}");
        }
        // A prompt over the byte cap stays refused.
        let mut view = view_of(3, &prepared, default_sections(&prepared));
        view.fits = false;
        let shown = record_of(false, &mut view, command, Default::default(), 9);
        assert!(!view.fits && !shown.fits);
    }
}
