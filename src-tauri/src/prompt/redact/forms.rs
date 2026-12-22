//! Private key blocks, URL userinfo, password flags, bare `Bearer` values and
//! escaped JSON. Partly a port of glabby's `redact_forms.go`. Each scanner makes one left-to-right pass; the work at a
//! position is bounded by the distance to the next candidate, or cached and
//! reused, so a hostile input (a megabyte of "://", "@" or "-----BEGIN") cannot
//! make it quadratic.

use super::*;

// -------------------------------------------------------------- private keys

/// `-----BEGIN [A-Z0-9 ]*PRIVATE KEY[A-Z ]*-----` (or `END`): the position
/// after the closing dashes of a marker line that starts at `at`.
fn private_key_marker(b: &[u8], at: usize, tag: &[u8]) -> Option<usize> {
    if !b[at..].starts_with(tag) {
        return None;
    }
    let label_start = at + tag.len();
    let label_end = label_start
        + b[label_start..]
            .iter()
            .take_while(|&&c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b' ')
            .count();
    if !b[label_end..].starts_with(b"-----") {
        return None;
    }
    let label = &b[label_start..label_end];
    // Everything after `PRIVATE KEY` must be `[A-Z ]`, so the phrase has to sit
    // after the last digit of the label: one search of that suffix, linear.
    let suffix_start = label
        .iter()
        .rposition(u8::is_ascii_digit)
        .map_or(0, |i| i + 1);
    let found = find_sub(&label[suffix_start..], b"PRIVATE KEY").is_some();
    found.then_some(label_end + 5)
}

/// The next BEGIN marker of a private key at or after `from`: `(start, end)`.
fn find_key_begin(b: &[u8], from: usize) -> Option<(usize, usize)> {
    let tag = b"-----BEGIN ";
    let mut i = from;
    while i + tag.len() <= b.len() {
        let offset = find_sub(&b[i..], tag)?;
        i += offset;
        if let Some(end) = private_key_marker(b, i, tag) {
            return Some((i, end));
        }
        i += 1;
    }
    None
}

/// The first END marker of a private key inside `b`: the position after it.
fn find_key_end(b: &[u8]) -> Option<usize> {
    let tag = b"-----END ";
    let mut i = 0;
    while i + tag.len() <= b.len() {
        let offset = find_sub(&b[i..], tag)?;
        i += offset;
        if let Some(end) = private_key_marker(b, i, tag) {
            return Some(end);
        }
        i += 1;
    }
    None
}

/// Masks every private key block from its BEGIN line through the matching END
/// line. A block that is cut off (a truncated diff or log, a missing END) is
/// masked through its last body line: base64 lines, armor headers
/// (`Comment: x`) and blank lines, each with an optional diff prefix.
pub(super) fn redact_private_keys(s: &str, total: &mut usize, marker: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut last = 0;
    let mut from = 0;
    while let Some((start, header_end)) = find_key_begin(b, from) {
        from = header_end;
        if start < last {
            continue; // inside a block that was already masked
        }
        let end = private_key_block_end(b, header_end);
        out.extend_from_slice(&b[last..start]);
        out.extend_from_slice(marker.as_bytes());
        last = end;
        from = from.max(end);
        *total += 1;
    }
    if last == 0 {
        return s.to_string();
    }
    out.extend_from_slice(&b[last..]);
    finish(out)
}

/// Where the block whose BEGIN marker ends at `pos` stops.
fn private_key_block_end(b: &[u8], pos: usize) -> usize {
    // The rest of the BEGIN line belongs to the block: a JSON string holds the
    // whole key on one line.
    let line_end = line_end_at(b, pos);
    if let Some(end) = find_key_end(&b[pos..line_end]) {
        return pos + end;
    }
    let mut end = line_end;
    while end < b.len() {
        let next = line_end_at(b, end + 1);
        let line = &b[(end + 1).min(b.len())..next];
        if let Some(e) = find_key_end(line) {
            return end + 1 + e;
        }
        if !is_key_body_line(line) {
            return end;
        }
        end = next;
    }
    b.len()
}

