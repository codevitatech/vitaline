//! Removes terminal escapes and hidden characters from untrusted CI text.
//!
//! Job logs are full of ANSI colour codes; a server answer may also hide text
//! with control, bidirectional or zero-width characters. Cleaning runs before
//! redaction so a token split by such characters is joined and masked.

/// The cleaned text and what was removed from it.
#[derive(Debug, PartialEq, Eq)]
pub struct Cleaned {
    pub text: String,
    /// Hidden characters removed: C0 and C1 controls, bidi controls, zero-width
    /// characters, soft hyphens, variation selectors, invisible fillers and
    /// Unicode tag characters. A CRLF pair is just
    /// a line ending and a lone CR an overwrite; neither is counted.
    pub hidden: usize,
    /// ANSI escape sequences removed. Formatting, not hidden content, so it is
    /// kept apart from `hidden`.
    pub ansi: usize,
}

pub fn clean(input: &str) -> Cleaned {
    let mut text = String::with_capacity(input.len());
    let mut hidden = 0;
    let mut ansi = 0;
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    skip_csi(&mut chars);
                    ansi += 1;
                }
                Some(']' | 'P' | 'X' | '^' | '_') => {
                    chars.next();
                    skip_string_sequence(&mut chars);
                    ansi += 1;
                }
                Some(n) if ('\u{20}'..='\u{2f}').contains(&n) => {
                    // nF escape such as `ESC ( B`: intermediate bytes, then one final.
                    while chars
                        .next_if(|c| ('\u{20}'..='\u{2f}').contains(c))
                        .is_some()
                    {}
                    chars.next_if(|c| ('\u{30}'..='\u{7e}').contains(c));
                    ansi += 1;
                }
                Some(n) if ('\u{40}'..='\u{5f}').contains(&n) => {
                    chars.next();
                    ansi += 1;
                }
                _ => hidden += 1,
            },
            '\r' if chars.peek() == Some(&'\n') => {}
            // A lone CR returns the cursor to the line start: what follows
            // overwrites the line (a progress bar, a GitLab section marker).
            '\r' => text.truncate(text.rfind('\n').map_or(0, |i| i + 1)),
            c if is_hidden(c) => hidden += 1,
            c => text.push(c),
        }
    }
    Cleaned { text, hidden, ansi }
}

/// Cleans a whole job log for display and for the prompt: `clean` on every
/// line, plus the runner decoration described at `clean_log_lines`.
pub fn clean_log(text: &str) -> String {
    let lines: Vec<String> = clean_log_lines(text).into_iter().map(|c| c.text).collect();
    lines.join("\n")
}

/// One `Cleaned` per kept line. Per line, before `clean`:
/// - a leading UTC timestamp (`2026-12-21T11:00:27.817735Z `) and, after it,
///   GitLab's stream tag (`00O `, `00E `, `00O+`) are removed;
/// - GitLab section markers (`section_start:<digits>:<name>[collapsed=true]`,
///   `section_end:...`) are removed, and a line they leave empty is dropped.
///
/// Removed decoration is not counted in `hidden`. Linear in the text length.
pub fn clean_log_lines(text: &str) -> Vec<Cleaned> {
    let mut out = Vec::new();
    // GitHub logs open with a byte order mark: a file encoding mark, not hidden
    // text, and it would keep the first timestamp from being recognised.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    for raw in text.split('\n') {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        let body = match strip_timestamp(raw) {
            Some(rest) => strip_tag(rest),
            None => raw,
        };
        let had_marker = body.contains("section_start:") || body.contains("section_end:");
        let body = if had_marker {
            std::borrow::Cow::Owned(strip_markers(body))
        } else {
            std::borrow::Cow::Borrowed(body)
        };
        let cleaned = clean(&body);
        if had_marker && cleaned.text.trim().is_empty() {
            continue;
        }
        out.push(cleaned);
    }
    out
}

