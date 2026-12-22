//! Masks credentials in untrusted CI text. A port of glabby's redaction rules,
//! written without a regular-expression crate: every rule is a small scanner
//! over bytes, linear in the input.
//!
//! Rules, in order: private key blocks, `Authorization:` / `Private-Token:`
//! headers, bare `Bearer` values, sensitive variable assignments, escaped JSON
//! and SAS signatures, GitLab, GitHub and vendor tokens, credentials in URLs,
//! password flags and long encoded runs (not a commit SHA, a path, an image
//! digest or a Kubernetes object name).

mod forms;
mod markup;
mod variables;

pub const MARKER: &str = "[masked]";
/// Stands for the marker while text is redacted and counted. Cleaning strips
/// NUL, so a NUL in cleaned text is always a replacement made here, and a
/// literal "[masked]" in a log is not counted.
pub const SENTINEL: char = '\0';

/// Window in which a call's closing parenthesis is searched, so a long line
/// stays linear.
const MAX_CALL_LOOK_AHEAD: usize = 256;

/// Replaces credential patterns with `[masked]`; returns the new text and the
/// number of replacements.
#[cfg(test)]
pub fn redact(s: &str) -> (String, usize) {
    redact_with(s, MARKER)
}

/// Redacts `s` and counts the markers that are left in the result.
pub fn redact_sentinel(s: &str) -> String {
    redact_with(s, "\0").0
}

pub fn redact_with(s: &str, marker: &str) -> (String, usize) {
    let mut total = 0;
    // Private keys first: a variable rule would otherwise eat `-----BEGIN` of
    // `SSH_PRIVATE_KEY=-----BEGIN ...` and the block would never be found.
    let s = forms::redact_private_keys(s, &mut total, marker);
    let s = replace_matches(&s, find_header, &mut total, marker);
    // Before the variables, or `TOKEN=Bearer x` would lose only the word Bearer.
    let s = forms::redact_bearer(&s, &mut total, marker);
    let s = variables::redact_sensitive_variables(&s, &mut total, marker);
    let s = forms::redact_escaped_json(&s, &mut total, marker);
    let s = replace_matches(&s, find_sas_signature, &mut total, marker);
    let s = replace_matches(&s, find_token, &mut total, marker);
    let s = replace_matches(&s, find_vendor_token, &mut total, marker);
    let s = replace_matches(&s, find_key_block, &mut total, marker);
    let s = forms::redact_url_userinfo(&s, &mut total, marker);
    let s = forms::redact_flag_passwords(&s, &mut total, marker);
    let s = forms::redact_spaced_flags(&s, &mut total, marker);
    let s = replace_url_credentials(&s, &mut total, marker);
    let s = redact_encoded_runs(&s, &mut total, marker);
    (s, total)
}

type Finder = fn(&[u8], usize) -> Option<(usize, usize)>;

fn finish(out: Vec<u8>) -> String {
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

fn replace_matches(s: &str, find: Finder, total: &mut usize, marker: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut last = 0;
    let mut from = 0;
    while let Some((start, end)) = find(b, from) {
        out.extend_from_slice(&b[last..start]);
        out.extend_from_slice(marker.as_bytes());
        last = end;
        from = end;
        *total += 1;
    }
    if last == 0 {
        return s.to_string();
    }
    out.extend_from_slice(&b[last..]);
    finish(out)
}

fn is_word_byte(b: u8) -> bool {
    b == b'_' || b.is_ascii_alphanumeric()
}

fn boundary_before(b: &[u8], i: usize) -> bool {
    i == 0 || !is_word_byte(b[i - 1])
}

fn starts_with_ci(b: &[u8], prefix: &[u8]) -> bool {
    b.len() >= prefix.len() && b[..prefix.len()].eq_ignore_ascii_case(prefix)
}

/// What Go's `\s` matches.
fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | 0x0c | b'\r')
}

fn skip_space_class(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && is_space(b[i]) {
        i += 1;
    }
    i
}

// ---------------------------------------------------------------- headers

/// `\b(?:authorization|private-token)\s*:\s*[^\r\n]*`, case-insensitive.
fn find_header(b: &[u8], from: usize) -> Option<(usize, usize)> {
    for i in from..b.len() {
        if !matches!(b[i] | 0x20, b'a' | b'p') || !boundary_before(b, i) {
            continue;
        }
        if !(starts_with_ci(&b[i..], b"authorization") || starts_with_ci(&b[i..], b"private-token"))
        {
            continue;
        }
        let j = skip_space_class(b, i + 13);
        if j < b.len() && b[j] == b':' {
            let mut k = skip_space_class(b, j + 1);
            while k < b.len() && b[k] != b'\r' && b[k] != b'\n' {
                k += 1;
            }
            return Some((i, k));
        }
    }
    None
}

// ----------------------------------------------------------------- tokens

const TOKEN_PREFIXES: [(&[u8], bool); 18] = [
    (b"glpat-", true),
    (b"glft-", true),
    (b"glcbt-", true),
    (b"glimt-", true),
    (b"glsoat-", true),
    (b"glffct-", true),
    (b"glagent-", true),
    (b"gr1348941", true),
    (b"gloas-", true),
    (b"glrt-", true),
    (b"gldt-", true),
    (b"glptt-", true),
    (b"ghp_", false),
    (b"gho_", false),
    (b"ghu_", false),
    (b"ghs_", false),
    (b"ghr_", false),
    (b"github_pat_", false),
];

/// GitLab tokens (`glpat-`, `gloas-`, `glrt-`, `gldt-`, `glptt-`, `glft-`,
/// `glcbt-`, `glimt-`, `glsoat-`, `glffct-`, `glagent-`, runner `GR1348941`)
/// followed by `[A-Za-z0-9_-]+`, and GitHub
/// tokens (`ghp_`, `gho_`, `ghu_`, `ghs_`, `ghr_`, `github_pat_`) followed by
/// `[A-Za-z0-9_]+`, case-insensitive.
fn find_token(b: &[u8], from: usize) -> Option<(usize, usize)> {
    for i in from..b.len() {
        if b[i] | 0x20 != b'g' || !boundary_before(b, i) {
            continue;
        }
        for (prefix, allow_dash) in TOKEN_PREFIXES {
            if !starts_with_ci(&b[i..], prefix) {
                continue;
            }
            let mut end = i + prefix.len();
            while end < b.len() && (is_word_byte(b[end]) || (allow_dash && b[end] == b'-')) {
                end += 1;
            }
            if end > i + prefix.len() {
                return Some((i, end));
            }
        }
    }
    None
}

/// Vendor tokens too short or too plain for the encoded-run rule: prefix, the
/// least and most characters after it, and the other bytes that belong to them
/// besides letters and digits.
const VENDOR_TOKENS: [(&[u8], usize, usize, &[u8]); 9] = [
    (b"AIza", 35, 35, b"_-"),
    (b"dckr_pat_", 20, usize::MAX, b"_-"),
    (b"sk_live_", 16, usize::MAX, b""),
    (b"rk_live_", 16, usize::MAX, b""),
    (b"sk_test_", 16, usize::MAX, b""),
    (b"rk_test_", 16, usize::MAX, b""),
    // A webhook signing secret may be base64.
    (b"whsec_", 16, usize::MAX, b"+/="),
    (b"hvs.", 20, usize::MAX, b"_-"),
    (b"hf_", 30, usize::MAX, b""),
];

fn find_vendor_token(b: &[u8], from: usize) -> Option<(usize, usize)> {
    for i in from..b.len() {
        if !matches!(b[i], b'A' | b'd' | b's' | b'r' | b'h' | b'w') || !boundary_before(b, i) {
            continue;
        }
        for (prefix, min, max, extra) in VENDOR_TOKENS {
            if !b[i..].starts_with(prefix) {
                continue;
            }
            let body = i + prefix.len();
            let len = b[body..]
                .iter()
                // Bounded, or `AIza-AIza-...` would rescan the run at each one.
                .take(max.saturating_add(1))
                .take_while(|&&c| c.is_ascii_alphanumeric() || extra.contains(&c))
                .count();
            if (min..=max).contains(&len) {
                // `sk_test_<key>_<more>`: no tail stays in clear.
                let mut end = body + len;
                while end < b.len() && is_encoded_byte(b[end]) {
                    end += 1;
                }
                return Some((i, end));
            }
        }
    }
    None
}