fn is_key_body_line(line: &[u8]) -> bool {
    let mut line = trim_ws(line);
    if matches!(line.first(), Some(b'+' | b'-')) {
        line = trim_ws(&line[1..]);
    }
    let line = unquote_key_line(line);
    if line.is_empty() {
        return true;
    }
    if let Some(i) = find_sub(line, b": ") {
        if i > 0 && is_header_name(&line[..i]) {
            return true;
        }
    }
    line.iter()
        .all(|&c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/' | b'='))
}

/// Strips the source-code dress of a key line: a Go string concatenation
/// (`"MIIE...\n" +`), a list element or a JSON string. Only characters around
/// the base64 go, so the check of the body stays strict.
fn unquote_key_line(line: &[u8]) -> &[u8] {
    let mut line = line;
    while let [rest @ .., c] = line {
        if !matches!(c, b' ' | b'\t' | b'+' | b',') {
            break;
        }
        line = rest;
    }
    if line.first().is_some_and(|&c| is_quote(c)) {
        line = &line[1..];
        if line.last().is_some_and(|&c| is_quote(c)) {
            line = &line[..line.len() - 1];
        } else if let Some(i) = line.iter().position(|&c| is_quote(c)) {
            line = &line[..i];
        }
    }
    let line = line.strip_suffix(br"\r\n").unwrap_or(line);
    let line = line.strip_suffix(br"\n").unwrap_or(line);
    trim_ws(line)
}

/// The armor and PEM header names that can follow a BEGIN line. Any other
/// `Word: text` line (`ERROR: Job failed`) is log text, not key material.
fn is_header_name(name: &[u8]) -> bool {
    [
        &b"Proc-Type"[..],
        b"DEK-Info",
        b"Comment",
        b"Version",
        b"Hash",
        b"Charset",
        b"MessageID",
    ]
    .iter()
    .any(|h| h.eq_ignore_ascii_case(name))
}

// ------------------------------------------------------------ URL userinfo

struct UserinfoScanner<'a> {
    b: &'a [u8],
    at: SearchCache,
    tok: SearchCache,
    /// Memoises, per "@", the last "@" of the authority after it, so many "://"
    /// that find the same far "@" scan its host once.
    extended: Option<(usize, usize)>,
}

/// Masks `user:password` (the user may be empty) in `scheme://user:password@host`
/// together with the `@`. The password may hold `/`, `?`, `#` and `@`: the end
/// of the userinfo is the last `@` of the authority, else the first `@` of the
/// same token when the text before it is `user:password` and not `host:port`.
pub(super) fn redact_url_userinfo(s: &str, total: &mut usize, marker: &str) -> String {
    let b = s.as_bytes();
    if find_sub(b, b"://").is_none() {
        return s.to_string();
    }
    let mut sc = UserinfoScanner {
        b,
        at: SearchCache::new(|r| r.iter().position(|&c| c == b'@')),
        tok: SearchCache::new(|r| {
            r.iter().position(|&c| {
                matches!(
                    c,
                    b' ' | b'\t' | b'\r' | b'\n' | b'"' | b'\'' | b'`' | b'<' | b'>'
                )
            })
        }),
        extended: None,
    };
    let mut out = Vec::new();
    let mut last = 0;
    let mut p = 0;
    while p < b.len() {
        let Some(k) = find_sub(&b[p..], b"://") else {
            break;
        };
        let start = p + k + 3;
        p = start;
        let Some(at_pos) = sc.userinfo_end(start) else {
            continue;
        };
        out.extend_from_slice(&b[last..start]);
        out.extend_from_slice(marker.as_bytes());
        last = at_pos + 1; // the marker stands for "user:password@"
        *total += 1;
        p = last;
    }
    if last == 0 {
        return s.to_string();
    }
    out.extend_from_slice(&b[last..]);
    finish(out)
}