/// `YYYY-MM-DDTHH:MM:SS[.fraction]Z ` at the start of a line.
fn strip_timestamp(line: &str) -> Option<&str> {
    let b = line.as_bytes();
    let digits = |from: usize, n: usize| {
        b.len() >= from + n && b[from..from + n].iter().all(u8::is_ascii_digit)
    };
    let shape = digits(0, 4)
        && b.get(4) == Some(&b'-')
        && digits(5, 2)
        && b.get(7) == Some(&b'-')
        && digits(8, 2)
        && b.get(10) == Some(&b'T')
        && digits(11, 2)
        && b.get(13) == Some(&b':')
        && digits(14, 2)
        && b.get(16) == Some(&b':')
        && digits(17, 2);
    if !shape {
        return None;
    }
    let mut i = 19;
    if b.get(i) == Some(&b'.') {
        i += 1;
        let start = i;
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        if i == start {
            return None;
        }
    }
    if b.get(i) == Some(&b'Z') && b.get(i + 1) == Some(&b' ') {
        Some(&line[i + 2..])
    } else {
        None
    }
}

/// GitLab's stream tag after the timestamp: two digits, `O` or `E`, then a
/// space or `+` (a continued line, no space follows the `+`).
fn strip_tag(rest: &str) -> &str {
    let b = rest.as_bytes();
    if b.len() >= 4
        && b[0].is_ascii_digit()
        && b[1].is_ascii_digit()
        && matches!(b[2], b'O' | b'E')
        && matches!(b[3], b' ' | b'+')
    {
        &rest[4..]
    } else {
        rest
    }
}

fn strip_markers(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(pos) = next_marker(rest) {
        out.push_str(&rest[..pos]);
        rest = &rest[pos + marker_len(&rest[pos..])..];
    }
    out.push_str(rest);
    out
}

/// Start of the next well-formed marker in `s`.
fn next_marker(s: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(i) = s[from..].find("section_") {
        let at = from + i;
        if marker_len(&s[at..]) > 0 {
            return Some(at);
        }
        from = at + "section_".len();
    }
    None
}

/// Length of the marker at the start of `s`, 0 when there is none.
fn marker_len(s: &str) -> usize {
    let head = if s.starts_with("section_start:") {
        "section_start:".len()
    } else if s.starts_with("section_end:") {
        "section_end:".len()
    } else {
        return 0;
    };
    let b = s.as_bytes();
    let mut i = head;
    while b.get(i).is_some_and(u8::is_ascii_digit) {
        i += 1;
    }
    if i == head || b.get(i) != Some(&b':') {
        return 0;
    }
    i += 1;
    let name = i;
    while b
        .get(i)
        .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'))
    {
        i += 1;
    }
    if i == name {
        return 0;
    }
    // Option suffix such as `[collapsed=true]`: `[`, key characters with at
    // least one `=`, `]`. Anything else (`[INFO] y`) is text and stays.
    if b.get(i) == Some(&b'[') {
        let mut j = i + 1;
        while b
            .get(j)
            .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'=' | b','))
        {
            j += 1;
        }
        if b.get(j) == Some(&b']') && b[i + 1..j].contains(&b'=') {
            i = j + 1;
        }
    }
    i
}

/// CSI: parameter bytes, intermediate bytes, one final byte. A malformed
/// sequence ends where it stops being valid; the rest stays as text.
fn skip_csi(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    while chars
        .next_if(|c| ('\u{30}'..='\u{3f}').contains(c))
        .is_some()
    {}
    while chars
        .next_if(|c| ('\u{20}'..='\u{2f}').contains(c))
        .is_some()
    {}
    chars.next_if(|c| ('\u{40}'..='\u{7e}').contains(c));
}

/// OSC and the other string sequences end at BEL or ESC `\`. A line end also
/// ends one, so an unterminated sequence cannot swallow the rest of a log.
fn skip_string_sequence(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    while let Some(&c) = chars.peek() {
        match c {
            '\u{7}' => {
                chars.next();
                return;
            }
            '\x1b' => {
                chars.next();
                chars.next_if_eq(&'\\');
                return;
            }
            '\n' => return,
            _ => {
                chars.next();
            }
        }
    }
}

