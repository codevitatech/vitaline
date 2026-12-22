//! Credential assignments: `KEY=value`, `key: value`, name/value pairs, block
//! scalars, XML elements and Dockerfile `ENV` lines, in one pass. A port of
//! glabby's `redact_variables.go`.

use super::markup::{docker_env_value, plist_value, xml_element_value, xml_tag_value};
use super::*;

/// Bounds the value of a name key: a variable name is short, and a value that
/// runs on (`name:a\,name:a\,...`) must not be rescanned at every key.
const MAX_PAIR_NAME: usize = 256;
/// Bounds a tag or anchor before a block scalar indicator, so the header check
/// stays bounded when many keys share one long line.
const MAX_HEADER_TAG: usize = 128;

pub(super) fn redact_sensitive_variables(s: &str, total: &mut usize, marker: &str) -> String {
    let b = s.as_bytes();
    let newline = |r: &[u8]| r.iter().position(|&c| c == b'\n');
    let mut m = VariableMasker {
        b,
        marker: marker.as_bytes(),
        out: Vec::new(),
        last: 0,
        total: 0,
        pair: NamePair::default(),
        col_pos: 0,
        line_start: 0,
        line_ends: [(); 5].map(|_| SearchCache::new(newline)),
        dash: SearchCache::new(|r| r.iter().position(|&c| c == b'-')),
    };
    let mut i = 0;
    while i < b.len() {
        i = m.step(i);
    }
    *total += m.total;
    if m.last == 0 {
        return s.to_string();
    }
    m.out.extend_from_slice(&b[m.last..]);
    finish(m.out)
}

/// A sensitive `name: DB_PASSWORD`, remembered so that the `value:` of the same
/// entry (on the same line, or on the next line at the same or a deeper column)
/// is masked whatever the key says.
#[derive(Default, Clone, Copy)]
struct NamePair {
    /// Column of the `name` key.
    col: usize,
    /// End of the line that holds the name.
    line_end: usize,
    /// End of the next line: the value key must start before it.
    end: usize,
    /// Armed again after a value in a diff: the next line must carry a marker.
    rearmed: bool,
}

/// Replaces the values of credential assignments, XML elements and Dockerfile
/// ENV lines with the marker, in one pass over `b`.
struct VariableMasker<'a> {
    b: &'a [u8],
    marker: &'a [u8],
    out: Vec<u8>,
    last: usize,
    total: usize,
    pair: NamePair,
    /// Make column lookups amortised linear: positions asked for never decrease.
    col_pos: usize,
    line_start: usize,
    /// Find the end of a line for `start_pair` without rescanning it for every
    /// pair on a long line: [0] for the name's line, [1] for the next, [2] for a
    /// block scalar header, [3] and [4] for a pair kept armed in a diff.
    line_ends: [SearchCache; 5],
    /// The first `-` of the line after a name, for `starts_list_item`.
    dash: SearchCache,
}