impl UserinfoScanner<'_> {
    /// The `@` that ends the credentials starting at `start`.
    fn userinfo_end(&mut self, start: usize) -> Option<usize> {
        let b = self.b;
        if start >= b.len() || b[start] == b'[' {
            return None;
        }
        let auth_end = authority_end(b, start);
        let at_pos = match b[start..auth_end].iter().rposition(|&c| c == b'@') {
            Some(i) => start + i,
            None => {
                let at = self.at.next(b, auth_end)?;
                if self.tok.next(b, auth_end).is_some_and(|tok| at > tok) {
                    return None;
                }
                at
            }
        };
        let Some(colon) = b[start..at_pos].iter().position(|&c| c == b':') else {
            // `https://TOKEN@host`: the whole userinfo is the secret.
            let token = at_pos < auth_end
                && is_web_url(&b[..start])
                && is_token_userinfo(&b[start..at_pos]);
            return token.then_some(at_pos);
        };
        if colon == at_pos - start - 1
            || b[start..start + colon]
                .iter()
                .any(|c| matches!(c, b'/' | b'?' | b'#'))
        {
            return None;
        }
        if is_mask(&b[start + colon + 1..at_pos]) {
            return None;
        }
        // A password with "@" and "/" ends at the last "@" before the path:
        // user:ab/cd@ef@host/x.
        let at_pos = self.extend(at_pos);
        if auth_end < at_pos && start + colon < auth_end && is_port(&b[start + colon + 1..auth_end])
        {
            return None; // host:port/path@x, not user:password
        }
        Some(at_pos)
    }

    /// The last `@` of the authority that follows the `@` at `at_pos`, or
    /// `at_pos`. Memoised for the last `at_pos` asked.
    fn extend(&mut self, at_pos: usize) -> usize {
        if let Some((from, to)) = self.extended {
            if from == at_pos {
                return to;
            }
        }
        let end = authority_end(self.b, at_pos + 1);
        let to = self.b[(at_pos + 1).min(end)..end]
            .iter()
            .rposition(|&c| c == b'@')
            .map_or(at_pos, |i| at_pos + 1 + i);
        self.extended = Some((at_pos, to));
        to
    }
}

/// Whether the text before an authority ends in `http://` or `https://`. In
/// other schemes (`ssh://git@host`) a lone userinfo is a user name.
fn is_web_url(before: &[u8]) -> bool {
    [&b"http://"[..], b"https://"].iter().any(|s| {
        before.len() >= s.len() && before[before.len() - s.len()..].eq_ignore_ascii_case(s)
    })
}

/// A lone userinfo that is a token rather than a user or organisation name.
fn is_token_userinfo(v: &[u8]) -> bool {
    let random = v.len() >= 8 && v.iter().any(u8::is_ascii_digit);
    (random || v.len() >= 20) && v[0] != b'$' && !v.contains(&0) && !is_mask(v)
}

fn authority_end(b: &[u8], mut from: usize) -> usize {
    while from < b.len()
        && !matches!(
            b[from],
            b'/' | b'?' | b'#' | b' ' | b'\t' | b'\r' | b'\n' | b'"' | b'\'' | b'`' | b'<' | b'>'
        )
    {
        from += 1;
    }
    from.min(b.len())
}

fn is_port(v: &[u8]) -> bool {
    !v.is_empty() && v.iter().all(u8::is_ascii_digit)
}

// -------------------------------------------------------- password flags

/// Masks the password of `-u USER:PASS` and `--user USER:PASS` on the lines of
/// an HTTP command (curl, wget, httpie) and on the continuation lines of one,
/// and the value of `-p PASS` / `--password PASS` on a `login` line (docker,
/// podman, helm). Elsewhere `-u 1000:1000` is a docker user.
pub(super) fn redact_flag_passwords(s: &str, total: &mut usize, marker: &str) -> String {
    let b = s.as_bytes();
    if find_sub(b, b"-u").is_none() && find_sub(b, b"-p").is_none() {
        return s.to_string();
    }
    let mut out = Vec::new();
    let mut last = 0;
    let mut http_context = false;
    let mut pos = 0;
    while pos < b.len() {
        let end = line_end_at(b, pos);
        let line = &b[pos..end];
        http_context = has_http_command(line) || (http_context && continues_line(&b[..pos]));
        let mut spans = Vec::new();
        if http_context {
            spans.extend(user_flag_passwords(line));
        }
        if has_login_command(line) {
            spans.extend(login_passwords(line));
        }
        spans.sort_unstable();
        for (vs, ve) in spans {
            if pos + vs < last {
                continue; // overlaps a span already masked
            }
            out.extend_from_slice(&b[last..pos + vs]);
            out.extend_from_slice(marker.as_bytes());
            last = pos + ve;
            *total += 1;
        }
        pos = end + 1;
    }
    if last == 0 {
        return s.to_string();
    }
    out.extend_from_slice(&b[last..]);
    finish(out)
}

fn words(line: &[u8]) -> impl Iterator<Item = (usize, &[u8])> {
    let mut i = 0;
    std::iter::from_fn(move || {
        while i < line.len() && is_space(line[i]) {
            i += 1;
        }
        if i >= line.len() {
            return None;
        }
        let start = i;
        while i < line.len() && !is_space(line[i]) {
            i += 1;
        }
        Some((start, &line[start..i]))
    })
}

