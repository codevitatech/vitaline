//! Values in markup and instruction forms: XML elements and attributes, property
//! lists and Dockerfile `ENV`. A port of glabby's `redact_markup.go`.

use super::*;

/// Bounds how far a tag or a name is searched, so a hostile line of `<` stays
/// linear.
const MAX_TAG_LENGTH: usize = 4096;
/// Bounds the `[build 3/7]` stage text of a BuildKit line.
const MAX_STAGE_PREFIX: usize = 80;

/// Parses `<name>value</name>` at `i` (`b[i] == '<'`) for a sensitive name and
/// returns the `[start, end)` of the trimmed value.
pub(super) fn xml_element_value(b: &[u8], i: usize) -> Option<(usize, usize)> {
    let mut j = i + 1;
    while j < b.len() && (is_identifier_byte(b[j]) || b[j] == b'.' || b[j] == b':') {
        j += 1;
    }
    if j == i + 1 || j >= b.len() || b[j] != b'>' || !is_sensitive_name(&b[i + 1..j]) {
        return None;
    }
    let name = &b[i + 1..j];
    if name.eq_ignore_ascii_case(b"key") || name.eq_ignore_ascii_case(b"name") {
        return None; // these name a value (a plist key); they do not hold one
    }
    let closing = b[j + 1..].iter().position(|&c| c == b'<' || c == b'\n')?;
    let value_end = j + 1 + closing;
    let tail = &b[value_end..];
    if tail.len() < name.len() + 3
        || &tail[..2] != b"</"
        || !tail[2..2 + name.len()].eq_ignore_ascii_case(name)
        || tail[2 + name.len()] != b'>'
    {
        return None;
    }
    trimmed_value_span(b, j + 1, value_end)
}

/// The `[start, end)` of the trimmed text in `b[from..to]`, unless it is empty
/// or already masked.
fn trimmed_value_span(b: &[u8], from: usize, to: usize) -> Option<(usize, usize)> {
    let raw = &b[from..to];
    let value = trim_ws(raw);
    if value.is_empty() || is_mask(value) {
        return None;
    }
    let start = from + find_sub(raw, value)?;
    Some((start, start + value.len()))
}

/// Parses `ENV NAME value` (the space form, not `NAME=value`) at the start of
/// the line at `i` and returns the `[start, end)` of the value.
pub(super) fn docker_env_value(b: &[u8], i: usize) -> Option<(usize, usize)> {
    let name_end = docker_env_name(b, i)?;
    let start = skip_spaces(b, name_end);
    let mut end = line_end_at(b, start);
    while end > start && matches!(b[end - 1], b'\r' | b' ' | b'\t') {
        end -= 1;
    }
    if end <= start
        || b[start] == b'='
        || is_mask(b[start..end].trim_ascii_by(|c| c == b'"' || c == b'\''))
    {
        return None;
    }
    Some((start, end))
}

/// The end of the sensitive NAME of `ENV NAME value`. The instruction starts
/// the line, after indentation or one diff marker that is directly followed by
/// ENV (`+ENV`; `- ENV is required` is prose), or after the prefix of a build
/// trace with ENV in capitals.
fn docker_env_name(b: &[u8], i: usize) -> Option<usize> {
    let (j, exact) = docker_keyword_start(b, i);
    if j + 4 > b.len() || (b[j + 3] != b' ' && b[j + 3] != b'\t') {
        return None;
    }
    let word = &b[j..j + 3];
    if word != b"ENV" && (exact || !word.eq_ignore_ascii_case(b"ENV")) {
        return None;
    }
    let name_start = skip_spaces(b, j + 3);
    let mut j = name_start;
    while j < b.len() && (is_identifier_byte(b[j]) || b[j] == b'.') {
        j += 1;
    }
    if j == name_start
        || j >= b.len()
        || (b[j] != b' ' && b[j] != b'\t')
        || !is_sensitive_name(&b[name_start..j])
    {
        return None;
    }
    Some(j)
}

/// Where the instruction word of the line at `i` starts, and whether it must
/// be written in capitals (after a trace prefix).
fn docker_keyword_start(b: &[u8], i: usize) -> (usize, bool) {
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        return (i + 1, false); // a diff marker: added or removed line
    }
    let j = skip_spaces(b, i);
    let (k, exact) = docker_trace_prefix(b, j);
    if k > j {
        return (k, exact);
    }
    (j, false)
}

/// The position after the prefix a build tool puts before an instruction: the
/// legacy builder's `Step 3/7 : `, BuildKit's ` > [build 3/7] ` and `#5 [3/7] `
/// stages, a `  3 | ` gutter or `>>> `. Returns `j` when there is none; `exact`
/// is true for the prefixes that prose can also start with, where only a
/// capital ENV counts. Every look-ahead is bounded by the prefix itself.
fn docker_trace_prefix(b: &[u8], j: usize) -> (usize, bool) {
    let rest = &b[j..];
    if rest.starts_with(b"Step ") {
        let k = skip_digits(b, j + "Step ".len());
        if k < b.len() && b[k] == b'/' {
            let k = skip_spaces(b, skip_digits(b, k + 1));
            if k < b.len() && b[k] == b':' {
                return (skip_spaces(b, k + 1), false);
            }
        }
    } else if rest.starts_with(b">>>") {
        return (skip_spaces(b, j + 3), true);
    } else if rest.starts_with(b"> [") {
        return (stage_prefix_end(b, j + 3, j), false);
    } else if rest.starts_with(b"#")
        && skip_digits(b, j + 1) > j + 1
        && b[skip_digits(b, j + 1)..].starts_with(b" [")
    {
        return (stage_prefix_end(b, skip_digits(b, j + 1) + 2, j), false);
    } else if j < b.len() && b[j].is_ascii_digit() {
        let k = skip_spaces(b, skip_digits(b, j));
        if k < b.len() && b[k] == b'|' {
            return (skip_spaces(b, k + 1), true);
        }
    }
    (j, false)
}

