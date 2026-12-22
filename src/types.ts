// These types are a 1:1 mirror of the serde structs in
// src-tauri/src/model.rs. The Rust side uses `rename_all = "camelCase"`;
// if you change one, change the other too.

export type PipelineStatus =
  | "created"
  | "waiting_for_resource"
  | "preparing"
  | "pending"
  | "running"
  | "success"
  | "failed"
  | "canceled"
  | "canceling"
  | "skipped"
  | "manual"
  | "scheduled"
  | "none"
  | "unknown";

export type ProviderKind = "gitlab" | "github" | "azure";

export interface WatchedProject {
  /**
   * GitLab: numeric id or "group/project"; GitHub: "owner/repo";
   * Azure: "Project" or "Project/DefinitionId".
   */
  id: string;
  provider: ProviderKind;
  /** Only watch this branch. Empty means the project's most recent pipeline. */
  gitRef: string | null;
  /** Short name shown in the notch. Empty means the name from GitLab. */
  label: string | null;
}

/** Which surface shows the status. Exactly one is on screen at a time. */
export type DisplayMode = "notch" | "widget";

/**
 * Where the widget sits in the window stack. `front` is above everything,
 * `desktop` is below every normal window — visible on the desktop, never in
 * front of what you're working on.
 */
export type WidgetLayer = "front" | "desktop";

export interface WidgetConfig {
  /**
   * Logical position of the window's top-left corner, or null until the
   * widget has been placed once. Rust owns these — they're written when the
   * user drags or resizes the window (see widget.rs `remember_geometry`).
   */
  x: number | null;
  y: number | null;
  width: number;
  height: number;
  layer: WidgetLayer;
  /**
   * Background opacity, 0.35..=1. Only the panel's background fades; text and
   * status colors stay fully opaque, so a see-through widget stays readable.
   */
  opacity: number;
}

export interface AppConfig {
  /** e.g. https://gitlab.com or https://gitlab.company.com */
  gitlabUrl: string;
  /** https://api.github.com for github.com; https://host/api/v3 for GHES */
  githubUrl: string;
  /** https://dev.azure.com/organization — required if Azure is used. */
  azureOrgUrl: string;
  watched: WatchedProject[];
  /** How often the providers are polled. Clamped to 15..3600 by Rust. */
  pollSeconds: number;
  notifyOnFailure: boolean;
  notifyOnRecovery: boolean;
  /** Whether the notch should appear as just a pill at startup. */
  startCollapsed: boolean;
  /** macOS: stay on every Space and above full-screen apps. */
  showOnAllSpaces: boolean;
  /** How far the notch is offset down from the top of the screen (px). */
  topOffset: number;
  /**
   * Bar width on a screen with no physical notch (px). A notched Mac ignores
   * it: there the pill's width is measured from its own content plus the hole
   * in the display. Clamped to 240..900 by Rust.
   */
  notchWidth: number;
  /**
   * Nudge left (negative) or right (positive) of the horizontal center, in
   * px. 0 is dead center. Rust clamps the result into the screen's work area,
   * so a value larger than the screen just parks the notch against that edge.
   * A screen with a physical notch ignores this.
   */
  horizontalOffset: number;
  /** Also watch open merge requests (one extra request per project). */
  watchMergeRequests: boolean;
  notifyOnNewMergeRequest: boolean;
  /** Only notify about MRs opened against the project's watched branch. */
  notifyOnlyWatchedBranchMr: boolean;
  /** Notch or widget; the other surface is hidden. */
  displayMode: DisplayMode;
  widget: WidgetConfig;
  /** Experiments, off until turned on (Settings > Labs). */
  labs: LabsConfig;
}

/** Where the AI tool is started; mirrors `AiWorkdir` in model.rs. */
export type AiWorkdir = { kind: "temp" } | { kind: "folder"; path: string };

export interface LabsConfig {
  /** "AI help for failed jobs". */
  aiHelp: boolean;
  /** The user's AI tool: program first, then one argument per entry. */
  aiCommand: string[];
  aiWorkdir: AiWorkdir;
}

/** The answer of `validate_ai_command` when the command passed. */
export interface AiCommandFound {
  program: string;
  toolName: string;
}