/// Shorter than this, a `sig=` value is a word (`sig=TERM`), not a signature.
const MIN_SIGNATURE: usize = 16;

/// The value of a `sig=` query parameter (an Azure SAS URL), percent escapes
/// included.
fn find_sas_signature(b: &[u8], from: usize) -> Option<(usize, usize)> {
    for i in from.max(1)..b.len() {
        if b[i] != b's'
            || !b[i..].starts_with(b"sig=")
            || !(matches!(b[i - 1], b'?' | b'&' | b';') || follows_escaped_ampersand(b, i))
        {
            continue;
        }
        let start = i + 4;
        let len = b[start..]
            .iter()
            .take_while(|&&c| is_encoded_byte(c) || c == b'%')
            .count();
        if len >= MIN_SIGNATURE {
            return Some((start, start + len));
        }
    }
    None
}

/// `&` as JSON writes it inside a string: `\u0026`.
fn is_escaped_ampersand(s: &[u8]) -> bool {
    matches!(s, [b'\\', b'u', b'0', b'0', b'2', b'6', ..])
}

fn follows_escaped_ampersand(b: &[u8], i: usize) -> bool {
    i >= 6 && is_escaped_ampersand(&b[i - 6..])
}

// ------------------------------------------------------------ private keys

/// Position after `-----` of a `-----<tag> [^-]*KEY-----` line that starts at `at`.
fn key_marker_end(b: &[u8], at: usize, tag: &[u8]) -> Option<usize> {
    if !b[at..].starts_with(tag) {
        return None;
    }
    let label_start = at + tag.len();
    let label_end = b[label_start..]
        .iter()
        .position(|&c| c == b'-')
        .map_or(b.len(), |p| label_start + p);
    if !b[label_start..label_end].ends_with(b"KEY") || !b[label_end..].starts_with(b"-----") {
        return None;
    }
    Some(label_end + 5)
}

/// Any `-----BEGIN ... KEY-----` to `-----END ... KEY-----` block (a public
/// key or a certificate-bound key). Private keys, with their cut-off blocks,
/// are handled first by `forms::redact_private_keys`; this one needs an END.
fn find_key_block(b: &[u8], from: usize) -> Option<(usize, usize)> {
    let begin = b"-----BEGIN ";
    let end_tag = b"-----END ";
    let mut i = from;
    while i + begin.len() <= b.len() {
        if let Some(body) = key_marker_end(b, i, begin) {
            let mut j = body;
            while j + end_tag.len() <= b.len() {
                if let Some(end) = key_marker_end(b, j, end_tag) {
                    return Some((i, end));
                }
                j += 1;
            }
            // No END: not a block. A later BEGIN has the same text to search.
            return None;
        }
        i += 1;
    }
    None
}

// --------------------------------------------------------- URL credentials

fn is_scheme_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'+' | b'.' | b'-')
}

fn is_user_byte(c: u8) -> bool {
    !matches!(c, b':' | b'/' | b'@') && !is_space(c)
}

struct UrlMatch {
    start: usize,
    scheme_end: usize,
    host_start: usize,
    end: usize,
}

/// `([a-z][a-z0-9+.-]*://)?[^:/@\s]+:[^/@\s]+@([^/\s?#]+)`, case-insensitive.
/// A match can start only at the start of a user run or of a scheme, which
/// keeps the scan linear. `stop` caches where the password scan ends.
fn find_url_credential(b: &[u8], from: usize) -> Option<UrlMatch> {
    let mut stop: Option<(usize, usize)> = None;
    let mut try_userinfo = |u: usize| -> Option<(usize, usize)> {
        let mut j = u;
        while j < b.len() && is_user_byte(b[j]) {
            j += 1;
        }
        if j == u || j >= b.len() || b[j] != b':' {
            return None;
        }
        let p = j + 1;
        let term = match stop {
            Some((s, t)) if p >= s && p <= t => t,
            _ => {
                let mut k = p;
                while k < b.len() && !matches!(b[k], b'/' | b'@') && !is_space(b[k]) {
                    k += 1;
                }
                stop = Some((p, k));
                k
            }
        };
        if term == p || term >= b.len() || b[term] != b'@' {
            return None;
        }
        let h = term + 1;
        let mut e = h;
        while e < b.len() && !matches!(b[e], b'/' | b'?' | b'#') && !is_space(b[e]) {
            e += 1;
        }
        (e > h).then_some((h, e))
    };
    for i in from..b.len() {
        let run_start = is_user_byte(b[i]) && (i == from || !is_user_byte(b[i - 1]));
        let scheme_start = b[i].is_ascii_alphabetic() && (i == from || !is_scheme_byte(b[i - 1]));
        if scheme_start {
            let mut k = i + 1;
            while k < b.len() && is_scheme_byte(b[k]) {
                k += 1;
            }
            if b[k..].starts_with(b"://") {
                if let Some((h, e)) = try_userinfo(k + 3) {
                    return Some(UrlMatch {
                        start: i,
                        scheme_end: k + 3,
                        host_start: h,
                        end: e,
                    });
                }
            }
        }
        if run_start {
            if let Some((h, e)) = try_userinfo(i) {
                return Some(UrlMatch {
                    start: i,
                    scheme_end: i,
                    host_start: h,
                    end: e,
                });
            }
        }
    }
    None
}

/// Masks the userinfo, keeps the scheme and the host.
fn replace_url_credentials(s: &str, total: &mut usize, marker: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut last = 0;
    let mut from = 0;
    while let Some(m) = find_url_credential(b, from) {
        from = m.end;
        // `name:tag@sha256:<hex>` is an image reference, not credentials.
        if m.scheme_end == m.start && is_image_reference(b, m.start, m.host_start, m.end) {
            continue;
        }
        // Already masked: the text stays as it is.
        let userinfo = b[m.start..m.host_start]
            .strip_suffix(b"@")
            .unwrap_or(&b[m.start..m.host_start]);
        if userinfo
            .iter()
            .rposition(|&c| c == b':')
            .is_some_and(|i| is_mask(&userinfo[i + 1..]) || &userinfo[i + 1..] == marker.as_bytes())
        {
            continue;
        }
        out.extend_from_slice(&b[last..m.start]);
        out.extend_from_slice(&b[m.start..m.scheme_end]);
        out.extend_from_slice(marker.as_bytes());
        out.extend_from_slice(&b[m.host_start..m.end]);
        last = m.end;
        *total += 1;
    }
    if last == 0 {
        return s.to_string();
    }
    out.extend_from_slice(&b[last..]);
    finish(out)
}

// ----------------------------------------------------------- encoded runs

fn is_encoded_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/' | b'=' | b'_' | b'-')
}