/// The position after the `]` that closes a stage text such as `[build 3/7]`
/// whose text starts at `from`, or `none` when there is no `]` near.
fn stage_prefix_end(b: &[u8], from: usize, none: usize) -> usize {
    let end = b.len().min(from + MAX_STAGE_PREFIX);
    if from <= end {
        if let Some(k) = b[from..end].iter().position(|&c| c == b']' || c == b'\n') {
            if b[from + k] == b']' {
                return skip_spaces(b, from + k + 1);
            }
        }
    }
    none
}

fn skip_digits(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    i
}

/// A property list pair `<key>API_TOKEN</key>` followed (on the same or the
/// next line) by `<string>value</string>` for a sensitive key; the `[start,
/// end)` of the value.
pub(super) fn plist_value(b: &[u8], i: usize) -> Option<(usize, usize)> {
    const OPEN: &[u8] = b"<key>";
    const CLOSING: &[u8] = b"</key>";
    if !b[i..].starts_with(OPEN) {
        return None;
    }
    let name_from = i + OPEN.len();
    let name_to = b.len().min(name_from + MAX_TAG_LENGTH);
    let name_len = find_sub(&b[name_from..name_to], CLOSING)?;
    if !is_sensitive_name(&b[name_from..name_from + name_len]) {
        return None;
    }
    let j = skip_blanks(b, name_from + name_len + CLOSING.len());
    const STRING_OPEN: &[u8] = b"<string>";
    const STRING_CLOSE: &[u8] = b"</string>";
    if !b[j..].starts_with(STRING_OPEN) {
        return None;
    }
    let start = j + STRING_OPEN.len();
    let n = b[start..].iter().position(|&c| c == b'<')?;
    if n == 0 || !b[start + n..].starts_with(STRING_CLOSE) {
        return None;
    }
    trimmed_value_span(b, start, start + n)
}

/// A tag with a key (or name) attribute and a value attribute, in any order,
/// quote style or case, over one or more lines: `<add key="ApiKey" value="abc" />`.
/// The key text is never masked; the value content is (`end > start`) when the
/// key is sensitive. Returns `(start, end, tag_end)`.
pub(super) fn xml_tag_value(b: &[u8], i: usize) -> Option<(usize, usize, usize)> {
    let limit = b.len().min(i + MAX_TAG_LENGTH);
    let mut j = i + 1;
    while j < limit && is_tag_name_byte(b[j]) {
        j += 1;
    }
    if j == i + 1 {
        return None;
    }
    let (key, value, tag_end) = tag_key_value(b, j, limit)?;
    let v = &b[value.0..value.1];
    if !is_sensitive_name(&b[key.0..key.1]) || trim_ws(v).is_empty() || is_mask(v) {
        return Some((value.0, value.0, tag_end));
    }
    Some((value.0, value.1, tag_end))
}

type Span = (usize, usize);

/// Reads the attributes from `j` to the end of the tag; the spans of the key
/// (or name) and of the value attribute, and the position after the tag.
fn tag_key_value(b: &[u8], mut j: usize, limit: usize) -> Option<(Span, Span, usize)> {
    let (mut key, mut value) = ((0, 0), (0, 0));
    let (mut have_key, mut have_value) = (false, false);
    loop {
        j = skip_blanks(b, j);
        if j >= limit {
            return None;
        }
        if b[j] == b'/' && j + 1 < b.len() && b[j + 1] == b'>' {
            j += 1;
        }
        if b[j] == b'>' {
            return (have_key && have_value).then_some((key, value, j + 1));
        }
        let (name, span, next) = tag_attribute(b, j, limit)?;
        if name.eq_ignore_ascii_case(b"key") || name.eq_ignore_ascii_case(b"name") {
            key = span;
            have_key = true;
        } else if name.eq_ignore_ascii_case(b"value") {
            value = span;
            have_value = true;
        }
        j = next;
    }
}

fn is_tag_name_byte(c: u8) -> bool {
    is_identifier_byte(c) || c == b':' || c == b'.'
}

/// Parses `name="value"` (either quote) at `j`: the name, the `[start, end)` of
/// the value and the position after it.
fn tag_attribute(b: &[u8], mut j: usize, limit: usize) -> Option<(&[u8], Span, usize)> {
    let name_start = j;
    while j < limit && is_tag_name_byte(b[j]) {
        j += 1;
    }
    let name = &b[name_start..j];
    if name.is_empty() {
        return None;
    }
    let name_end = j;
    j = skip_blanks(b, j);
    if j >= limit || b[j] != b'=' {
        return Some((&[], (0, 0), name_end)); // a bare attribute (required): skipped
    }
    j = skip_blanks(b, j + 1);
    if j >= limit || (b[j] != b'"' && b[j] != b'\'') {
        return None;
    }
    let n = b[j + 1..limit].iter().position(|&c| c == b[j])?;
    Some((name, (j + 1, j + 1 + n), j + n + 2))
}

/// Skips spaces, tabs and line breaks. In a diff every line starts with a
/// marker, so one `+` or `-` after a line break is skipped too.
pub(super) fn skip_blanks(b: &[u8], mut i: usize) -> usize {
    while i < b.len() {
        match b[i] {
            b' ' | b'\t' | b'\r' => i += 1,
            b'\n' => {
                i += 1;
                if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
                    i += 1;
                }
            }
            _ => return i,
        }
    }
    i
}
