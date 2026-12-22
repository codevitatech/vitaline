import { useEffect, useRef, useState } from "react";
import {
  askAi,
  buildFailurePrompt,
  errorText,
  onConfig,
  prepareFailurePrompt,
} from "../lib/api";
import { useTauriEvent } from "../hooks/useTauriEvent";
import type { Asked, JobInfo, PromptSections, PromptView } from "../types";

interface Props {
  projectId: string;
  pipelineId: number;
  job: JobInfo;
  onBack: () => void;
}

const CHIPS: { key: keyof PromptSections; label: string }[] = [
  { key: "context", label: "Context" },
  { key: "errorLines", label: "Error lines" },
  { key: "logTail", label: "Log tail" },
  { key: "ciDefinition", label: "CI job definition" },
  { key: "changedFiles", label: "Changed files" },
];

/** Why an optional chip is disabled. */
function missing(v: PromptView, key: keyof PromptSections): string {
  if (key === "ciDefinition" || key === "changedFiles") {
    return v.sectionNotes[key] ?? "Not available";
  }
  return "No data in this log";
}

const plural = (n: number, one: string, many: string) =>
  `${n} ${n === 1 ? one : many}`;

const kb = (bytes: number) => (bytes / 1024).toFixed(1);

/** The numbers line of the header; parts that are 0 are left out. */
function stats(v: PromptView): string {
  const parts = [`${kb(v.bytes)} KB of ${kb(v.capBytes)} KB`];
  if (v.masked > 0) {
    parts.push(`${plural(v.masked, "secret", "secrets")} masked`);
  }
  if (v.hiddenRemoved > 0) {
    parts.push(
      `${plural(v.hiddenRemoved, "hidden character", "hidden characters")} removed`,
    );
  }
  return parts.join(" · ");
}

/**
 * The failure prompt exactly as a tool would get it (Labs: AI help). The text
 * comes from the job log and is untrusted; React escapes it in the `<pre>`.
 */
export function PromptPreview({ projectId, pipelineId, job, onBack }: Props) {
  const [view, setView] = useState<PromptView | null>(null);
  const [pending, setPending] = useState(false);
  const request = useRef(0);
  // The sections last asked for, which `view` lags while a build is pending.
  const wanted = useRef<PromptSections | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  const [copyError, setCopyError] = useState<string | null>(null);
  const [asking, setAsking] = useState(false);
  const [askError, setAskError] = useState<string | null>(null);
  const [asked, setAsked] = useState<Asked | null>(null);

  useEffect(() => {
    let alive = true;
    prepareFailurePrompt(projectId, pipelineId, job.id)
      .then((v) => {
        if (!alive) return;
        setView(v);
      })
      .catch((e) => alive && setError(errorText(e)));
    return () => {
      alive = false;
    };
  }, [projectId, pipelineId, job.id]);

  // The chips show the sections of the text on screen (`view.sections`), so
  // a failed rebuild leaves both as they were. Copy is off while a build is
  // pending, so the clipboard always gets the bytes the preview shows.
  const rebuild = (promptId: number, sections: PromptSections) => {
    const mine = ++request.current;
    wanted.current = sections;
    setPending(true);
    setCopied(false);
    buildFailurePrompt(promptId, sections)
      .then((v) => {
        if (mine !== request.current) return;
        setView(v);
        setError(null);
      })
      .catch((e) => mine === request.current && setError(errorText(e)))
      .finally(() => mine === request.current && setPending(false));
  };

  const toggle = (key: keyof PromptSections) => {
    if (!view || pending) return;
    setAskError(null);
    rebuild(view.promptId, { ...view.sections, [key]: !view.sections[key] });
  };

  // The settings may change while the preview is open: show what would run now.
  useTauriEvent(onConfig, () => {
    if (!view) return;
    setAskError(null);
    rebuild(view.promptId, wanted.current ?? view.sections);
  });

  const ask = () => {
    if (!view?.handoff || error || pending || asking) return;
    setAsking(true);
    setAskError(null);
    askAi(view.promptId, view.sections, view.handoff.launchId)
      .then(setAsked)
      .catch((e) => {
        setAskError(errorText(e));
        // A preview launches once, and what would run may have changed.
        rebuild(view.promptId, wanted.current ?? view.sections);
      })
      .finally(() => setAsking(false));
  };

  const copy = () => {
    if (!view || error || pending) return;
    setCopyError(null);
    navigator.clipboard
      .writeText(view.text)
      .then(() => setCopied(true))
      .catch((e) => {
        setCopied(false);
        setCopyError(`Could not copy: ${errorText(e)}`);
      });
  };

  if (asked) {
    return (
      <>
        <div className="trace__head prompt__head">
          <strong>Failure prompt</strong>
        </div>
        <p className="prompt__sent">
          Opened {asked.toolName} in a new window with the failure prompt (
          {kb(asked.bytes)} KB).
        </p>
        <div className="prompt__foot">
          <div className="prompt__actions prompt__actions--end">
            <button type="button" onClick={onBack}>
              Back to log
            </button>
          </div>
        </div>
      </>
    );
  }

  const handoff = view?.handoffSupported ? view.handoff : null;

  return (
    <>
      <div className="trace__head prompt__head">
        <strong>Failure prompt</strong>
        <span className="trace__stage">
          {job.name}
          {job.stage ? ` · ${job.stage}` : ""}
        </span>
        {view && <span className="prompt__stats">{stats(view)}</span>}
      </div>
      <div className="prompt__chips">
        {CHIPS.map(({ key, label }) => {
          const available = view?.sectionsAvailable[key] ?? false;
          const optional = key !== "context";
          const disabled = !view || (optional && !available);
          const on = view?.sections[key] ?? false;
          return (
            <button
              key={key}
              type="button"
              className={`prompt__chip${on ? " prompt__chip--on" : ""}`}
              aria-pressed={on}
              disabled={disabled || pending}
              title={
                view && optional && !available ? missing(view, key) : undefined
              }
              onClick={() => toggle(key)}
            >
              <span aria-hidden="true">{on ? "✓" : "+"}</span> {label}
            </button>
          );
        })}
      </div>
      <pre className="trace__body prompt__text">
        {error
          ? `The prompt could not be built: ${error}`
          : (view?.text ?? "Preparing…")}
      </pre>
      {handoff && (
        <div className="prompt__runs">
          Runs: {handoff.command} · in {handoff.workdir ?? "a new empty folder"}
        </div>
      )}
      <div className="prompt__foot">
        <span className="prompt__note">
          The tool gets exactly this text. A tool that uses a remote model sends
          it off this computer.
          {copyError && <span className="prompt__error"> {copyError}</span>}
          {askError && <span className="prompt__error"> {askError}</span>}
          {handoff && view && !view.fits && (
            <span className="prompt__error">
              {" "}
              Too large for the command line; copy it instead.
            </span>
          )}
        </span>
        <div className="prompt__actions">
          {handoff && (
            <button
              type="button"
              className="primary"
              disabled={!view?.fits || !!error || pending || asking}
              onClick={ask}
            >
              Ask {handoff.toolName}
            </button>
          )}
          <button
            type="button"
            disabled={!view || !!error || pending}
            onClick={copy}
          >
            {copied ? "Copied" : "Copy"}
          </button>
          <button type="button" onClick={onBack}>
            Back to log
          </button>
        </div>
      </div>
    </>
  );
}
