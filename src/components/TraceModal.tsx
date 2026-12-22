import { useEffect, useState } from "react";
import { errorText, getConfig, jobTrace } from "../lib/api";
import { PromptPreview } from "./PromptPreview";
import type { JobInfo } from "../types";

interface Props {
  projectId: string;
  /** Azure's log endpoint needs the build id; the other providers ignore it. */
  pipelineId: number;
  job: JobInfo;
  onClose: () => void;
}

/** Shows the tail of the job log inside the notch. */
export function TraceModal({ projectId, pipelineId, job, onClose }: Props) {
  const [text, setText] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [aiHelp, setAiHelp] = useState(false);
  const [preview, setPreview] = useState(false);

  // Read when the log opens; Rust refuses the commands again when it is off.
  useEffect(() => {
    let alive = true;
    getConfig()
      .then((c) => alive && setAiHelp(c.labs.aiHelp))
      .catch(() => alive && setAiHelp(false));
    return () => {
      alive = false;
    };
  }, []);

  useEffect(() => {
    let alive = true;
    setText(null);
    setError(null);
    jobTrace(projectId, pipelineId, job.id)
      .then((t) => alive && setText(t.trimEnd() || "(empty log)"))
      .catch((e) => alive && setError(errorText(e)));
    return () => {
      alive = false;
    };
  }, [projectId, pipelineId, job.id]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      // The first Escape leaves the preview, the second closes the modal.
      if (preview) setPreview(false);
      else onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose, preview]);

  if (preview) {
    return (
      <div className="trace">
        <PromptPreview
          projectId={projectId}
          pipelineId={pipelineId}
          job={job}
          onBack={() => setPreview(false)}
        />
      </div>
    );
  }

  return (
    <div className="trace">
      <div className="trace__head">
        <strong>{job.name}</strong>
        <span className="trace__stage">{job.stage}</span>
        {job.status === "failed" && aiHelp && (
          <button
            type="button"
            className="trace__ask"
            aria-label="Ask AI about this failed job"
            onClick={() => setPreview(true)}
          >
            <svg
              viewBox="0 0 16 16"
              width="12"
              height="12"
              fill="none"
              stroke="currentColor"
              strokeWidth="1.4"
              strokeLinecap="round"
              strokeLinejoin="round"
              aria-hidden="true"
            >
              <path d="M7 2l1.4 3.6L12 7l-3.6 1.4L7 12 5.6 8.4 2 7l3.6-1.4z" />
              <path d="M12.5 10.5l.5 1.5 1.5.5-1.5.5-.5 1.5-.5-1.5-1.5-.5 1.5-.5z" />
            </svg>{" "}
            Ask AI
          </button>
        )}
        <button
          type="button"
          className={job.status === "failed" && aiHelp ? undefined : "trace__close"}
          onClick={onClose}
        >
          Close
        </button>
      </div>
      <pre className="trace__body">
        {error ? `Log could not be fetched: ${error}` : (text ?? "Loading…")}
      </pre>
    </div>
  );
}
