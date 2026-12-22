//! Runs the labelled set in `../testdata/evals/redaction.txt`, built from real
//! CI log lines, against the rules. The file documents its own format.

use super::*;
use std::collections::BTreeMap;

const SET: &str = include_str!("../testdata/evals/redaction.txt");

#[derive(Default)]
struct Sample {
    name: String,
    source: String,
    input: Vec<String>,
    keep: Vec<String>,
    mask: Vec<String>,
    known: bool,
}

fn samples() -> Vec<Sample> {
    let text = SET.replace("<+>", "");
    let mut all: Vec<Sample> = Vec::new();
    for line in text.lines() {
        if let Some(name) = line.strip_prefix("=== ") {
            all.push(Sample {
                name: name.to_string(),
                ..Sample::default()
            });
            continue;
        }
        let Some(s) = all.last_mut() else { continue };
        if let Some(v) = line.strip_prefix("source: ") {
            s.source = v.to_string();
        } else if let Some(v) = line.strip_prefix("in: ") {
            s.input.push(v.to_string());
        } else if let Some(v) = line.strip_prefix("keep: ") {
            s.keep.push(v.to_string());
        } else if let Some(v) = line.strip_prefix("mask: ") {
            s.mask.push(v.to_string());
        } else if line.starts_with("known: ") {
            s.known = true;
        } else {
            assert!(line.is_empty(), "{}: unknown line {line:?}", s.name);
        }
    }
    all
}

#[test]
fn redaction_eval_set() {
    let mut buckets = BTreeMap::from([("missed-secret", 0), ("masked-harmless", 0), ("ok", 0)]);
    let mut sources: BTreeMap<String, usize> = BTreeMap::new();
    let mut failures = Vec::new();
    for s in samples() {
        let input = s.input.join("\n");
        for part in s.keep.iter().chain(&s.mask) {
            assert!(
                input.contains(part),
                "{}: {part:?} is not in the input",
                s.name
            );
        }
        assert!(
            !s.keep.is_empty() || !s.mask.is_empty(),
            "{}: no label",
            s.name
        );
        let (got, _) = redact(&input);
        let bucket = if s.mask.iter().any(|m| got.contains(m.as_str())) {
            "missed-secret"
        } else if s.keep.iter().any(|k| !got.contains(k.as_str())) {
            "masked-harmless"
        } else {
            "ok"
        };
        *buckets.entry(bucket).or_default() += 1;
        *sources.entry(s.source.clone()).or_default() += 1;
        let expected = if s.known { "masked-harmless" } else { "ok" };
        if bucket != expected {
            failures.push(format!(
                "{}: {bucket}, expected {expected}: {got:?}",
                s.name
            ));
        }
    }
    println!("samples by source: {sources:?}");
    println!("buckets: {buckets:?}");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