fn is_hidden(c: char) -> bool {
    matches!(c,
        '\u{0}'..='\u{8}'
        | '\u{b}'..='\u{1f}'
        | '\u{7f}'..='\u{9f}'
        | '\u{ad}'
        | '\u{61c}'
        | '\u{115f}' | '\u{1160}'
        | '\u{180b}'..='\u{180f}'
        | '\u{200b}'..='\u{200f}'
        | '\u{202a}'..='\u{202e}'
        | '\u{2028}' | '\u{2029}'
        | '\u{2060}'..='\u{2069}'
        | '\u{3164}'
        | '\u{fe00}'..='\u{fe0f}'
        | '\u{feff}'
        | '\u{ffa0}'
        | '\u{fff9}'..='\u{fffb}'
        | '\u{1d173}'..='\u{1d17a}'
        | '\u{e0000}'..='\u{e007f}'
        | '\u{e0100}'..='\u{e01ef}')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_newline_and_tab() {
        let c = clean("a\tb\nc");
        assert_eq!(
            c,
            Cleaned {
                text: "a\tb\nc".into(),
                hidden: 0,
                ansi: 0
            }
        );
    }

    #[test]
    fn removes_c0_controls_and_counts_them() {
        let c = clean("a\u{0}b\u{7}c\u{8}d\u{b}e\u{c}f\u{1f}g");
        assert_eq!(c.text, "abcdefg");
        assert_eq!(c.hidden, 6);
    }

    #[test]
    fn removes_del_and_c1_controls() {
        let c = clean("a\u{7f}b\u{80}c\u{9b}d\u{9f}e");
        assert_eq!(c.text, "abcde");
        assert_eq!(c.hidden, 4);
    }

    #[test]
    fn removes_bidi_controls() {
        let all: String = [
            '\u{202a}', '\u{202b}', '\u{202c}', '\u{202d}', '\u{202e}', '\u{2066}', '\u{2067}',
            '\u{2068}', '\u{2069}', '\u{200e}', '\u{200f}', '\u{61c}',
        ]
        .iter()
        .collect();
        let c = clean(&format!("x{all}y"));
        assert_eq!(c.text, "xy");
        assert_eq!(c.hidden, 12);
    }

    #[test]
    fn removes_zero_width_characters() {
        let all: String = [
            '\u{200b}', '\u{200c}', '\u{200d}', '\u{2028}', '\u{2029}', '\u{2060}', '\u{2061}',
            '\u{2062}', '\u{2063}', '\u{2064}', '\u{feff}',
        ]
        .iter()
        .collect();
        let c = clean(&format!("x{all}y"));
        assert_eq!(c.text, "xy");
        assert_eq!(c.hidden, 11);
    }

    #[test]
    fn keeps_ordinary_non_ascii_text() {
        let c = clean("héllo — 日本語 ✓");
        assert_eq!(c.text, "héllo — 日本語 ✓");
        assert_eq!(c.hidden, 0);
    }

    #[test]
    fn strips_csi_sequences() {
        let c = clean("\x1b[31;1mred\x1b[0m \x1b[2K\x1b[1Gdone\x1b[?25h");
        assert_eq!(c.text, "red done");
        assert_eq!(c.ansi, 5);
        assert_eq!(c.hidden, 0);
    }

    #[test]
    fn strips_osc_sequences_with_bel_and_st() {
        let c = clean("a\x1b]0;title\x07b\x1b]8;;http://x\x1b\\c");
        assert_eq!(c.text, "abc");
        assert_eq!(c.ansi, 2);
    }

    #[test]
    fn unterminated_osc_stops_at_the_line_end() {
        let c = clean("a\x1b]0;never closed\nnext line");
        assert_eq!(c.text, "a\nnext line");
    }

    #[test]
    fn strips_two_character_escapes_and_counts_a_lone_escape_as_hidden() {
        let c = clean("a\x1bMb\x1b");
        assert_eq!(c.text, "ab");
        assert_eq!(c.ansi, 1);
        assert_eq!(c.hidden, 1);
    }

    #[test]
    fn malformed_csi_keeps_the_rest_as_text() {
        let c = clean("a\x1b[\u{1}b");
        assert_eq!(c.text, "ab");
    }

    #[test]
    fn crlf_becomes_lf_without_counting() {
        let c = clean("a\r\nb\rc");
        assert_eq!(c.text, "a\nc");
        assert_eq!(c.hidden, 0);
    }

    #[test]
    fn a_lone_cr_overwrites_the_line() {
        assert_eq!(clean("10%\r50%\r100%\nnext\rdone").text, "100%\ndone");
        assert_eq!(clean("\rabc").text, "abc");
        assert_eq!(clean("x\ny\r").text, "x\n");
    }

    #[test]
    fn charset_selection_escapes_are_stripped_whole() {
        let c = clean("a\x1b(Bb\x1b)0c\x1b(0d");
        assert_eq!(c.text, "abcd");
        assert_eq!(c.ansi, 3);
    }

    #[test]
    fn tag_characters_soft_hyphen_and_mongolian_vowel_separator_are_removed() {
        let tags: String = ['\u{e0049}', '\u{e0067}', '\u{e007f}'].iter().collect();
        let c = clean(&format!("a{tags}b\u{ad}c\u{180e}d"));
        assert_eq!(c.text, "abcd");
        assert_eq!(c.hidden, 5);
    }

    #[test]
    fn gitlab_section_markers_lose_their_escapes() {
        let c = clean("section_start:1700000000:step\r\x1b[0Kbuilding");
        assert_eq!(c.text, "building");
    }

    #[test]
    fn clean_log_handles_real_gitlab_lines() {
        let log = "2026-12-21T11:00:27.817735Z 00O \x1b[0KRunning with gitlab-runner 19.7.0 (9436a8e2)\x1b[0;m\r\n\
2026-12-21T11:31:45.592495Z 00O+section_start:1797852705:get_sources\r\x1b[0K\x1b[0K\x1b[36;1mGetting source from Git repository\x1b[0;m\x1b[0;m\n\
2026-12-21T11:31:47.120977Z 00O section_end:1797852707:get_sources\r\x1b[0K\n\
2026-12-21T11:31:48.000000Z 01E boom";
        assert_eq!(
            clean_log(log),
            "Running with gitlab-runner 19.7.0 (9436a8e2)\nGetting source from Git repository\nboom"
        );
    }

    #[test]
    fn clean_log_handles_github_and_azure_lines() {
        assert_eq!(
            clean_log(
                "2024-01-01T00:00:00.0000000Z ##[group]Run npm test\n2024-01-01T00:00:01Z hello"
            ),
            "##[group]Run npm test\nhello"
        );
    }

    #[test]
    fn clean_log_removes_markers_with_a_suffix_and_drops_empty_lines() {
        let log = "section_start:1700000000:step_one[collapsed=true]\nkeep\nsection_end:1700000001:step_one\nx section_end:1:a y";
        assert_eq!(clean_log(log), "keep\nx  y");
    }

    #[test]
    fn clean_log_keeps_timestamps_and_markers_that_are_not_leading_or_well_formed() {
        let log = "built at 2026-12-21T11:00:27Z 00O ok\nsection_start:abc:x\nsection_start:1:";
        assert_eq!(clean_log(log), log);
    }

    #[test]
    fn clean_log_keeps_a_stream_tag_without_a_timestamp() {
        assert_eq!(clean_log("00O hello"), "00O hello");
    }

    #[test]
    fn clean_log_keeps_ordinary_empty_lines_and_multibyte_text() {
        assert_eq!(clean_log("日本語\n\nñ"), "日本語\n\nñ");
        assert_eq!(clean_log("2026-12-21T11:00:27Z 日"), "日");
    }

    #[test]
    fn clean_log_marker_suffix_is_bounded_and_needs_an_option() {
        assert_eq!(clean_log("section_end:1:x[INFO] y"), "[INFO] y");
        assert_eq!(clean_log("section_end:1:x[a b] y"), "[a b] y");
        assert_eq!(clean_log("section_end:1:x[collapsed=true] y"), " y");
        let long = "section_start:1:a[".repeat(20_000) + "]";
        let start = std::time::Instant::now();
        let out = clean_log(&long);
        assert!(start.elapsed().as_secs() < 2);
        assert_eq!(out, "[".repeat(19_999) + "[]");
    }

    #[test]
    fn clean_log_keeps_lines_with_a_date_but_no_utc_timestamp() {
        let log = "2026-12-21 11:00:27 INFO x\n2026-12-21T11:00:27+02:00 x";
        assert_eq!(clean_log(log), log);
    }

    /// GitHub job logs start with a byte order mark, before the timestamp.
    #[test]
    fn a_byte_order_mark_does_not_keep_the_first_timestamp() {
        let log = "\u{feff}2026-12-21T11:00:27.8177350Z first\n2026-12-21T11:00:28.0000000Z second";
        assert_eq!(clean_log(log), "first\nsecond");
        assert_eq!(clean_log_lines(log)[0].hidden, 0);
    }
}
