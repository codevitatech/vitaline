//! Fits a prompt into a byte cap: trim the log tail first, then drop the
//! changed files, then the CI job definition.

use super::{Prepared, PromptResult, Render, Sections, MAX_TAIL_LINES};

const CHANGED_FILES: &str = "changed files";
const CI_DEFINITION: &str = "CI job definition";

pub(super) fn fit(p: &Prepared, sections: &Sections, cap: usize) -> PromptResult {
    let tail_total = if sections.log_tail {
        p.log_lines.len().min(MAX_TAIL_LINES)
    } else {
        0
    };
    let mut opts = Render {
        context: sections.context,
        error_lines: sections.error_lines,
        tail: tail_total,
        ci_definition: sections.ci_definition && p.ci_definition.is_some(),
        changed_files: sections.changed_files && !p.changed_files.is_empty(),
    };
    let full = p.render(&opts);
    if full.text.len() <= cap {
        return result(full, cap, true, false, Vec::new());
    }

    let mut dropped: Vec<&'static str> = Vec::new();
    // The tail keeps at least one line while another section can still go.
    let min_tail = tail_total.min(1);
    for stage in 0..3 {
        match stage {
            1 if opts.changed_files => {
                opts.changed_files = false;
                dropped.push(CHANGED_FILES);
            }
            2 if opts.ci_definition => {
                opts.ci_definition = false;
                dropped.push(CI_DEFINITION);
            }
            1 | 2 => continue,
            _ => {}
        }
        if let Some(tail) = largest_tail(p, &opts, cap, min_tail, tail_total) {
            return fitted(p, opts, tail, tail_total, cap, dropped);
        }
    }
    // Last resort: no tail at all.
    if tail_total > 0 {
        if let Some(tail) = largest_tail(p, &opts, cap, 0, 0) {
            return fitted(p, opts, tail, tail_total, cap, dropped);
        }
    }
    // The required sections alone exceed the cap. The text is the full prompt
    // the user asked for, for Copy; Ask is refused on `fits == false`.
    result(full, cap, false, false, Vec::new())
}

fn fitted(
    p: &Prepared,
    mut opts: Render,
    tail: usize,
    tail_total: usize,
    cap: usize,
    dropped: Vec<&'static str>,
) -> PromptResult {
    opts.tail = tail;
    result(p.render(&opts), cap, true, tail < tail_total, dropped)
}

/// The most tail lines in `[min, max]` that fit under `cap` with `opts`, or
/// `None` when even `min` does not. The size grows with the lines, so a
/// binary search finds it.
fn largest_tail(p: &Prepared, opts: &Render, cap: usize, min: usize, max: usize) -> Option<usize> {
    let size = |tail: usize| p.render(&Render { tail, ..*opts }).text.len();
    if size(min) > cap {
        return None;
    }
    let (mut low, mut high) = (min, max);
    while low < high {
        let mid = low + (high - low).div_ceil(2);
        if size(mid) <= cap {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    Some(low)
}

fn result(
    r: super::Rendered,
    cap: usize,
    fits: bool,
    trimmed_tail: bool,
    dropped: Vec<&'static str>,
) -> PromptResult {
    PromptResult {
        bytes: r.text.len(),
        text: r.text,
        cap_bytes: cap,
        masked: r.masked,
        hidden_removed: r.hidden,
        trimmed_tail,
        dropped,
        fits,
    }
}