/// Whether a word of `line` is the command curl, wget or httpie (http, https),
/// not a URL or a path that merely contains the name.
fn has_http_command(line: &[u8]) -> bool {
    words(line).any(|(_, word)| {
        if find_sub(word, b"://").is_some() {
            return false;
        }
        let word = word.trim_ascii_by(|c| {
            matches!(
                c,
                b'+' | b'"' | b'\'' | b'`' | b'(' | b';' | b'|' | b'&' | b'$'
            )
        });
        let word = word
            .iter()
            .rposition(|&c| c == b'/')
            .map_or(word, |i| &word[i + 1..]);
        matches!(word, b"curl" | b"wget" | b"http" | b"https")
    })
}

/// Whether the text before a line ends in a backslash continuation.
fn continues_line(before: &[u8]) -> bool {
    let before = before.strip_suffix(b"\n").unwrap_or(before);
    let before = before.strip_suffix(b"\r").unwrap_or(before);
    before.ends_with(b"\\")
}

/// The `[start, end)` of the password in each `-u`/`--user` flag of `line`.
fn user_flag_passwords(line: &[u8]) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut i = 0;
    while i < line.len() {
        if line[i] != b'-' || (i > 0 && line[i - 1] != b' ' && line[i - 1] != b'\t') {
            i += 1;
            continue;
        }
        let Some((value_start, value_end)) = flag_value(line, i) else {
            i += 1;
            continue;
        };
        i = value_end + 1;
        let value = &line[value_start..value_end];
        let Some(colon) = value.iter().position(|&c| c == b':') else {
            continue;
        };
        if value_start + colon + 1 >= value_end {
            continue;
        }
        let (user, pass) = (&value[..colon], &value[colon + 1..]);
        let numeric = |v: &[u8]| !v.is_empty() && v.iter().all(u8::is_ascii_digit);
        if is_mask(pass) || (numeric(user) && numeric(pass)) {
            continue; // already masked, or a numeric uid:gid
        }
        spans.push((value_start + colon + 1, value_end));
    }
    spans
}

/// Parses `-u VALUE`, `-uVALUE`, `--user VALUE` or `--user=VALUE` at the dash
/// at `i`; returns the `[start, end)` of VALUE without its quotes.
fn flag_value(line: &[u8], i: usize) -> Option<(usize, usize)> {
    let mut j = i + 1;
    let mut glued = false;
    if line[j..].starts_with(b"-user") {
        j += "-user".len();
    } else if line[j..].starts_with(b"u") {
        j += 1;
        glued = j < line.len() && line[j] != b' ' && line[j] != b'\t' && line[j] != b'=';
    } else {
        return None;
    }
    if j >= line.len() || (!glued && line[j] != b' ' && line[j] != b'\t' && line[j] != b'=') {
        return None;
    }
    let mut start = j;
    if !glued {
        start = skip_spaces(line, j + 1);
    }
    if start >= line.len() {
        return None;
    }
    let mut quote = None;
    if is_quote(line[start]) {
        quote = Some(line[start]);
        start += 1;
    }
    let stop = |c: u8| match quote {
        Some(q) => c == q,
        None => c == b' ' || c == b'\t' || c == b'\r',
    };
    let end = start
        + line[start..]
            .iter()
            .position(|&c| stop(c))
            .unwrap_or(line.len() - start);
    if glued && line[start..end].iter().any(|&c| c == b'=' || c == b'/') {
        return None; // -url=http://a:b is not a credential
    }
    Some((start, end))
}

/// Whether a word of `line` is `login` (`docker login`, `helm registry login`).
fn has_login_command(line: &[u8]) -> bool {
    words(line).any(|(_, w)| w == b"login")
}

/// The `[start, end)` of the value of `-p VALUE` and `--password VALUE`.
fn login_passwords(line: &[u8]) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut iter = words(line).peekable();
    while let Some((_, word)) = iter.next() {
        if word != b"-p" && word != b"--password" {
            continue;
        }
        let Some(&(start, value)) = iter.peek() else {
            break;
        };
        if value.first() == Some(&b'-') {
            continue;
        }
        let (mut s, mut e) = (start, start + value.len());
        if value.len() >= 2 && is_quote(value[0]) && value[value.len() - 1] == value[0] {
            s += 1;
            e -= 1;
        }
        if e > s && !is_mask(&line[s..e]) {
            spans.push((s, e));
        }
    }
    spans
}