impl VariableMasker<'_> {
    /// Replaces `b[start..end]` with the marker; a non-zero `quote` wraps the
    /// marker in that quote (the range then holds the value's own quotes).
    fn mask(&mut self, start: usize, end: usize, quote: u8) {
        self.out.extend_from_slice(&self.b[self.last..start]);
        if quote != 0 {
            self.out.push(quote);
        }
        self.out.extend_from_slice(self.marker);
        if quote != 0 {
            self.out.push(quote);
        }
        self.last = end;
        self.total += 1;
    }

    /// Looks at position `i` and returns the next position to look at.
    fn step(&mut self, i: usize) -> usize {
        if let Some(next) = self.step_markup(i) {
            return next;
        }
        let b = self.b;
        let Some(k) = parse_credential_key(b, i) else {
            return next_scan_position(b, i);
        };
        // `map[key]` and `h[value]` are not the name and value of a pair.
        let plain = !k.walrus && !k.bracketed;
        if plain && (k.name.eq_ignore_ascii_case(b"name") || k.name.eq_ignore_ascii_case(b"key")) {
            self.start_pair(&k);
        }
        let paired = plain && k.name.eq_ignore_ascii_case(b"value") && self.in_pair(&k);
        // `Uid=sa;Pwd=x;`: in a connection string `Pwd` alone is a password.
        let connection = k.name.eq_ignore_ascii_case(b"pwd")
            && b[..k.start].iter().rfind(|&&c| !is_blank(c)) == Some(&b';');
        if !paired && !connection && !is_sensitive_name(k.name) {
            return k.end;
        }
        if let Some(next) = self.block_scalar(&k) {
            return next;
        }
        // A working directory, whatever the name says.
        let value = &b[k.value_start.min(b.len())..];
        let value = value.strip_prefix(b"\"").unwrap_or(value);
        if is_directory(value) && (connection || is_password_pwd(k.name)) {
            return k.end;
        }
        if let Some(next) = self.unclosed_quote(&k) {
            return next;
        }
        let value_end = value_end(b, k.value_start, k.in_query);
        if value_end <= k.value_start
            || !is_literal_value(b, k.value_start, value_end, k.walrus || paired)
        {
            return k.end;
        }
        if paired {
            self.after_paired_value(&k, value_end);
        }
        let quote = if is_quote(b[k.value_start]) {
            b[k.value_start]
        } else {
            0
        };
        self.mask(k.value_start, value_end, quote);
        k.end.max(value_end)
    }

    /// `PASSWORD="value` with no closing quote (a cut line): masks to the end
    /// of the line. The search for the closing quote fails only for the last
    /// quote of its kind, so this stays linear.
    fn unclosed_quote(&mut self, k: &CredKey<'_>) -> Option<usize> {
        let b = self.b;
        let start = k.value_start;
        if k.walrus || start >= b.len() || !is_quote(b[start]) {
            return None;
        }
        if credential_value_end(b, start) != start {
            return None;
        }
        let mut end = line_end_at(b, start);
        if b[end - 1] == b'\r' {
            end -= 1;
        }
        // `split("password=")`: only punctuation follows, not a value.
        if !b[start + 1..end].iter().any(u8::is_ascii_alphanumeric) {
            return None;
        }
        self.mask(start + 1, end, 0);
        Some(end)
    }

    /// Arms the name/value pair when the value of a name key is sensitive.
    fn start_pair(&mut self, k: &CredKey<'_>) {
        self.pair = NamePair::default();
        let b = self.b;
        let limit = b.len().min(k.value_start + MAX_PAIR_NAME);
        let value_end = credential_value_end(&b[..limit], k.value_start);
        if value_end <= k.value_start || (value_end == limit && limit < b.len()) {
            return;
        }
        let v = b[k.value_start..value_end].trim_ascii_by(|c| c == b'"' || c == b'\'');
        if is_mask(v) || !is_sensitive_name(v) {
            return;
        }
        let line_end = self.line_end(0, value_end);
        let col = self.col(k.start);
        let end = self.line_end(1, line_end + 1);
        self.pair = NamePair {
            col,
            line_end,
            end,
            rearmed: false,
        };
    }

    /// Ends the pair, except in a diff: a removed value line is followed by the
    /// added one at the same column, and both hold a secret.
    fn after_paired_value(&mut self, k: &CredKey<'_>, value_end: usize) {
        let was_rearmed = self.pair.rearmed;
        self.pair = NamePair::default();
        let col = self.col(k.start);
        if was_rearmed || leading_marker(&self.b[k.start - col..]) == 0 {
            return;
        }
        let line_end = self.line_end(3, value_end);
        let end = self.line_end(4, line_end + 1);
        self.pair = NamePair {
            col,
            line_end,
            end,
            rearmed: true,
        };
    }

    /// `line_end_at(b, from)` through cache `c`.
    fn line_end(&mut self, c: usize, from: usize) -> usize {
        if from >= self.b.len() {
            return self.b.len();
        }
        let b = self.b;
        self.line_ends[c].next(b, from).unwrap_or(b.len())
    }

    /// Whether the value key `k` belongs to the armed name key: on the same
    /// line, or on the next line at the same or a deeper column.
    fn in_pair(&mut self, k: &CredKey<'_>) -> bool {
        let p = self.pair;
        if p.end == 0 || k.start >= p.end {
            return false;
        }
        if k.start <= p.line_end {
            return true;
        }
        let next = p.line_end + 1;
        if k.start - next < p.col {
            return false; // the value key is on the next line, left of the name
        }
        if p.rearmed {
            return leading_marker(&self.b[next..k.start]) == 1;
        }
        !self.starts_list_item(next, k.start)
    }

    /// Whether the text between the line start `next` and a key at `key_start`
    /// opens a YAML list item (`- value:`), which is not a sibling of the
    /// previous line's key. A single `-` at the start of a line is also the
    /// marker of a removed line in a diff, so only `- ` alone counts there. The
    /// `-` comes from a cache, so many value keys on one line do not rescan it.
    fn starts_list_item(&mut self, next: usize, key_start: usize) -> bool {
        let b = self.b;
        let Some(d) = self.dash.next(b, next) else {
            return false;
        };
        if d >= key_start {
            return false;
        }
        let i = d - next;
        i > 0 || (i == 0 && key_start - next == 2 && b[next + 1] == b' ')
    }

    /// The offset of `i` from the start of its line. `i` must not decrease
    /// between calls.
    fn col(&mut self, i: usize) -> usize {
        if i < self.col_pos {
            return i - self.b[..i]
                .iter()
                .rposition(|&c| c == b'\n')
                .map_or(0, |p| p + 1);
        }
        if let Some(j) = self.b[self.col_pos..i].iter().rposition(|&c| c == b'\n') {
            self.line_start = self.col_pos + j + 1;
        }
        self.col_pos = i;
        i - self.line_start
    }

    /// Masks the indented lines of `password: |` and `password: >-` (a YAML
    /// block scalar), leaving the marker character and the key in place.
    fn block_scalar(&mut self, k: &CredKey<'_>) -> Option<usize> {
        let b = self.b;
        let line_end = self.block_scalar_header_end(k.value_start)?;
        let col = self.col(k.start);
        let marked = leading_marker(&b[k.start - col..]) == 1;
        let key_col = if marked { col.saturating_sub(1) } else { col };
        let (first, last) = block_scalar_body(b, line_end, key_col, marked)?;
        if is_mask(trim_ws(&b[first..last])) {
            return Some(last); // already masked: the header stays as it is
        }
        self.mask(first, last, 0);
        Some(last)
    }

    /// The end of the line of a block scalar header at `pos`: an optional tag
    /// or anchor (`!!binary`, `&a`), `|` or `>`, an optional chomping or
    /// indentation indicator (`-`, `+2`), blanks and an optional comment, then
    /// the end of the line.
    fn block_scalar_header_end(&mut self, mut pos: usize) -> Option<usize> {
        let b = self.b;
        for _ in 0..2 {
            if pos < b.len() && (b[pos] == b'!' || b[pos] == b'&') {
                pos = header_tag_end(b, pos)?;
                pos = skip_spaces(b, pos);
            } else {
                break;
            }
        }
        if pos >= b.len() || (b[pos] != b'|' && b[pos] != b'>') {
            return None;
        }
        let mut j = pos + 1;
        while j < b.len() && (b[j] == b'+' || b[j] == b'-' || b[j].is_ascii_digit()) {
            j += 1;
        }
        self.header_tail(j)
    }

    /// What follows the indicators of a block scalar header at `j`: blanks, an
    /// optional comment, an optional carriage return, then the line end.
    fn header_tail(&mut self, j: usize) -> Option<usize> {
        let b = self.b;
        let mut end = skip_spaces(b, j);
        if end < b.len() && b[end] == b'#' && end > j {
            end = self.line_end(2, end);
            if end > 0 && b[end - 1] == b'\r' {
                end -= 1;
            }
        }
        if end < b.len() && b[end] == b'\r' {
            end += 1;
        }
        if end < b.len() && b[end] != b'\n' {
            return None;
        }
        Some(end)
    }

    /// Masks the value of an XML element, a plist pair, an XML tag with key and
    /// value attributes, or a Dockerfile line `ENV DB_PASS x`, that starts at `i`.
    fn step_markup(&mut self, i: usize) -> Option<usize> {
        let b = self.b;
        if b[i] == b'<' {
            if let Some(next) = self.step_tag(i) {
                return Some(next);
            }
        }
        if i == 0 || b[i - 1] == b'\n' {
            if let Some((mut start, mut end)) = docker_env_value(b, i) {
                if end - start >= 2 && is_quote(b[start]) && b[end - 1] == b[start] {
                    start += 1;
                    end -= 1;
                }
                self.mask(start, end, 0);
                return Some(end);
            }
        }
        None
    }

    /// `<password>x</password>`, `<key>API_TOKEN</key><string>x</string>` and
    /// `<add key="ApiKey" value="x" />` at the `<` at `i`.
    fn step_tag(&mut self, i: usize) -> Option<usize> {
        let b = self.b;
        if let Some((start, end)) = xml_element_value(b, i) {
            self.mask(start, end, 0);
            return Some(end);
        }
        if let Some((start, end)) = plist_value(b, i) {
            self.mask(start, end, 0);
            return Some(end);
        }
        if let Some((start, end, tag_end)) = xml_tag_value(b, i) {
            if end > start {
                self.mask(start, end, 0);
            }
            return Some(tag_end);
        }
        None
    }
}