export interface JobInfo {
  id: number;
  name: string;
  stage: string;
  status: PipelineStatus;
  allowFailure: boolean;
  /** seconds */
  duration: number | null;
  webUrl: string;
  finishedAt: string | null;
  /** The downstream pipeline this job triggered, if it's a bridge job; absent otherwise. */
  downstream?: DownstreamInfo;
}

/** The downstream (child or multi-project) pipeline triggered by a bridge job. */
export interface DownstreamInfo {
  id: number;
  status: PipelineStatus;
  webUrl: string;
  gitRef: string | null;
  /**
   * The downstream pipeline's own jobs. Shown read-only: these jobs may
   * belong to a different project that isn't itself in the watched list, so
   * retry/cancel/log commands don't work for them.
   */
  stages: StageInfo[];
}

export interface StageInfo {
  name: string;
  status: PipelineStatus;
  jobs: JobInfo[];
}

export interface PipelineInfo {
  projectId: string;
  projectName: string;
  projectUrl: string;
  id: number;
  gitRef: string;
  sha: string;
  status: PipelineStatus;
  source: string | null;
  webUrl: string;
  createdAt: string | null;
  /** seconds */
  duration: number | null;
  triggeredBy: string | null;
  commitTitle: string | null;
  stages: StageInfo[];
}

export interface MergeRequestInfo {
  iid: number;
  title: string;
  author: string | null;
  sourceBranch: string;
  targetBranch: string;
  webUrl: string;
  createdAt: string | null;
  draft: boolean;
}

export interface ProjectSnapshot {
  project: WatchedProject;
  pipeline: PipelineInfo | null;
  mergeRequests: MergeRequestInfo[];
  error: string | null;
}

export interface Snapshot {
  projects: ProjectSnapshot[];
  overall: PipelineStatus;
  /** ISO 8601 */
  fetchedAt: string;
  /** Whether a token has been entered and at least one project has been added. */
  configured: boolean;
}

export interface TokenState {
  present: boolean;
  /** The provider's username, if the token has been verified. */
  username: string | null;
}

export interface TokenStates {
  gitlab: TokenState;
  github: TokenState;
  azure: TokenState;
}

/** An announcement shown as scrolling text in the notch. */
export interface TickerItem {
  text: string;
  url: string | null;
}

/**
 * The screen's real notch dimensions (macOS, logical points).
 *
 * The area behind the notch is a physical hole: nothing drawn there is
 * visible. That's why the pill places its content in the "ears" to the
 * notch's left/right.
 */
export interface NotchMetrics {
  hasNotch: boolean;
  notchWidth: number;
  notchHeight: number;
  menuBarHeight: number;
}

/** The optional sections of the failure prompt; mirrors `SectionsArg` in commands.rs. */
export interface PromptSections {
  context: boolean;
  errorLines: boolean;
  logTail: boolean;
  ciDefinition: boolean;
  changedFiles: boolean;
}

/** The failure prompt and its numbers; mirrors `PromptView` in commands.rs. */
export interface PromptView {
  promptId: number;
  /** Exactly what Copy copies. */
  text: string;
  bytes: number;
  capBytes: number;
  /** Credentials masked in the text. */
  masked: number;
  /** Hidden characters removed from the text. */
  hiddenRemoved: number;
  trimmedTail: boolean;
  dropped: string[];
  /**
   * False when the required sections alone exceed the cap or, with an AI tool
   * set on Windows, when its escaped command line would be too long.
   */
  fits: boolean;
  /** The sections this text was built with. */
  sections: PromptSections;
  /** Which optional sections have data. */
  sectionsAvailable: PromptSections;
  /** Why a fetched section is not available; mirrors `SectionNotes`. */
  sectionNotes: { ciDefinition: string | null; changedFiles: string | null };
  /** False on a platform without a hand-off: no "Ask" button. */
  handoffSupported: boolean;
  /** What "Ask <tool>" would run; null while the saved command is not valid. */
  handoff: HandoffInfo | null;
}

/** Mirrors `HandoffInfo` in commands.rs. */
export interface HandoffInfo {
  /** Names this preview; `askAi` sends it back. */
  launchId: number;
  toolName: string;
  /**
   * The program and arguments on one escaped line, `{prompt}` as typed and
   * plain keys masked.
   */
  command: string;
  /** The user's folder; null for a new empty one. */
  workdir: string | null;
}

/** What `ask_ai` started; mirrors `Asked` in commands.rs. */
export interface Asked {
  toolName: string;
  bytes: number;
}