// ------------------------------------------------------------ bare Bearer

/// Masks the value after the word `Bearer`, any case, when it has the look of a
/// token; `Bearer token missing` is prose.
pub(super) fn redact_bearer(s: &str, total: &mut usize, marker: &str) -> String {
    replace_matches(s, find_bearer, total, marker)
}

fn find_bearer(b: &[u8], from: usize) -> Option<(usize, usize)> {
    let mut i = from;
    while i + 7 < b.len() {
        if !starts_with_ci(&b[i..], b"bearer") || !boundary_before(b, i) || !is_blank(b[i + 6]) {
            i += 1;
            continue;
        }
        let mut start = skip_spaces(b, i + 6);
        // A quoted value, also inside a string (`Bearer \"x\"`). The quotes stay.
        let quote = start + backslashes(b, start);
        // `"Bearer "+token` closes a string: nothing is quoted.
        if b.get(quote).is_some_and(|&c| is_quote(c))
            && !matches!(b.get(quote + 1), Some(b'+' | b'.'))
        {
            start = quote + 1;
        }
        let len = b[start..]
            .iter()
            .take_while(|&&c| is_encoded_byte(c) || matches!(c, b'.' | b'~'))
            .count();
        let mut value = &b[start..start + len];
        while let [rest @ .., b'.'] = value {
            value = rest;
        }
        if looks_like_token(value) {
            return Some((start, start + value.len()));
        }
        i = start.max(i + 1);
    }
    None
}

fn looks_like_token(v: &[u8]) -> bool {
    let mixed =
        v.iter().any(u8::is_ascii_lowercase) && v.iter().skip(1).any(u8::is_ascii_uppercase);
    v.len() >= 32 || (v.len() >= 8 && (mixed || v.iter().any(u8::is_ascii_digit)))
}

// ------------------------------------------------------------ escaped JSON

/// Masks `\"token\":\"value\"`, JSON held in a string, at any depth of escaping.
pub(super) fn redact_escaped_json(s: &str, total: &mut usize, marker: &str) -> String {
    replace_matches(s, find_escaped_value, total, marker)
}

fn backslashes(b: &[u8], from: usize) -> usize {
    b[from.min(b.len())..]
        .iter()
        .take_while(|&&c| c == b'\\')
        .count()
}

/// The position after a quote escaped with exactly `depth` backslashes at `i`.
fn escaped_quote(b: &[u8], i: usize, depth: usize) -> Option<usize> {
    (backslashes(b, i) == depth && b.get(i + depth) == Some(&b'"')).then_some(i + depth + 1)
}

fn find_escaped_value(b: &[u8], from: usize) -> Option<(usize, usize)> {
    let mut i = from;
    while i < b.len() {
        let depth = backslashes(b, i);
        if depth == 0 {
            i += 1;
            continue;
        }
        let run_end = i + depth;
        if let Some(span) = escaped_pair_value(b, i, depth) {
            return Some(span);
        }
        i = run_end;
    }
    None
}

/// The value of the pair whose name starts with the escaped quote at `i`.
fn escaped_pair_value(b: &[u8], i: usize, depth: usize) -> Option<(usize, usize)> {
    let name_start = escaped_quote(b, i, depth)?;
    let mut name_end = name_start;
    while name_end < b.len() && (is_identifier_byte(b[name_end]) || b[name_end] == b'.') {
        name_end += 1;
    }
    let colon = skip_spaces(b, escaped_quote(b, name_end, depth)?);
    if b.get(colon) != Some(&b':') || !is_sensitive_name(&b[name_start..name_end]) {
        return None;
    }
    let start = escaped_quote(b, skip_spaces(b, colon + 1), depth)?;
    // A quote inside the value carries more backslashes than the closing one.
    let mut run = 0;
    let mut end = start;
    while end < b.len() && b[end] != b'\n' {
        if b[end] == b'"' && run % (2 * (depth + 1)) == depth {
            end -= depth;
            break;
        }
        run = if b[end] == b'\\' { run + 1 } else { 0 };
        end += 1;
    }
    let value = &b[start..end];
    (!value.is_empty() && !is_mask(value) && value != [0]).then_some((start, end))
}

// -------------------------------------------------------------- spaced flags