/// An absolute path, Unix or Windows.
fn is_directory(v: &[u8]) -> bool {
    matches!(v, [b'/', ..] | [_, b':', b'\\' | b'/', ..])
}

/// The end of a tag or anchor (`!!binary`, `&a`) at `pos`, looking at most
/// `MAX_HEADER_TAG` bytes; a longer one is not a header.
fn header_tag_end(b: &[u8], mut pos: usize) -> Option<usize> {
    let limit = b.len().min(pos + MAX_HEADER_TAG);
    while pos < limit && !matches!(b[pos], b' ' | b'\t' | b'\n' | b'\r') {
        pos += 1;
    }
    (pos < limit || limit == b.len()).then_some(pos)
}

/// The `[first, last)` of the text of the lines after `line_end` that are
/// indented deeper than `key_col`. When the header line carries a diff marker
/// (`marked`), every body line does too, a context line with a space, so one
/// leading byte is the marker.
fn block_scalar_body(
    b: &[u8],
    line_end: usize,
    key_col: usize,
    marked: bool,
) -> Option<(usize, usize)> {
    let (mut first, mut last) = (None, 0);
    let mut pos = line_end + 1;
    while pos < b.len() {
        let end = line_end_at(b, pos);
        let line = &b[pos..end];
        let pre = body_marker(line, marked);
        let text_len = line[pre..].len()
            - line[pre..]
                .iter()
                .take_while(|&&c| c == b' ' || c == b'\t')
                .count();
        let text = &line[line.len() - text_len..];
        if !trim_ws(text).is_empty() {
            if line.len() - pre - text_len <= key_col {
                break;
            }
            if first.is_none() {
                first = Some(pos + line.len() - text_len);
            }
            // The line break stays.
            last = pos + line.strip_suffix(b"\r").unwrap_or(line).len();
        }
        pos = end + 1;
    }
    first.map(|f| (f, last))
}

/// The length of the diff marker of a block scalar body line: any of ` `, `+`,
/// `-` when the header line has one, else `+` or `-`.
fn body_marker(line: &[u8], marked: bool) -> usize {
    if marked && line.first() == Some(&b' ') {
        return 1;
    }
    leading_marker(line)
}

/// 1 when `line` starts with a diff marker (`+` or `-`), else 0.
fn leading_marker(line: &[u8]) -> usize {
    usize::from(matches!(line.first(), Some(b'+' | b'-')))
}