fn redact_encoded_runs(s: &str, total: &mut usize, marker: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut last = 0;
    let mut i = 0;
    while i < b.len() {
        if !is_encoded_byte(b[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < b.len() && is_encoded_byte(b[i]) {
            i += 1;
        }
        let value = &b[start..i];
        if value.len() < 40
            || is_commit_sha(b, start, value)
            || is_path_like(value)
            || is_digest(b, start, value)
            || is_kube_name(value)
        {
            continue;
        }
        out.extend_from_slice(&b[last..start]);
        out.extend_from_slice(marker.as_bytes());
        last = i;
        *total += 1;
    }
    if last == 0 {
        return s.to_string();
    }
    out.extend_from_slice(&b[last..]);
    finish(out)
}

/// The digest algorithms of image references and their length in hex.
const DIGESTS: [(&[u8], usize); 2] = [(b"sha256", 64), (b"sha512", 128)];

/// Words that introduce a digest in Docker, BuildKit and package output.
const DIGEST_WORDS: [&[u8]; 7] = [
    b"image",
    b"container",
    b"manifest",
    b"digest:",
    b"Digest:",
    b"integrity",
    b"exporting",
];

/// Whether `value` is the hex of a digest written `sha256:<hex>` or
/// `sha512:<hex>` where it names content and is public: after `name@`, after
/// `/blobs/` or after one of `DIGEST_WORDS`. Anywhere else (`--token
/// sha256:<hex>`) it may be a key.
fn is_digest(b: &[u8], start: usize, value: &[u8]) -> bool {
    let Some(prefix) = b[..start].strip_suffix(b":") else {
        return false;
    };
    DIGESTS.iter().any(|&(name, len)| {
        is_digest_hex(value, len)
            && prefix
                .strip_suffix(name)
                .is_some_and(is_digest_introduction)
    })
}

fn is_digest_hex(value: &[u8], len: usize) -> bool {
    value.len() == len && value.iter().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

/// Whether the text before `sha256:` says that a public digest follows.
fn is_digest_introduction(before: &[u8]) -> bool {
    if before.ends_with(b"/blobs/") {
        return true;
    }
    if let Some(name) = before.strip_suffix(b"@") {
        return name
            .last()
            .is_some_and(|&c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.' | b'_'));
    }
    let mut n = before.len();
    while n > 0 && matches!(before[n - 1], b' ' | b'\t') {
        n -= 1;
    }
    if n == before.len() {
        return false;
    }
    DIGEST_WORDS.iter().any(|word| {
        before[..n]
            .strip_suffix(*word)
            .is_some_and(|rest| rest.last().map_or(true, |&c| is_space(c)))
    })
}

/// Longest image tag taken as a version.
const MAX_VERSION_TAG: usize = 32;

/// Whether the `name:tag@rest` found by the URL rule is an image reference:
/// `rest` is a complete digest and the tag looks like a version (`1.27.4-2`,
/// `v2`) or a plain word (`latest`). A password before a digest stays masked.
fn is_image_reference(b: &[u8], start: usize, host_start: usize, end: usize) -> bool {
    let rest = &b[host_start..end];
    let complete = DIGESTS.iter().any(|&(name, len)| {
        rest.strip_prefix(name)
            .and_then(|r| r.strip_prefix(b":"))
            .is_some_and(|hex| {
                hex.get(..len).is_some_and(|h| is_digest_hex(h, len))
                    && !hex.get(len).copied().is_some_and(is_encoded_byte)
            })
    });
    if !complete {
        return false;
    }
    // After `//` the name is a URL's userinfo, not an image.
    if b[..start].ends_with(b"//") {
        return false;
    }
    let userinfo = &b[start..host_start - 1];
    let Some(colon) = userinfo.iter().position(|&c| c == b':') else {
        return false;
    };
    let tag = &userinfo[colon + 1..];
    let number = tag.strip_prefix(b"v").unwrap_or(tag);
    // Digits, then the end or a separator: `7fq2kx` is not a version.
    let major = number.iter().take_while(|c| c.is_ascii_digit()).count();
    let version = tag.len() <= MAX_VERSION_TAG
        && major > 0
        && number
            .get(major)
            .map_or(true, |&c| matches!(c, b'.' | b'-' | b'_'))
        && number.iter().all(|&c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'.' | b'-' | b'_')
        });
    let word = tag.len() <= MAX_VERSION_TAG && tag.iter().all(u8::is_ascii_lowercase);
    version || word
}

/// Longest namespace of a pod name; longer text before the `/` stays masked.
const MAX_NAMESPACE: usize = 24;
/// Longest runner token, project id, job slot or pod suffix.
const MAX_RUNNER_ID: usize = 12;
/// The characters Kubernetes generates hashes and pod suffixes from: no
/// vowels, no `0`, `1` or `3`.
const KUBE_ALPHABET: &[u8] = b"bcdfghjklmnpqrstvwxz2456789";

/// A pod name, with an optional namespace, in one of two shapes: a GitLab
/// runner job pod or a Deployment pod. Anything looser would also keep
/// passphrases.
fn is_kube_name(run: &[u8]) -> bool {
    let name = match run.iter().position(|&c| c == b'/') {
        Some(i) => {
            let namespace = &run[..i];
            if namespace.len() > MAX_NAMESPACE
                || !namespace
                    .iter()
                    .all(|&c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
            {
                return false;
            }
            &run[i + 1..]
        }
        None => run,
    };
    let pieces: Vec<&[u8]> = name.split(|&c| c == b'-').collect();
    is_runner_pod(&pieces) || is_deployment_pod(&pieces)
}

/// `runner-<id>-project-<digits>-concurrent-<digits>[-<id>]`.
fn is_runner_pod(pieces: &[&[u8]]) -> bool {
    let id = |p: &[u8]| {
        (1..=MAX_RUNNER_ID).contains(&p.len())
            && p.iter()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    };
    let number =
        |p: &[u8]| (1..=MAX_RUNNER_ID).contains(&p.len()) && p.iter().all(u8::is_ascii_digit);
    match pieces {
        [b"runner", token, b"project", project, b"concurrent", slot, suffix @ ..] => {
            id(token)
                && number(project)
                && number(slot)
                && suffix.len() <= 1
                && suffix.iter().all(|s| id(s))
        }
        _ => false,
    }
}

/// Longest word of a Deployment name.
const MAX_KUBE_WORD: usize = 15;

/// `<words>-<hash of 8 to 10>-<suffix of 5>`.
fn is_deployment_pod(pieces: &[&[u8]]) -> bool {
    let [words @ .., hash, suffix] = pieces else {
        return false;
    };
    let generated = |p: &[u8]| p.iter().all(|c| KUBE_ALPHABET.contains(c));
    !words.is_empty()
        && words
            .iter()
            .all(|w| (1..=MAX_KUBE_WORD).contains(&w.len()) && w.iter().all(u8::is_ascii_lowercase))
        && (8..=10).contains(&hash.len())
        && generated(hash)
        && hash.iter().any(u8::is_ascii_digit)
        && suffix.len() == 5
        && generated(suffix)
}

fn is_commit_sha(b: &[u8], start: usize, value: &[u8]) -> bool {
    value.len() == 40 && value.iter().all(u8::is_ascii_hexdigit) && commit_sha_context(&b[..start])
}

/// Whether `prefix` ends with the word `commit` or `sha`, then optional space,
/// one optional `:` or `=`, optional space. Looks only at the end of the
/// prefix, so a log of many hash lines stays linear.
fn commit_sha_context(prefix: &[u8]) -> bool {
    let trim = |s: &[u8]| -> usize {
        let mut n = s.len();
        while n > 0 && is_space(s[n - 1]) {
            n -= 1;
        }
        n
    };
    let mut n = trim(prefix);
    if n > 0 && matches!(prefix[n - 1], b':' | b'=') {
        n = trim(&prefix[..n - 1]);
    }
    let s = &prefix[..n];
    [&b"commit"[..], &b"sha"[..]].iter().any(|word| {
        s.len() >= word.len()
            && s[s.len() - word.len()..].eq_ignore_ascii_case(word)
            && (s.len() == word.len() || !is_word_byte(s[s.len() - word.len() - 1]))
    })
}

/// An encoded run that is a file or import path: at least two slashes, no
/// base64 padding or plus, every segment a short lowercase or Capitalised
/// word. A run with no letter or digit (a "-----" rule) holds no secret.
fn is_path_like(run: &[u8]) -> bool {
    if !run.iter().any(u8::is_ascii_alphanumeric) {
        return true;
    }
    let trimmed = run.trim_ascii_by(|c| matches!(c, b'/' | b'-' | b'_'));
    if trimmed.iter().filter(|&&c| c == b'/').count() < 2
        || trimmed.iter().any(|&c| c == b'+' || c == b'=')
    {
        return false;
    }
    trimmed.split(|&c| c == b'/').all(is_word_segment)
}

trait TrimBy {
    fn trim_ascii_by(&self, f: impl Fn(u8) -> bool) -> &[u8];
}

impl TrimBy for [u8] {
    fn trim_ascii_by(&self, f: impl Fn(u8) -> bool) -> &[u8] {
        let mut s = self;
        while let [first, rest @ ..] = s {
            if !f(*first) {
                break;
            }
            s = rest;
        }
        while let [rest @ .., last] = s {
            if !f(*last) {
                break;
            }
            s = rest;
        }
        s
    }
}

/// A hex identifier (a webhook id, a hash): 16 or more of `[0-9a-f]` with at
/// least one digit and one letter.
fn is_hex_id(seg: &[u8]) -> bool {
    seg.len() >= 16
        && seg.iter().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
        && seg.iter().any(u8::is_ascii_digit)
        && seg.iter().any(u8::is_ascii_lowercase)
}

fn is_word_segment(seg: &[u8]) -> bool {
    if seg.is_empty() || seg.len() > 24 || is_hex_id(seg) {
        return false;
    }
    seg.iter().enumerate().all(|(i, &c)| {
        c.is_ascii_lowercase()
            || c.is_ascii_digit()
            || c == b'-'
            || c == b'_'
            || (i == 0 && c.is_ascii_uppercase())
    })
}

// ------------------------------------------------------ variable assignment

fn is_quote(c: u8) -> bool {
    matches!(c, b'"' | b'\'' | b'`')
}

fn is_identifier_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'-'
}

fn is_credential_boundary(c: u8) -> bool {
    matches!(
        c,
        0 | b' '
            | b'\t'
            | b'\r'
            | b'\n'
            | b';'
            | b'&'
            | b'|'
            | b','
            | b'('
            | b')'
            | b'{'
            | b'}'
            | b'['
            | b']'
            | b'"'
            | b'\''
    )
}

fn skip_spaces(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && (b[i] == b' ' || b[i] == b'\t') {
        i += 1;
    }
    i
}

/// Every position inside a whitespace run parses to the same key, so after one
/// failed attempt in the run the rest is skipped: linear, not quadratic.
fn next_scan_position(b: &[u8], i: usize) -> usize {
    if i > 0 && is_blank(b[i]) && is_blank(b[i - 1]) {
        return skip_spaces(b, i);
    }
    i + 1
}

fn is_blank(c: u8) -> bool {
    c == b' ' || c == b'\t'
}

/// Index of the newline that ends the line holding `from`, or the length.
fn line_end_at(b: &[u8], from: usize) -> usize {
    if from >= b.len() {
        return b.len();
    }
    b[from..]
        .iter()
        .position(|&c| c == b'\n')
        .map_or(b.len(), |i| from + i)
}

fn find_sub(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn trim_ws(mut s: &[u8]) -> &[u8] {
    while let [first, rest @ ..] = s {
        if !is_space(*first) {
            break;
        }
        s = rest;
    }
    while let [rest @ .., last] = s {
        if !is_space(*last) {
            break;
        }
        s = rest;
    }
    s
}

/// A value GitLab (or an earlier pass) already masked; not counted again.
fn is_mask(v: &[u8]) -> bool {
    v == b"[MASKED]" || v == MARKER.as_bytes()
}

/// A search that remembers its last answer, for `from` values that never
/// decrease: the first match at or after `from` is searched forward only once.
struct SearchCache {
    cached: Option<(usize, Option<usize>)>,
    find: fn(&[u8]) -> Option<usize>,
}

impl SearchCache {
    fn new(find: fn(&[u8]) -> Option<usize>) -> Self {
        SearchCache { cached: None, find }
    }

    fn next(&mut self, b: &[u8], from: usize) -> Option<usize> {
        if let Some((cached_from, found)) = self.cached {
            match found {
                None if from >= cached_from => return None,
                Some(f) if from >= cached_from && from <= f => return Some(f),
                _ => {}
            }
        }
        let found = if from <= b.len() {
            (self.find)(&b[from..]).map(|i| from + i)
        } else {
            None
        };
        self.cached = Some((from, found));
        found
    }
}

/// A parsed `key<sep>value` start.
struct CredKey<'a> {
    start: usize,
    end: usize,
    value_start: usize,
    /// The key without quotes.
    name: &'a [u8],
    /// A `:=` declaration.
    walrus: bool,
    /// The name had `[...]` after it.
    bracketed: bool,
    /// The key is a query parameter: an escaped `&` ends its value.
    in_query: bool,
}

/// Parses `key<sep>value` at `start`. `walrus` marks a `:=` declaration, whose
/// value counts only when it is a quoted literal. `==` is not an assignment.
fn parse_credential_key(b: &[u8], start: usize) -> Option<CredKey<'_>> {
    // `?` and `#` open a URL's first parameter. They are not boundaries of a
    // value, or a password holding one would be cut there.
    let escaped_query = follows_escaped_ampersand(b, start);
    let parameter = escaped_query || start > 0 && matches!(b[start - 1], b'?' | b'#');
    if start > 0 && !parameter && !is_credential_boundary(b[start - 1]) {
        return None;
    }
    let (key_start, mut key_end) = parse_key_after_prefix(b, skip_key_prefix(b, start))?;
    let mut name = b[key_start..key_end].trim_ascii_by(|c| c == b'"' || c == b'\'');
    let quoted = key_start > 0
        && is_quote(b[key_start - 1])
        && key_end < b.len()
        && b[key_end - 1] == b[key_start - 1];
    // `auth[token]` is judged by the last part in brackets.
    let brackets = bracket_parts(b, key_end);
    let mut bare_subscript = true;
    if let Some(brackets) = &brackets {
        key_end = brackets.end;
        if let Some((part, quoted)) = brackets.part {
            name = part;
            bare_subscript = !quoted;
        }
    }
    let i = skip_spaces(b, key_end);
    if i >= b.len() || !(b[i] == b'=' || b[i] == b':') {
        return None;
    }
    if parameter && b[i] != b'=' {
        return None;
    }
    let next = b.get(i + 1).copied().unwrap_or(0);
    let mut key = CredKey {
        start: key_start,
        end: key_end,
        value_start: 0,
        name,
        walrus: false,
        bracketed: brackets.is_some(),
        // Only right after the mark: `x && PASSWORD=a` is not a query.
        in_query: escaped_query
            || key_start == start && start > 0 && matches!(b[start - 1], b'?' | b'&'),
    };
    if key.bracketed {
        return bracketed_key(b, key, i, bare_subscript);
    }
    match (b[i], next) {
        (b'=', b'=') => return None,
        (b':', b'=') => {
            key.walrus = true;
            key.value_start = skip_spaces(b, i + 2);
            return Some(key);
        }
        _ => {}
    }
    key.value_start = skip_spaces(b, i + 1);
    if name.contains(&b'.') && !quoted {
        return dotted_key(b, key, i);
    }
    Some(key)
}

/// Longest run of bracketed parts after a name; it bounds the look-ahead.
const MAX_BRACKETS: usize = 128;

/// The `[...]` parts after a name.
struct Brackets<'a> {
    /// The position after the last `]`.
    end: usize,
    /// The last part that is neither empty nor a number, and whether it is
    /// written in quotes.
    part: Option<(&'a [u8], bool)>,
}

/// `[token]`, `[user][password]` or `["token"]` (quotes escaped or not) at `at`.
fn bracket_parts(b: &[u8], at: usize) -> Option<Brackets<'_>> {
    let limit = b.len().min(at + MAX_BRACKETS);
    let skip = |mut i: usize, part: fn(u8) -> bool| {
        while i < limit && part(b[i]) {
            i += 1;
        }
        i
    };
    // `:` for a Ruby symbol, `options[:secret]`.
    let wrapping = |c: u8| c == b'\\' || c == b':' || is_quote(c);
    let (mut i, mut last) = (at, None);
    while i < limit && b[i] == b'[' {
        let start = skip(i + 1, wrapping);
        let end = skip(start, |c| is_identifier_byte(c) || c == b'.');
        let close = skip(end, wrapping);
        if close >= limit || b[close] != b']' {
            return None;
        }
        // `tokens[]` and `tokens[0]` are judged by what precedes.
        if !b[start..end].iter().all(u8::is_ascii_digit) {
            last = Some((&b[start..end], b[i + 1..start].iter().any(|&c| is_quote(c))));
        }
        i = close + 1;
    }
    (i > at).then_some(Brackets { end: i, part: last })
}