/// Words that follow a flag name in help text and messages, not as its value.
const PROSE: [&str; 35] = [
    "found",
    "name",
    "string",
    "a",
    "an",
    "and",
    "are",
    "argument",
    "basic",
    "be",
    "bearer",
    "deprecated",
    "flag",
    "for",
    "from",
    "if",
    "in",
    "instead",
    "is",
    "missing",
    "must",
    "none",
    "not",
    "of",
    "on",
    "option",
    "or",
    "parameter",
    "required",
    "should",
    "the",
    "to",
    "value",
    "was",
    "with",
];
/// A flag holding one of these words names a setting, not a credential.
const NOT_SECRET_FLAGS: [&str; 8] = [
    "no",
    "sort",
    "cache",
    "partition",
    "primary",
    "foreign",
    "public",
    "idempotency",
];
const SHORT_FLAGS: [&[u8]; 6] = [
    b"-token",
    b"-password",
    b"-passwd",
    b"-secret",
    b"-apikey",
    b"-api-key",
];
const FILE_ENDINGS: [&str; 11] = [
    ".pem", ".crt", ".cer", ".key", ".p12", ".pfx", ".jks", ".json", ".yaml", ".yml", ".txt",
];

/// What the command seen so far on a line makes of the next words.
#[derive(Default)]
struct Command {
    /// A sensitive flag waits for its value.
    flag: bool,
    /// The flag is `--key`, which also takes a column number (`sort`).
    key: bool,
    mysql: bool,
    sshpass: bool,
    redis: bool,
    /// Open `$(` substitutions among redis-cli's arguments.
    depth: usize,
}

/// Masks the value of `--token V` and the like, of `mysql -pV`, of
/// `sshpass -p V` and of `redis-cli -a V`. One pass over the words; a `\` at a
/// line end joins lines.
pub(super) fn redact_spaced_flags(s: &str, total: &mut usize, marker: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut last = 0;
    let mut command = Command::default();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\n' {
            command = Command::default();
            i += 1;
        } else if is_space(b[i]) {
            i += 1;
        } else if b[i] == b'\\' && matches!(b.get(i + 1), Some(b'\n' | b'\r')) {
            i += 2;
            if b[i - 1] == b'\r' && b.get(i) == Some(&b'\n') {
                i += 1;
            }
        } else {
            let mut end = i;
            while end < b.len() && !is_space(b[end]) {
                end += 1;
                // `["--token","value"]` holds two words without a space.
                if b[end - 1] == b',' && b.get(end).is_some_and(|&c| is_quote(c)) {
                    break;
                }
            }
            if let Some((start, stop, next)) = command.read(b, i, end, marker) {
                out.extend_from_slice(&b[last..start]);
                out.extend_from_slice(marker.as_bytes());
                last = stop;
                *total += 1;
                end = next;
            }
            i = end;
        }
    }
    if last == 0 {
        return s.to_string();
    }
    out.extend_from_slice(&b[last..]);
    finish(out)
}

impl Command {
    /// Reads the word `b[i..end]`. For a secret returns its `[start, end)` and
    /// where to read on.
    fn read(
        &mut self,
        b: &[u8],
        i: usize,
        end: usize,
        marker: &str,
    ) -> Option<(usize, usize, usize)> {
        // A `$(…)` among the arguments of redis-cli is part of its command.
        if self.redis {
            let word = &b[i..end];
            for (n, &c) in word.iter().enumerate() {
                if c == b'(' && (self.depth > 0 || n > 0 && word[n - 1] == b'$') {
                    self.depth += 1;
                } else if c == b')' {
                    self.depth = self.depth.saturating_sub(1);
                }
            }
        }
        let secret = self.read_word(b, i, end, marker);
        if self.depth == 0 {
            // A value in quotes may reach past the word.
            let read_to = secret.map_or(end, |(_, _, next)| next);
            let word = &b[i..end.max(read_to)];
            if ends_command(word) {
                // `-a pw;redis-cli`: the next command starts in the same word.
                self.redis = is_redis_client(program_name(word));
            } else if secret.is_some() && matches!(b[read_to - 1], b';' | b'|' | b'&') {
                self.redis = false;
            }
        }
        secret
    }

