import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type {
  Asked,
  AiCommandFound,
  AppConfig,
  DisplayMode,
  NotchMetrics,
  PromptSections,
  PromptView,
  ProviderKind,
  Snapshot,
  TickerItem,
  TokenState,
  TokenStates,
} from "../types";

/** Rust emits this event on every poll loop iteration in the background. */
export const SNAPSHOT_EVENT = "pipelines://updated";
/** When "Show/hide notch" is selected from the tray menu. */
export const TOGGLE_EVENT = "notch://toggle";
/** When Rust announces a new MR / pipeline change; becomes a scrolling ticker in the notch. */
export const TICKER_EVENT = "notch://ticker";
/**
 * Emitted by Rust when the cursor enters/leaves the notch.
 *
 * We can't rely on the DOM's `onMouseEnter`: WKWebView only sets up its mouse
 * tracking area "while the app is active"; while the user is in another app,
 * the webview sees no movement at all and hovering over the notch did nothing.
 */
export const HOVER_EVENT = "notch://hover";
/**
 * Emitted by Rust after the config changes, from wherever it changed — the
 * settings window, the tray's "Widget mode" item, either surface's own mode
 * button. Surfaces that render FROM the config (the widget's opacity, the
 * settings window's mode radio) follow this instead of only seeing the value
 * they were opened with.
 */
export const CONFIG_EVENT = "config://updated";

export const getSnapshot = () => invoke<Snapshot>("get_snapshot");
export const refreshNow = () => invoke<Snapshot>("refresh_now");

export const getConfig = () => invoke<AppConfig>("get_config");
export const saveConfig = (config: AppConfig) =>
  invoke<AppConfig>("save_config", { config });

/** Rust is the judge; a refused command rejects with the message to show. */
export const validateAiCommand = (argv: string[]) =>
  invoke<AiCommandFound>("validate_ai_command", { argv });

export const getTokenStates = () => invoke<TokenStates>("get_token_states");
export const setToken = (provider: ProviderKind, token: string) =>
  invoke<TokenState>("set_token", { provider, token });
export const clearToken = (provider: ProviderKind) =>
  invoke<TokenState>("clear_token", { provider });

export const retryPipeline = (projectId: string, pipelineId: number) =>
  invoke<void>("retry_pipeline", { projectId, pipelineId });
export const cancelPipeline = (projectId: string, pipelineId: number) =>
  invoke<void>("cancel_pipeline", { projectId, pipelineId });
export const retryJob = (projectId: string, jobId: number) =>
  invoke<void>("retry_job", { projectId, jobId });
export const cancelJob = (projectId: string, jobId: number) =>
  invoke<void>("cancel_job", { projectId, jobId });
export const playJob = (projectId: string, jobId: number) =>
  invoke<void>("play_job", { projectId, jobId });

/** The job's log tail (last ~200 lines). pipelineId is required for Azure. */
export const jobTrace = (
  projectId: string,
  pipelineId: number,
  jobId: number,
) => invoke<string>("job_trace", { projectId, pipelineId, jobId });

/**
 * Builds the failure prompt of a failed job (Labs: AI help). Rust fetches the
 * raw log itself; no log is passed in.
 */
export const prepareFailurePrompt = (
  projectId: string,
  pipelineId: number,
  jobId: number,
) =>
  invoke<PromptView>("prepare_failure_prompt", {
    projectId,
    pipelineId,
    jobId,
  });

/** Rebuilds the prepared prompt for other sections; no network. */
export const buildFailurePrompt = (
  promptId: number,
  sections: PromptSections,
) => invoke<PromptView>("build_failure_prompt", { promptId, sections });

/**
 * Opens the user's AI tool in a new window with the prompt the preview shows.
 * Rust takes the command from the saved settings.
 */
export const askAi = (
  promptId: number,
  sections: PromptSections,
  launchId: number,
) => invoke<Asked>("ask_ai", { promptId, sections, launchId });

/**
 * The panel's visible rectangle inside the window, in CSS px relative to the
 * window's top-left. The window is intentionally larger than the panel (spring
 * slack + lagging shrink); Rust's cursor watcher needs the panel, not the frame.
 */
export interface HoverRect {
  left: number;
  width: number;
  height: number;
}

/**
 * Windows: the room the panel is laid out in, in px from the window's left
 * edge: the work area's extent and where the bar wants its centre.
 */
export interface NotchSpace {
  areaLeft: number;
  areaRight: number;
  center: number;
}

export const setNotchSize = (
  width: number,
  height: number,
  hover?: HoverRect,
  region?: HoverRect,
  spring?: boolean,
  expanded?: boolean,
) =>
  invoke<NotchSpace>("set_notch_size", {
    width,
    height,
    hover,
    region,
    spring,
    expanded,
  });
/** Windows: the notch's room changed without a size report (a moved slider). */
export const onNotchSpace = (
  fn: (space: NotchSpace) => void,
): Promise<UnlistenFn> =>
  listen<NotchSpace>("notch://space", (event) => fn(event.payload));
export const setNotchVisible = (visible: boolean) =>
  invoke<void>("set_notch_visible", { visible });

/** The screen's real notch dimensions; the pill is sized from these. */
export const notchMetrics = () => invoke<NotchMetrics>("notch_metrics");

/**
 * Moves the notch without saving anything — what the two placement sliders
 * call on every step, so the bar travels while you drag. Closing the settings
 * window without saving puts it back.
 */
export const previewNotchPlacement = (
  topOffset: number,
  horizontalOffset: number,
) => invoke<void>("preview_notch_placement", { topOffset, horizontalOffset });

/** Switches surfaces: hides the notch and opens the widget, or the reverse. */
export const setDisplayMode = (mode: DisplayMode) =>
  invoke<void>("set_display_mode", { mode });

/** Hides the widget (its own Hide button) or brings it back (the tray menu). */
export const setWidgetVisible = (visible: boolean) =>
  invoke<void>("set_widget_visible", { visible });

/** Hover state coming from Rust's cursor watcher. */
export const onHover = (fn: (inside: boolean) => void): Promise<UnlistenFn> =>
  listen<boolean>(HOVER_EVENT, (event) => fn(event.payload));

export const openSettings = () => invoke<void>("open_settings");

/** Opens a link in the default browser (on the Rust side). */
export const openExternal = (url: string) =>
  invoke<void>("open_external", { url });
export const quitApp = () => invoke<void>("quit_app");

/** Path to the log file; shown on the settings screen. */
export const logPath = () => invoke<string>("log_path");

export function onSnapshot(
  handler: (snapshot: Snapshot) => void,
): Promise<UnlistenFn> {
  return listen<Snapshot>(SNAPSHOT_EVENT, (event) => handler(event.payload));
}

// A payload-less event, but kept with the same signature as the others so
// it can be used with `useTauriEvent`.
export function onToggle(
  handler: (payload: unknown) => void,
): Promise<UnlistenFn> {
  return listen(TOGGLE_EVENT, (event) => handler(event.payload));
}

export function onTicker(
  handler: (item: TickerItem) => void,
): Promise<UnlistenFn> {
  return listen<TickerItem>(TICKER_EVENT, (event) => handler(event.payload));
}

export function onConfig(
  handler: (config: AppConfig) => void,
): Promise<UnlistenFn> {
  return listen<AppConfig>(CONFIG_EVENT, (event) => handler(event.payload));
}

/** Errors from Rust come back as strings; read them the same way everywhere. */
export function errorText(err: unknown): string {
  if (typeof err === "string") return err;
  if (err instanceof Error) return err.message;
  return String(err);
}