/// The rule for a bracketed key: only `=`, since `app[auth]: text` is a log
/// prefix. Written with spaces it is also code. There, with a bare subscript
/// (`counts[key] = total`) only a quoted value counts; with a quoted one
/// (`m["token"] = x`) a value of letters only is a variable, and a field access
/// or a call is code. The separator is at `b[sep]`.
fn bracketed_key<'a>(
    b: &[u8],
    mut key: CredKey<'a>,
    sep: usize,
    bare_subscript: bool,
) -> Option<CredKey<'a>> {
    if b[sep] != b'=' || matches!(b.get(sep + 1), Some(b'=' | b'>')) {
        return None;
    }
    key.value_start = skip_spaces(b, sep + 1);
    let spaced = sep != key.end || key.value_start != sep + 1;
    if spaced && b.get(key.value_start).is_some_and(|&c| !is_quote(c)) {
        if bare_subscript {
            return None;
        }
        let value = &b[key.value_start..credential_value_end(b, key.value_start)];
        if value.iter().all(u8::is_ascii_alphabetic) {
            return None;
        }
        key.walrus = true;
    }
    Some(key)
}

/// The rule for a dotted bare key (`a.b.password=x`), a property or a flag:
/// written without spaces it is accepted; written with spaces it must be the
/// first token of a properties-style line, since `c.Token = tok` and
/// `self.token: str` are code. The separator is at `b[sep]`.
fn dotted_key<'a>(b: &[u8], mut key: CredKey<'a>, sep: usize) -> Option<CredKey<'a>> {
    if sep == key.end && b[sep] == b'=' {
        return Some(key);
    }
    if !is_property_line(b, key.start, key.name) {
        return None;
    }
    // A dotted name is also Go and Python code ("t.token = tok"): written
    // "key = value" it counts only with a value that is not a plain word;
    // "key: value" with two dots counts always.
    let dots = key.name.iter().filter(|&&c| c == b'.').count();
    let value = &b[key.value_start..credential_value_end(b, key.value_start)];
    if (dots < 2 || b[sep] == b'=') && !value.iter().any(|c| !c.is_ascii_alphabetic()) {
        return None;
    }
    key.walrus = true; // a field access or a call is code, not a value
    Some(key)
}