    fn read_word(
        &mut self,
        b: &[u8],
        i: usize,
        end: usize,
        marker: &str,
    ) -> Option<(usize, usize, usize)> {
        let word = &b[i..end];
        if self.flag {
            self.flag = false;
            let column = self.key
                && word
                    .iter()
                    .all(|&c| c.is_ascii_digit() || matches!(c, b',' | b'.'));
            if word[0] != b'-' && !column {
                return secret_value(b, i, end, marker);
            }
        }
        if self.sshpass && word.starts_with(b"-p") {
            self.sshpass = false;
            if word.len() > 2 {
                return secret_value(b, i + 2, end, marker);
            }
            self.flag = true;
            return None;
        }
        // `-password` after `-driver mysql` is a flag of another program, not `-p`
        // with a value.
        if self.mysql
            && word.len() > 2
            && word.starts_with(b"-p")
            && !is_port_option(word)
            && !is_secret_flag(word)
        {
            return secret_value(b, i + 2, end, marker);
        }
        let flag = unwrapped(word);
        if self.redis && self.depth == 0 {
            if flag == b"-a" {
                self.flag = true;
                self.key = false;
                return None;
            }
            if word.len() > 2 && word.starts_with(b"-a") {
                return secret_value(b, i + 2, end, marker);
            }
            if let Some(secret) = quoted_glued_password(b, i, end, marker) {
                return Some(secret);
            }
        }
        if is_secret_flag(flag) {
            // `` `--token` `` and `(--token)` name the flag; no value follows.
            let mentioned =
                matches!(word[0], b'`' | b'(') && matches!(word[word.len() - 1], b'`' | b')');
            self.flag = !mentioned;
            self.key = flag == b"--key";
            return None;
        }
        let program = program_name(word);
        if is_redis_client(program) {
            self.redis = true;
            self.depth = 0;
        }
        match program {
            b"mysql" | b"mysqldump" | b"mysqladmin" | b"mysqlimport" | b"mariadb"
            | b"mariadb-dump" => self.mysql = true,
            b"sshpass" => self.sshpass = true,
            b"ssh" | b"scp" | b"sftp" | b"rsync" => self.sshpass = false,
            _ => {}
        }
        if matches!(word, b"|" | b"||" | b"&&" | b";") {
            // Inside a substitution the outer redis-cli command goes on.
            *self = Command {
                redis: self.redis && self.depth > 0,
                depth: self.depth,
                ..Command::default()
            };
        }
        None
    }
}

/// The program a word names, without its path, the quotes and brackets around it
/// or what precedes a separator (`1;/usr/bin/redis-cli`).
fn program_name(word: &[u8]) -> &[u8] {
    let name = unwrapped(word);
    name.rsplit(|c| b"/(\"'`;|&".contains(c))
        .next()
        .unwrap_or(name)
}

/// `redis-cli` and its forks, also as `cmd=redis-cli`, `redis-cli.exe` or after
/// a Windows path.
fn is_redis_client(program: &[u8]) -> bool {
    let name = program
        .rsplit(|&c| c == b'=' || c == b'\\')
        .next()
        .unwrap_or(program);
    let name = name.strip_suffix(b".exe").unwrap_or(name);
    matches!(name, b"redis-cli" | b"valkey-cli" | b"keydb-cli")
}

/// `"-aVALUE"` and `'-aVALUE'`: the value alone, so that the quotes stay.
fn quoted_glued_password(
    b: &[u8],
    i: usize,
    end: usize,
    marker: &str,
) -> Option<(usize, usize, usize)> {
    let quote = b[i];
    if !is_quote(quote) || end - i < 4 || !b[i + 1..].starts_with(b"-a") {
        return None;
    }
    let start = i + 3;
    // The closing quote, else the end of the word.
    let stop = b[start..]
        .iter()
        .position(|&c| c == quote || c == b'\n')
        .map(|p| start + p)
        .filter(|&p| b[p] == quote)
        .unwrap_or(end);
    (!is_harmless_value(&b[start..stop], marker)).then_some((start, stop, stop))
}

/// Whether the word holds a shell separator (`;`, `|`, `&&`, `&`) outside
/// quotes, so that the command before it ends; `2>&1` is a redirection.
fn ends_command(word: &[u8]) -> bool {
    if word == b"&" {
        return true;
    }
    // A quote without a partner in the word is an ordinary byte; one failed
    // search per kind keeps this linear.
    let mut unpaired = [false; 2];
    let mut i = 0;
    while i < word.len() {
        match word[i] {
            quote @ (b'"' | b'\'') => {
                let kind = usize::from(quote == b'"');
                if !unpaired[kind] {
                    match word[i + 1..].iter().position(|&c| c == quote) {
                        Some(p) => i += p + 1,
                        None => unpaired[kind] = true,
                    }
                }
            }
            b';' | b'|' => return true,
            b'&' if word.get(i + 1) == Some(&b'&') => return true,
            _ => {}
        }
        i += 1;
    }
    false
}