/// Whether the dotted key at `key_start` is the first token of its line (after
/// a diff marker, indent and list dash) and looks like a property name: lower
/// case segments, not a field of self or this.
fn is_property_line(b: &[u8], key_start: usize, name: &[u8]) -> bool {
    for j in (0..key_start).rev() {
        if b[j] == b'\n' {
            break;
        }
        if !matches!(b[j], b' ' | b'\t' | b'+' | b'-') {
            return false;
        }
    }
    if name != name.to_ascii_lowercase() {
        return false;
    }
    let first = &name[..name.iter().position(|&c| c == b'.').unwrap_or(name.len())];
    !matches!(
        first,
        b"self"
            | b"this"
            | b"cls"
            | b"me"
            | b"it"
            | b"args"
            | b"opts"
            | b"cfg"
            | b"conf"
            | b"config"
    )
}

/// Judges a variable or key name; a dotted name by its last segment only
/// (`spring.session.timeout` is a timeout, `app.secret.key` a key).
fn is_sensitive_name(name: &[u8]) -> bool {
    let last = name
        .iter()
        .rposition(|&c| c == b'.')
        .map_or(name, |i| &name[i + 1..]);
    // Sonar's login is a token; "login" alone is a user name.
    let sonar = name.len() >= 11 && {
        let tail = &name[name.len() - 11..];
        tail[..5].eq_ignore_ascii_case(b"sonar")
            && matches!(tail[5], b'.' | b'_' | b'-')
            && tail[6..].eq_ignore_ascii_case(b"login")
    };
    sonar || is_sensitive_variable(last) || is_password_pwd(last)
}

/// `MYSQL_PWD` and `DBPWD` hold a password; `PWD` and `OLDPWD` alone are the
/// working directory.
fn is_password_pwd(name: &[u8]) -> bool {
    let words = name_words(name);
    words.iter().any(|w| {
        let w = w.to_ascii_uppercase();
        w.ends_with(b"PWD") && w != b"OLDPWD" && (w != b"PWD" || words.len() > 1)
    })
}

fn skip_key_prefix(b: &[u8], mut i: usize) -> usize {
    // A leading "+" marks an added line of a diff; treat it like "-".
    if i < b.len() && b[i] == b'+' && (i == 0 || b[i - 1] == b'\n') {
        i += 1;
    }
    i = skip_spaces(b, i);
    if b[i.min(b.len())..].starts_with(b"export ") {
        i = skip_spaces(b, i + "export".len());
    }
    while i < b.len() && b[i] == b'-' {
        i += 1;
    }
    i
}

fn parse_key_after_prefix(b: &[u8], start: usize) -> Option<(usize, usize)> {
    if start >= b.len() {
        return None;
    }
    if b[start] == b'"' || b[start] == b'\'' {
        let key_start = start + 1;
        let end = b[key_start..].iter().position(|&c| c == b[start])?;
        // A key is on one line: pairing quotes across lines made prose such as
        // "':' or '='" look like a key.
        if b[key_start..key_start + end].contains(&b'\n') {
            return None;
        }
        return Some((key_start, key_start + end + 1));
    }
    let mut end = start;
    while end < b.len() && (is_identifier_byte(b[end]) || (b[end] == b'.' && end > start)) {
        end += 1;
    }
    (end > start).then_some((start, end))
}

fn credential_value_end(b: &[u8], start: usize) -> usize {
    value_end(b, start, false)
}

/// `credential_value_end`, and with `in_query` an escaped `&` also ends a bare
/// value, as the next parameter starts there.
fn value_end(b: &[u8], start: usize, in_query: bool) -> usize {
    if start >= b.len() {
        return start;
    }
    let quote = b[start];
    if is_quote(quote) {
        if let Some(end) = b[start + 1..].iter().position(|&c| c == quote) {
            return start + end + 2;
        }
    }
    let mut end = start;
    while end < b.len() {
        if b[end] == b'\\'
            && end + 1 < b.len()
            && b[end + 1] != b'\n'
            && is_credential_boundary(b[end + 1])
        {
            end += 2; // an escaped separator (a\,b) belongs to the value
            continue;
        }
        if is_credential_boundary(b[end]) || in_query && is_escaped_ampersand(&b[end..]) {
            return end;
        }
        end += 1;
    }
    b.len()
}

/// Whether the value at `[start, end)` can be a secret: a quoted string, or a
/// bare word. Code is not: a call, a dotted field access after `:=`, or one of
/// the constants true, false, nil, null, None, True and False.
fn is_literal_value(b: &[u8], start: usize, end: usize, walrus: bool) -> bool {
    if is_quote(b[start]) {
        return true;
    }
    let v = &b[start..end];
    if matches!(
        v,
        b"true" | b"false" | b"nil" | b"null" | b"None" | b"True" | b"False"
    ) {
        return false;
    }
    if walrus && is_field_access(v) {
        return false;
    }
    !is_call_value(b, start, end)
}

/// A call of a code-looking function: a lowercase name with a dot, underscore
/// or camel-case step, and a call text (up to the closing parenthesis on the
/// same line) without digits.
fn is_call_value(b: &[u8], start: usize, end: usize) -> bool {
    if end >= b.len()
        || b[end] != b'('
        || !b[start].is_ascii_lowercase()
        || !is_code_identifier(&b[start..end])
    {
        return false;
    }
    let window = &b[end..b.len().min(end + MAX_CALL_LOOK_AHEAD)];
    let Some(closing) = window.iter().position(|&c| c == b')' || c == b'\n') else {
        return false;
    };
    if window[closing] != b')' {
        return false;
    }
    !b[start..end + closing].iter().any(u8::is_ascii_digit)
}

fn is_field_access(v: &[u8]) -> bool {
    if !v.contains(&b'.') {
        return false;
    }
    v.split(|&c| c == b'.').all(|part| {
        !part.is_empty()
            && !part[0].is_ascii_digit()
            && part.iter().all(|&c| is_identifier_byte(c) && c != b'-')
    })
}

fn is_code_identifier(v: &[u8]) -> bool {
    for i in 0..v.len() {
        match v[i] {
            b'.' | b'_' => return true,
            c if i > 0 && c.is_ascii_uppercase() && v[i - 1].is_ascii_lowercase() => return true,
            c if !is_identifier_byte(c) => return false,
            _ => {}
        }
    }
    false
}

const SENSITIVE_WORDS: [&str; 15] = [
    "PW",
    "TOKEN",
    "PASSWORD",
    "PASSWD",
    "PASS",
    "SECRET",
    "KEY",
    "PRIVATE",
    "CREDENTIAL",
    "AUTH",
    "JWT",
    "COOKIE",
    "SESSION",
    "CERT",
    "PASSPHRASE",
];
/// The end of a glued name (SSHPASS, DEPLOYKEY, NPMAUTH).
const SENSITIVE_SUFFIXES: [&str; 7] = ["KEY", "PASS", "AUTH", "CERT", "SESSION", "COOKIE", "JWT"];
/// Ordinary words that end in a sensitive suffix.
const NOT_SENSITIVE: [&str; 16] = [
    "MONKEY",
    "DONKEY",
    "TURKEY",
    "HOCKEY",
    "JOCKEY",
    "WHISKEY",
    "BYPASS",
    "COMPASS",
    "SURPASS",
    "TRESPASS",
    "ENCOMPASS",
    "OVERPASS",
    "UNDERPASS",
    "OBSESSION",
    "POSSESSION",
    "CONCERT",
];
/// Inside a word, for names written without separators (GITLABTOKEN, apikey).
const SENSITIVE_PARTS: [&str; 14] = [
    "TOKEN",
    "PASSWORD",
    "PASSWD",
    "SECRET",
    "CREDENTIAL",
    "PASSPHRASE",
    "PASSCODE",
    "APIKEY",
    "PRIVATEKEY",
    "PRIVKEY",
    "ACCESSKEY",
    "AUTHORIZATION",
    "SESSIONID",
    "SESSIONKEY",
];

/// Whether a variable name holds a credential. The name is split into words at
/// non-alphanumerics and camel-case steps; trailing digits and a plural S are
/// ignored. "keyring", "monkey" and "authorship" do not match but "API_KEY2",
/// "apiKey", "k.KEY" and "SSHPASS" do.
fn is_sensitive_variable(name: &[u8]) -> bool {
    name_words(name).into_iter().any(|word| {
        let mut w = word.to_ascii_uppercase();
        while w.last().is_some_and(u8::is_ascii_digit) {
            w.pop();
        }
        is_sensitive_word(&w) || is_sensitive_word(w.strip_suffix(b"S").unwrap_or(&w))
    })
}

fn is_sensitive_word(word: &[u8]) -> bool {
    if word.is_empty() || NOT_SENSITIVE.iter().any(|w| w.as_bytes() == word) {
        return false;
    }
    if SENSITIVE_WORDS.iter().any(|w| w.as_bytes() == word) {
        return true;
    }
    let contains = |part: &[u8]| word.windows(part.len()).any(|w| w == part);
    SENSITIVE_PARTS.iter().any(|p| contains(p.as_bytes()))
        || SENSITIVE_SUFFIXES
            .iter()
            .any(|s| word.ends_with(s.as_bytes()))
}

fn name_words(name: &[u8]) -> Vec<&[u8]> {
    let mut words = Vec::new();
    let mut start = 0;
    let mut flush = |start: usize, end: usize| {
        if end > start {
            words.push(&name[start..end]);
        }
    };
    for i in 0..name.len() {
        let c = name[i];
        if !c.is_ascii_alphanumeric() {
            flush(start, i);
            start = i + 1;
            continue;
        }
        let camel_step = i > start
            && c.is_ascii_uppercase()
            && (name[i - 1].is_ascii_lowercase()
                || (name[i - 1].is_ascii_uppercase()
                    && name.get(i + 1).is_some_and(u8::is_ascii_lowercase)));
        if camel_step {
            flush(start, i);
            start = i;
        }
    }
    flush(start, name.len());
    words
}

#[cfg(test)]
mod audit_tests;
#[cfg(test)]
mod eval_tests;

#[cfg(test)]
mod tests {
    use super::*;

    const COMMIT_SHA: &str = "1234567890abcdef1234567890abcdef12345678";
    const RND_B64: &str = "q8Zt3VnR0xLw9KfYb2HcJmP7sUa5DgEoXi1TeN4rBkQ6yWzC";
    const RND_HEX: &str = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
    const FAKE_TAIL: &str = "abcdefghij1234567890";

    // Fake secrets are joined at run time so secret scanners do not match the source.
    fn fake_glpat() -> String {
        format!("{}-{}", "glpat", "x".repeat(20))
    }

    fn fake_jwt() -> String {
        [
            "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9",
            "eyJzdWIiOiIxMjM0NTY3ODkwIn0",
            "dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U",
        ]
        .join(".")
    }

    fn ghp() -> String {
        format!("{}_{}", "ghp", "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8")
    }

    #[test]
    fn patterns() {
        let long = "a".repeat(40);
        let cases: Vec<(&str, String, String, usize)> = vec![
            (
                "gitlab token prefixes",
                "glpat-secret glrt-secret gloas-secret gldt-secret glptt-secret".into(),
                "[masked] [masked] [masked] [masked] [masked]".into(),
                5,
            ),
            (
                "secret assignments",
                "token=abc private_token=def access_token=ghi password=jkl passwd=mno secret=pqr api_key=stu".into(),
                "token=[masked] private_token=[masked] access_token=[masked] password=[masked] passwd=[masked] secret=[masked] api_key=[masked]".into(),
                7,
            ),
            ("authorization headers", "Authorization: Bearer abc\nPRIVATE-TOKEN: def".into(), "[masked]\n[masked]".into(), 2),
            (
                "private key block",
                "before -----BEGIN RSA PRIVATE KEY-----\nabc\n-----END RSA PRIVATE KEY----- after".into(),
                "before [masked] after".into(),
                1,
            ),
            ("url credentials", "https://alice:secret@example.test/path".into(), "https://[masked]example.test/path".into(), 1),
            (
                "long encoded values",
                format!("{long} commit {COMMIT_SHA}"),
                format!("[masked] commit {COMMIT_SHA}"),
                1,
            ),
            ("plain URL", "https://example.test/a?b=c".into(), "https://example.test/a?b=c".into(), 0),
            (
                "SHA in commit position",
                format!("commit {COMMIT_SHA} sha: {COMMIT_SHA}"),
                format!("commit {COMMIT_SHA} sha: {COMMIT_SHA}"),
                0,
            ),
            ("github tokens", format!("{} and github_pat_{}", ghp(), "11ABCDEFG0abcdefgh_ijklmnop"), "[masked] and [masked]".into(), 2),
            ("github other prefixes", "gho_abc ghu_abc ghs_abc ghr_abc".into(), "[masked] [masked] [masked] [masked]".into(), 4),
        ];
        for (name, input, want, count) in cases {
            let (got, n) = redact(&input);
            assert_eq!((got.as_str(), n), (want.as_str(), count), "{name}");
        }
    }