/// A word without the quotes, brackets and commas around it.
fn unwrapped(word: &[u8]) -> &[u8] {
    let wrapping = |c: &u8| is_quote(*c) || b"()[]{},".contains(c);
    let start = word.iter().position(|c| !wrapping(c)).unwrap_or(word.len());
    let end = word
        .iter()
        .rposition(|c| !wrapping(c))
        .map_or(start, |p| p + 1);
    &word[start..end]
}

/// `-port` and `-p3306:3306` are ports, not a glued mysql password.
fn is_port_option(word: &[u8]) -> bool {
    let mapping = |v: &[u8]| v.contains(&b':') && v.split(|&c| c == b':').all(is_port);
    word == b"-port" || mapping(&word[2..])
}

/// `--api-key`, `--client-secret`, `-token`: the last word of the name is what
/// the flag takes, so `--token-file` and `--password-stdin` are not secrets.
fn is_secret_flag(word: &[u8]) -> bool {
    let Some(name) = word.strip_prefix(b"--") else {
        return SHORT_FLAGS.iter().any(|f| word.eq_ignore_ascii_case(f));
    };
    if name.is_empty() || !name.iter().all(|&c| is_identifier_byte(c)) {
        return false;
    }
    let words = name_words(name);
    words.last().is_some_and(|w| is_sensitive_variable(w))
        && !words.iter().any(|w| {
            NOT_SECRET_FLAGS
                .iter()
                .any(|n| w.eq_ignore_ascii_case(n.as_bytes()))
        })
}

/// The secret in the value that starts at `start`, whose word ends at `end`.
fn secret_value(b: &[u8], start: usize, end: usize, marker: &str) -> Option<(usize, usize, usize)> {
    let (start, stop, next) = if is_quote(b[start]) {
        // The closing quote, else the end of the line: one search, so that many
        // quotes on a long line stay linear.
        let mut stop = b[start + 1..]
            .iter()
            .position(|&c| c == b[start] || c == b'\n')
            .map_or(b.len(), |p| start + 1 + p);
        let closed = b.get(stop) == Some(&b[start]);
        if !closed && b[stop - 1] == b'\r' {
            stop -= 1;
        }
        (start + 1, stop, stop + usize::from(closed))
    } else {
        let mut stop = end;
        while stop > start && (is_quote(b[stop - 1]) || b")]};,".contains(&b[stop - 1])) {
            stop -= 1;
        }
        (start, stop, end)
    };
    let value = &b[start..stop];
    (!is_harmless_value(value, marker)).then_some((start, stop, next))
}

/// A placeholder, a variable reference, a file or a word of prose.
fn is_harmless_value(v: &[u8], marker: &str) -> bool {
    let Some(&first) = v.first() else {
        return true;
    };
    let reference = v.starts_with(b"${")
        || v.starts_with(b"$(")
        || (first == b'$' || first == b'%')
            && v[1..]
                .iter()
                .all(|&c| c.is_ascii_uppercase() || c.is_ascii_digit() || matches!(c, b'_' | b'%'));
    let metavariable = v
        .iter()
        .all(|&c| c.is_ascii_uppercase() || matches!(c, b'_' | b']' | b')'));
    let path = v.starts_with(b"./")
        || v.starts_with(b"../")
        || v.starts_with(b"~/")
        || (first == b'/' && v[1..].contains(&b'/'));
    let lower = v.to_ascii_lowercase();
    reference
        || metavariable
        || path
        || matches!(
            first,
            b'<' | b'>' | b'|' | b'&' | b';' | b'\\' | b'(' | b'[' | b'-'
        )
        // `docker build --secret id=npmrc,src=.npmrc` names a file.
        || v.starts_with(b"id=")
        || v == marker.as_bytes()
        || is_mask(v)
        || v.iter().all(|&c| c == b'*')
        || PROSE.iter().any(|w| w.as_bytes() == lower)
        || FILE_ENDINGS.iter().any(|e| lower.ends_with(e.as_bytes()))
}