    #[test]
    fn sensitive_variable_names() {
        let cases = [
            ("CI_JOB_TOKEN=shortsecret", "CI_JOB_TOKEN=[masked]"),
            (
                "CI_REGISTRY_PASSWORD=shortsecret",
                "CI_REGISTRY_PASSWORD=[masked]",
            ),
            ("MY_SECRET=shortsecret", "MY_SECRET=[masked]"),
            ("CI_KEY=shortsecret", "CI_KEY=[masked]"),
            ("DEPLOY_PASSWD=shortsecret", "DEPLOY_PASSWD=[masked]"),
            ("GIT_PRIVATE=value", "GIT_PRIVATE=[masked]"),
            ("DEPLOY_CREDENTIAL=value", "DEPLOY_CREDENTIAL=[masked]"),
            ("REGISTRY_AUTH=value", "REGISTRY_AUTH=[masked]"),
            (
                "CI_JOB_TOKEN: a short secret",
                "CI_JOB_TOKEN: [masked] short secret",
            ),
            ("PRIVATE_TOKEN: short", "PRIVATE_TOKEN: [masked]"),
            (r#"CI_SECRET: "two words""#, r#"CI_SECRET: "[masked]""#),
            ("export CI_JOB_TOKEN=x", "export CI_JOB_TOKEN=[masked]"),
            ("prefix_auth=short", "prefix_auth=[masked]"),
            ("CI_PASS=value", "CI_PASS=[masked]"),
            ("CI_JWT=value", "CI_JWT=[masked]"),
            ("SESSION_COOKIE=value", "SESSION_COOKIE=[masked]"),
            ("LOGIN_SESSION=value", "LOGIN_SESSION=[masked]"),
            ("TLS_CERT=value", "TLS_CERT=[masked]"),
        ];
        for (input, want) in cases {
            assert_eq!(redact(input), (want.to_string(), 1), "{input}");
        }
    }

    #[test]
    fn every_assignment_on_a_line() {
        let cases = [
            (
                "PATH=/usr/bin CI_PASSWORD=shortsecret CI_JOB_TOKEN=anothervalue",
                "PATH=/usr/bin CI_PASSWORD=[masked] CI_JOB_TOKEN=[masked]",
            ),
            (
                r#"PREFIX_TOKEN="two words" and AUTH_COOKIE='session value'"#,
                r#"PREFIX_TOKEN="[masked]" and AUTH_COOKIE='[masked]'"#,
            ),
            (
                "PREFIX_SECRET: value AUTH_JWT=short",
                "PREFIX_SECRET: [masked] AUTH_JWT=[masked]",
            ),
            (
                "export PATH=/bin CI_PASSWORD=short",
                "export PATH=/bin CI_PASSWORD=[masked]",
            ),
            (
                "--api-key=short --color=always",
                "--api-key=[masked] --color=always",
            ),
            (
                "-e CI_JOB_TOKEN=short -e PATH=/bin",
                "-e CI_JOB_TOKEN=[masked] -e PATH=/bin",
            ),
            ("-eCI_PASSWORD=short -v", "-eCI_PASSWORD=[masked] -v"),
            (
                "PATH=/usr/bin;CI_PASSWORD=shortsecret",
                "PATH=/usr/bin;CI_PASSWORD=[masked]",
            ),
            (
                "PATH=/bin && CI_TOKEN=short",
                "PATH=/bin && CI_TOKEN=[masked]",
            ),
            ("echo ok | CI_SECRET=short", "echo ok | CI_SECRET=[masked]"),
            (
                "mode=fast,api_key=short,enabled=true",
                "mode=fast,api_key=[masked],enabled=true",
            ),
            (
                r#"{"token":"x","ok":true,"nested":{"jwt":"y","name":"n"}}"#,
                r#"{"token":"[masked]","ok":true,"nested":{"jwt":"[masked]","name":"n"}}"#,
            ),
            (
                r#""access_token": "two words""#,
                r#""access_token": "[masked]""#,
            ),
            (
                r#"'private_key': 'two words'"#,
                r#"'private_key': '[masked]'"#,
            ),
            ("+KEY=v", "+KEY=[masked]"),
            ("+KEY: v", "+KEY: [masked]"),
            ("+export KEY=v", "+export KEY=[masked]"),
            ("+  password: v", "+  password: [masked]"),
            ("-OLD_TOKEN=v", "-OLD_TOKEN=[masked]"),
            (
                "ok\n+DB_PASSWORD=hunter2\n+API_KEY: s3cr3t",
                "ok\n+DB_PASSWORD=[masked]\n+API_KEY: [masked]",
            ),
        ];
        for (input, want) in cases {
            assert_eq!(redact(input).0, want, "{input}");
        }
    }

    #[test]
    fn credentials_in_any_url_scheme() {
        let cases = [
            (
                "http://alice:secret@example.test/path",
                "http://[masked]example.test/path",
            ),
            (
                "ssh://alice:secret@example.test/repo",
                "ssh://[masked]example.test/repo",
            ),
            (
                "git://alice:secret@example.test/repo",
                "git://[masked]example.test/repo",
            ),
            (
                "ftp://alice:secret@example.test/file",
                "ftp://[masked]example.test/file",
            ),
            (
                "redis://alice:secret@example.test",
                "redis://[masked]example.test",
            ),
            (
                "postgres://alice:secret@example.test/db",
                "postgres://[masked]example.test/db",
            ),
            (
                "alice:secret@example.test/repo",
                "[masked]example.test/repo",
            ),
            (
                "x_https://alice:secret@example.test/repo",
                "x_https://[masked]example.test/repo",
            ),
        ];
        for (input, want) in cases {
            assert_eq!(redact(input), (want.to_string(), 1), "{input}");
        }
    }

    #[test]
    fn secrets_stay_masked() {
        let glpat = fake_glpat();
        let jwt = fake_jwt();
        let pem = format!(
            "-----BEGIN RSA PRIVATE{k}\nMIIEowIBAAKCAQEA\n-----END RSA PRIVATE{k}",
            k = " KEY-----"
        );
        let aws = format!(
            "AWS_ACCESS_KEY_ID={}{} AWS_SECRET_ACCESS_KEY=wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            "AKIA", "IOSFODNN7EXAMPLE"
        );
        let cases: Vec<(String, String)> = vec![
            (format!("token {glpat}"), glpat.clone()),
            (format!("x gldt-{FAKE_TAIL}"), format!("gldt-{FAKE_TAIL}")),
            (format!("x glrt-{FAKE_TAIL}"), format!("glrt-{FAKE_TAIL}")),
            (format!("x gloas-{FAKE_TAIL}"), format!("gloas-{FAKE_TAIL}")),
            (format!("x glptt-{FAKE_TAIL}"), format!("glptt-{FAKE_TAIL}")),
            (format!("x {}", ghp()), ghp()),
            (format!("GITHUB_TOKEN={}", ghp()), ghp()),
            (aws, "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into()),
            (format!("got {jwt}"), jwt.clone()),
            (pem, "MIIEowIBAAKCAQEA".into()),
            (
                "git clone https://bob:hunter2@example.test/x.git".into(),
                "hunter2".into(),
            ),
            ("Authorization: Bearer abc123def".into(), "abc123def".into()),
            ("authorization: Bearer zzz999".into(), "zzz999".into()),
            ("PASSWORD=hunter2".into(), "hunter2".into()),
            ("export API_TOKEN=abc123".into(), "abc123".into()),
            ("+DB_PASSWORD=sup3rsecret".into(), "sup3rsecret".into()),
            (r#"token: "s3cr3t""#.into(), "s3cr3t".into()),
            (r#"{"api_key": "x9Qv7"}"#.into(), "x9Qv7".into()),
            ("SECRET_KEY = 'abc'".into(), "abc".into()),
            ("password: hunter2".into(), "hunter2".into()),
            (r#"password := "hunter2""#.into(), "hunter2".into()),
            (r#"apiKey = "k3yv4lue""#.into(), "k3yv4lue".into()),
            (RND_B64.into(), RND_B64.into()),
            (format!("data={RND_B64}"), RND_B64.into()),
            (RND_HEX.into(), RND_HEX.into()),
            (format!("blob {}==", &RND_B64[..44]), RND_B64[..44].into()),
            (format!("a/b/{RND_B64}"), RND_B64.into()),
            (format!("a/b/c/{RND_B64}"), RND_B64.into()),
            (format!("src/lib/{RND_HEX}"), RND_HEX.into()),
            (
                format!("a/b/c/{}=={}", "abc".repeat(5), "x".repeat(30)),
                "x".repeat(30),
            ),
            (format!("diff --git a/x b/x {RND_B64}"), RND_B64.into()),
            (format!("--- a/x {RND_B64}"), RND_B64.into()),
            (format!("+++ b/x {RND_B64}"), RND_B64.into()),
            (format!("x := \"{glpat}\""), glpat.clone()),
            (format!("session := \"{jwt}\""), jwt.clone()),
            ("PASSWORD=hunter2(x)".into(), "hunter2".into()),
            (r#"apiKey: "abc""#.into(), "abc".into()),
            ("GITLABTOKEN=abc123".into(), "abc123".into()),
            ("SESSIONID=abc123".into(), "abc123".into()),
            ("api_keys: abc123".into(), "abc123".into()),
            ("API_KEY2=abc123def".into(), "abc123def".into()),
            ("DB_PASS2=x".into(), "x".into()),
            ("KEY1=x".into(), "x".into()),
            ("AUTH0=x".into(), "x".into()),
            ("apiKey2=abc".into(), "abc".into()),
            ("export SSHPASS=hunter2pass".into(), "hunter2pass".into()),
            ("DBPASS=hunter2".into(), "hunter2".into()),
            ("KEYSTOREPASS=hunter2".into(), "hunter2".into()),
            ("DEPLOYKEY=hunter2".into(), "hunter2".into()),
            ("NPMAUTH=hunter2".into(), "hunter2".into()),
            ("SESSIONKEY=hunter2".into(), "hunter2".into()),
            ("PASSCODE=123456".into(), "123456".into()),
            (
                "https://api.netlify.com/build_hooks/5c23354f454e1350f8543e78".into(),
                "5c23354f454e1350f8543e78".into(),
            ),
            (
                "9f86d081884c7d659a2feaa0/c55ad015a3bf4f1b2b0b822c/d15d6c15b0f00a08".into(),
                "c55ad015a3bf4f1b2b0b822c".into(),
            ),
            ("password=SuperSecret(prod)".into(), "SuperSecret".into()),
            ("PASSWORD=Summer.2024(x)".into(), "Summer.2024".into()),
            ("PASSWORD=my_pass(1)".into(), "my_pass".into()),
            (
                "API_TOKEN := abc123secretvalue".into(),
                "abc123secretvalue".into(),
            ),
            ("DB_PASSWORD := s3cr3tPass".into(), "s3cr3tPass".into()),
            ("token := `abc123def`".into(), "abc123def".into()),
            ("token = `abc123def`".into(), "abc123def".into()),
        ];
        for (input, secret) in cases {
            let (got, count) = redact(&input);
            assert!(
                !got.contains(&secret) && count > 0,
                "secret survived: {input:?} -> {got:?} ({count})"
            );
        }
    }

    #[test]
    fn leaves_code_alone() {
        let cases = [
            "\t\"example.test/org/app/internal/ui/components/promptmodal\"",
            "module example.test/org/app/internal/ui/components/promptmodal",
            "diff --git a/internal/ui/components/promptmodal/promptmodal.go b/internal/ui/components/promptmodal/promptmodal.go",
            "--- a/internal/ui/components/promptmodal/promptmodal_test_helpers\n+++ b/internal/ui/components/promptmodal/promptmodal_test_helpers",
            &format!("{}\n{}", "-".repeat(60), "=".repeat(60)),
            "session := helperSession(ctx)",
            "if token == nil {",
            r#"if token == "x" {"#,
            r#""k.KEY": true,"#,
            r#"Token: os.Getenv("GITLAB_TOKEN"),"#,
            "// the auth header is set below",
            "keyring: file",
            "monkey = banana",
            "authorship: team",
            "token = getToken(ctx)",
            "password: nil",
            "password = getpass.getpass(prompt)",
            "token := cfg.Token",
            "/usr/lib/x86_64-linux-gnu/some/path/to/promptmodal_test_helpers/more",
            "see https://example.test/a/b?c=d#e",
            "error: user:name is not a valid ref",
        ];
        for input in cases {
            assert_eq!(redact(input), (input.to_string(), 0), "{input}");
        }
    }

    #[test]
    fn sensitive_variable_words() {
        for name in [
            "API_KEY",
            "apiKey",
            "k.KEY",
            "AWSKey",
            "api-key",
            "keys",
            "CI_JOB_TOKEN",
            "GitlabToken",
            "x_AUTH_y",
            "API_KEY2",
            "AUTH0",
            "SSHPASS",
            "PASSCODE",
            "SESSIONKEY",
            "apiKey2",
            "NPMAUTH",
        ] {
            assert!(
                is_sensitive_variable(name.as_bytes()),
                "{name} should be sensitive"
            );
        }
        for name in [
            "keyring",
            "monkey",
            "authorship",
            "helperSession2x",
            "certain",
            "passage",
            "privately",
            "compass",
            "bypass",
            "turkey",
            "concert",
            "obsession",
        ] {
            assert!(
                !is_sensitive_variable(name.as_bytes()),
                "{name} should not be sensitive"
            );
        }
    }

    #[test]
    fn commit_sha_context_cases() {
        let cases = [
            ("", false),
            ("commit ", true),
            ("commit", true),
            ("commit: ", true),
            ("commit=", true),
            ("COMMIT ", true),
            ("Sha:", true),
            ("sha = ", true),
            ("commit\n", true),
            ("commit :\t", true),
            ("see commit ", true),
            ("x_commit ", false),
            ("recommit ", false),
            ("commits ", false),
            ("commit: :", false),
            ("sha==", false),
            ("commit:  \n  ", true),
            ("build sha ", true),
            ("1commit ", false),
            ("-sha ", true),
            ("token ", false),
            ("commit::", false),
            (" sha", true),
            ("(sha) ", false),
            ("sha:\r\n", true),
        ];
        for (prefix, want) in cases {
            assert_eq!(commit_sha_context(prefix.as_bytes()), want, "{prefix:?}");
        }
    }

    #[test]
    fn literal_marker_in_text_is_not_counted_by_the_sentinel() {
        let out = redact_sentinel("log says [masked] and token=abc");
        assert_eq!(out, "log says [masked] and token=\0");
        assert_eq!(out.matches('\0').count(), 1);
    }

    #[test]
    fn unterminated_private_key_is_masked_to_the_end() {
        let text = format!(
            "start\n-----BEGIN OPENSSH PRIVATE{}\nb3BlbnNzaC1rZXk",
            " KEY-----"
        );
        let (got, n) = redact(&text);
        assert_eq!((got.as_str(), n), ("start\n[masked]", 1));
    }

    #[test]
    fn a_begin_line_that_is_not_a_key_is_left_alone() {
        let text = "-----BEGIN CERTIFICATE-----\nabc\n-----END CERTIFICATE-----";
        assert_eq!(redact(text).1, 0);
    }

    #[test]
    fn non_ascii_text_does_not_panic_or_break() {
        let text = "ключ=значение token=секрет ✓ \u{1F600}token=x";
        let (got, _) = redact(text);
        assert!(!got.contains("секрет"));
        assert!(got.contains("значение"));
    }

    #[test]
    fn large_clean_input_completes_unchanged() {
        let line = format!(
            "a/b/c/dd {}-----\n",
            "session := helperSession(x)  ".repeat(3)
        );
        let big = line.repeat(20_000);
        assert_eq!(redact(&big).0, big);
    }

    #[test]
    fn long_call_lines_complete_and_mask() {
        for tail in ["", ")"] {
            let line = format!("{}{tail}", "token=getToken( ".repeat(20_000));
            assert!(redact(&line).1 > 0, "unclosed calls were not masked");
        }
        let runs = format!("a/{}/", "b".repeat(30)).repeat(20_000);
        let (out, count) = redact(&runs);
        assert!(count > 0 && !out.contains(&"b".repeat(30)));
    }

    #[test]
    fn many_colons_and_whitespace_runs_stay_fast() {
        let colons = "a:".repeat(2_000_000);
        assert_eq!(redact(&colons).1, 0);
        let spaces = " ".repeat(500_000);
        assert_eq!(redact(&spaces).1, 0);
        let hashes = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b\n".repeat(50_000);
        assert_eq!(redact(&hashes).1, 50_000);
        let schemes = "a_ ".repeat(1_000_000);
        assert_eq!(redact(&schemes).1, 0);
    }

    #[test]
    fn secret_after_a_long_whitespace_run() {
        let text = format!("x{}TOKEN=abc", " ".repeat(5000));
        let (got, n) = redact(&text);
        assert!(n == 1 && got.ends_with("TOKEN=[masked]"));
    }
}
