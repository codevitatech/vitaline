//! Bounded reading of response bodies, so that a broken or hostile server
//! cannot fill the memory. Bodies are streamed: of a job log, which can be tens
//! of MB, only the end is kept; of a JSON or error body only the start.

use std::collections::VecDeque;

use anyhow::{anyhow, Result};

/// The most of a job log that is kept.
pub const MAX_TRACE_BYTES: usize = 2 * 1024 * 1024;

/// The largest JSON answer that is parsed. A page of 100 jobs is well under
/// 1 MiB.
const MAX_JSON_BYTES: usize = 8 * 1024 * 1024;

/// The most of an error body that is read; far less of it is shown.
const MAX_ERROR_BYTES: usize = 4 * 1024;

/// First line of a log whose beginning was not kept.
fn omitted_marker() -> String {
    let mib = MAX_TRACE_BYTES / (1024 * 1024);
    format!("[earlier output omitted: only the last {mib} MiB of the log was read]")
}

/// The end of a job log, and whether anything before it was left out.
#[derive(Debug, PartialEq)]
#[cfg_attr(test, derive(Clone))]
pub struct Trace {
    text: String,
    cut: bool,
}

impl Trace {
    /// Everything that was kept, under the marker when the read was capped.
    /// `keep` narrows the text first, so that it cannot drop the marker.
    pub fn whole(self, keep: impl FnOnce(&str) -> &str) -> String {
        let text = keep(&self.text);
        if self.cut {
            format!("{}\n{text}", omitted_marker())
        } else {
            text.to_string()
        }
    }

    #[cfg(test)]
    pub fn of(text: &str, cut: bool) -> Self {
        Self {
            text: text.to_string(),
            cut,
        }
    }
}

/// Keeps the last `max` bytes of the chunks pushed into it.
struct TailBuffer {
    bytes: VecDeque<u8>,
    max: usize,
    last_dropped: Option<u8>,
}

impl TailBuffer {
    fn new(max: usize) -> Self {
        Self {
            bytes: VecDeque::new(),
            max,
            last_dropped: None,
        }
    }

    fn push(&mut self, chunk: &[u8]) {
        // Room is made first, so the buffer never grows past `max`.
        let (skipped, kept) = chunk.split_at(chunk.len().saturating_sub(self.max));
        let excess = (self.bytes.len() + kept.len()).saturating_sub(self.max);
        if let Some(last) = self.bytes.drain(..excess).next_back() {
            self.last_dropped = Some(last);
        }
        if let Some(&last) = skipped.last() {
            self.last_dropped = Some(last);
        }
        self.bytes.extend(kept);
    }

    /// Starts the kept text at a line boundary, or, when the window holds no
    /// usable one, at a character boundary.
    fn finish(self) -> Trace {
        let bytes = Vec::from(self.bytes);
        let cut = self.last_dropped.is_some();
        let start = match self.last_dropped {
            None | Some(b'\n') => 0,
            Some(_) => match bytes.iter().position(|&b| b == b'\n') {
                Some(newline) if newline + 1 < bytes.len() => newline + 1,
                // A UTF-8 character has at most three continuation bytes.
                _ => bytes
                    .iter()
                    .take(3)
                    .take_while(|&&b| b & 0b1100_0000 == 0b1000_0000)
                    .count(),
            },
        };
        Trace {
            text: String::from_utf8_lossy(&bytes[start..]).into_owned(),
            cut,
        }
    }
}

/// Streams a job log response, keeping at most `MAX_TRACE_BYTES` of its end.
pub async fn read_trace(mut resp: reqwest::Response) -> Result<Trace> {
    let mut tail = TailBuffer::new(MAX_TRACE_BYTES);
    // The URL is left out of the error: after a redirect it can be a signed one.
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| anyhow!("The log download failed: {}", e.without_url()))?
    {
        tail.push(&chunk);
    }
    Ok(tail.finish())
}

/// Keeps the first `max` bytes of the chunks pushed into it.
struct HeadBuffer {
    bytes: Vec<u8>,
    max: usize,
    over: bool,
}

impl HeadBuffer {
    fn new(max: usize) -> Self {
        Self {
            bytes: Vec::new(),
            max,
            over: false,
        }
    }

    /// Returns whether to keep reading: false once the body has passed `max`.
    fn push(&mut self, chunk: &[u8]) -> bool {
        let room = self.max - self.bytes.len();
        self.over = chunk.len() > room;
        let kept = &chunk[..chunk.len().min(room)];
        let needed = self.bytes.len() + kept.len();
        if needed > self.bytes.capacity() {
            // Doubles like `Vec` does, but never allocates past `max`.
            let target = needed.max(self.bytes.capacity() * 2).min(self.max);
            self.bytes.reserve_exact(target - self.bytes.len());
        }
        self.bytes.extend_from_slice(kept);
        !self.over
    }

    /// The whole body; a cut one is never handed to the parser.
    fn into_json(self) -> Result<String> {
        if self.over {
            return Err(too_large());
        }
        Ok(decode(self.bytes))
    }

    /// The whole file; a cut one is refused.
    fn into_file(self) -> Result<String> {
        if self.over {
            return Err(anyhow!("The file is too large"));
        }
        Ok(decode(self.bytes))
    }

    /// The start of the body, without a character that the cap split.
    fn into_error_text(mut self) -> String {
        if let Err(e) = std::str::from_utf8(&self.bytes) {
            if self.over && e.error_len().is_none() {
                self.bytes.truncate(e.valid_up_to());
            }
        }
        decode(self.bytes)
    }
}

fn too_large() -> anyhow::Error {
    let mib = MAX_JSON_BYTES / (1024 * 1024);
    anyhow!("The server's answer is too large (over {mib} MiB).")
}

/// Always decodes UTF-8, lossily and without a byte order mark. Unlike
/// `Response::text`, the charset in `Content-Type` is not honoured.
fn decode(mut bytes: Vec<u8>) -> String {
    if bytes.starts_with(b"\xef\xbb\xbf") {
        bytes.drain(..3);
    }
    // Valid UTF-8 is taken over without a second copy.
    String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

async fn read_head(mut resp: reqwest::Response, max: usize) -> reqwest::Result<HeadBuffer> {
    let mut head = HeadBuffer::new(max);
    while let Some(chunk) = resp.chunk().await? {
        if !head.push(&chunk) {
            break;
        }
    }
    Ok(head)
}

/// The text of a JSON response, or an error when it is over `MAX_JSON_BYTES`.
pub async fn read_json_body(resp: reqwest::Response) -> Result<String> {
    // A declared length over the cap is refused before anything is read.
    if resp
        .content_length()
        .is_some_and(|length| length > MAX_JSON_BYTES as u64)
    {
        return Err(too_large());
    }
    read_head(resp, MAX_JSON_BYTES).await?.into_json()
}

/// The text of a file response, or an error when it is over `max` bytes.
pub async fn read_file_body(resp: reqwest::Response, max: usize) -> Result<String> {
    read_head(resp, max)
        .await
        .map_err(|e| anyhow!("The download failed: {}", e.without_url()))?
        .into_file()
}

/// The start of an error response's body; empty when it cannot be read.
pub async fn read_error_body(resp: reqwest::Response) -> String {
    read_head(resp, MAX_ERROR_BYTES)
        .await
        .map(HeadBuffer::into_error_text)
        .unwrap_or_default()
}

/// The last `lines` lines of the log, under a marker when the read was capped.
pub fn last_lines(trace: Trace, lines: usize) -> String {
    if !trace.cut {
        return crate::gitlab::tail(&trace.text, lines);
    }
    // `tail` would count the skipped lines from the cap, not from the start of
    // the log, so only the marker is shown.
    let all: Vec<&str> = trace.text.lines().collect();
    let kept = &all[all.len().saturating_sub(lines)..];
    format!("{}\n{}", omitted_marker(), kept.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(max: usize, chunks: &[&[u8]]) -> Trace {
        let mut tail = TailBuffer::new(max);
        for chunk in chunks {
            tail.push(chunk);
            assert!(tail.bytes.len() <= max);
        }
        tail.finish()
    }

    fn trace(text: &str, cut: bool) -> Trace {
        Trace::of(text, cut)
    }

    #[test]
    fn the_whole_log_keeps_its_marker_when_narrowed() {
        assert_eq!(trace("a\nb\n", false).whole(|t| t), "a\nb\n");
        assert_eq!(
            trace("a\nb\n", true).whole(|t| &t[2..]),
            format!("{}\nb\n", omitted_marker())
        );
    }

    #[test]
    fn a_log_within_the_cap_is_kept_whole() {
        assert_eq!(run(16, &[b"one\n", b"two"]), trace("one\ntwo", false));
        assert_eq!(run(16, &[]), trace("", false));
        assert_eq!(run(7, &[b"one\n", b"two"]), trace("one\ntwo", false));
    }

    #[test]
    fn a_cut_inside_a_line_drops_the_rest_of_that_line() {
        let chunks: &[&[u8]] = &[b"first li", b"ne\nsecond\n", b"third\n"];
        assert_eq!(run(10, chunks), trace("third\n", true));
        // One chunk larger than the cap.
        assert_eq!(
            run(10, &[b"first line\nsecond\nthird\n"]),
            trace("third\n", true)
        );
    }

    #[test]
    fn a_cut_right_after_a_newline_keeps_the_whole_line() {
        assert_eq!(run(6, &[b"one\ntwo\nthree\n"]), trace("three\n", true));
        assert_eq!(run(6, &[b"one\n", b"three\n"]), trace("three\n", true));
    }

    #[test]
    fn a_cut_inside_a_character_starts_at_the_next_one() {
        // Each of these characters takes three bytes.
        let text = "日本語".as_bytes();
        for max in [4, 5] {
            assert_eq!(run(max, &[text]), trace("語", true));
        }
        assert_eq!(run(6, &[&text[..4], &text[4..]]), trace("本語", true));
    }

    #[test]
    fn a_log_without_a_newline_keeps_its_end() {
        assert_eq!(run(4, &[b"abc", b"defgh"]), trace("efgh", true));
        // A newline as the very last byte must not leave nothing.
        assert_eq!(run(4, &[b"abcdefgh\n"]), trace("fgh\n", true));
    }

    #[test]
    fn invalid_utf8_is_decoded_lossily() {
        assert_eq!(run(16, &[b"a\xffb"]), trace("a\u{fffd}b", false));
    }

    #[test]
    fn the_marker_names_the_cap() {
        assert_eq!(
            omitted_marker(),
            "[earlier output omitted: only the last 2 MiB of the log was read]"
        );
    }

    #[test]
    fn a_capped_log_starts_with_the_marker() {
        assert_eq!(
            last_lines(trace("a\nb\nc\n", true), 2),
            format!("{}\nb\nc", omitted_marker())
        );
        assert_eq!(
            last_lines(trace("a", true), 2),
            format!("{}\na", omitted_marker())
        );
        assert_eq!(last_lines(trace("a\nb", false), 2), "a\nb");
    }

    fn head(max: usize, chunks: &[&[u8]]) -> HeadBuffer {
        let mut head = HeadBuffer::new(max);
        for chunk in chunks {
            let more = head.push(chunk);
            assert!(head.bytes.len() <= max);
            assert!(head.bytes.capacity() <= max);
            if !more {
                break;
            }
        }
        head
    }

    const TOO_LARGE: &str = "The server's answer is too large (over 8 MiB).";

    #[test]
    fn a_json_body_up_to_the_cap_is_read_whole() {
        let under = head(8, &[b"[1,", b"2]"]).into_json().unwrap();
        assert_eq!(under, "[1,2]");
        let exact = head(5, &[b"[1,", b"2]", b""]).into_json().unwrap();
        assert_eq!(exact, "[1,2]");
    }

    #[test]
    fn a_json_body_over_the_cap_is_an_error() {
        let cases: [&[&[u8]]; 3] = [&[b"[1,2]"], &[b"[1,", b"2]"], &[b"[1,2", b"]"]];
        for chunks in cases {
            let error = head(4, chunks).into_json().unwrap_err();
            assert_eq!(error.to_string(), TOO_LARGE);
        }
    }

    #[test]
    fn a_json_body_is_decoded_like_response_text() {
        let text = head(16, &[b"\xef\xbb\xbf\"a\xff\""]).into_json().unwrap();
        assert_eq!(text, "\"a\u{fffd}\"");
    }

    #[test]
    fn an_error_body_keeps_its_start() {
        assert_eq!(head(8, &[b"bad ", b"gate"]).into_error_text(), "bad gate");
        assert_eq!(
            head(8, &[b"bad ", b"gateway"]).into_error_text(),
            "bad gate"
        );
    }

    #[test]
    fn an_error_body_cut_inside_a_character_drops_that_character() {
        // Each of these characters takes three bytes.
        let text = "日本語".as_bytes();
        for max in [4, 5] {
            assert_eq!(head(max, &[text]).into_error_text(), "日");
        }
        assert_eq!(head(6, &[&text[..4], &text[4..]]).into_error_text(), "日本");
    }

    #[test]
    fn an_endless_body_stops_at_the_cap() {
        let mut head = HeadBuffer::new(MAX_JSON_BYTES);
        let chunk = [b' '; 64 * 1024];
        let reads = std::iter::repeat(chunk)
            .take_while(|chunk| head.push(chunk))
            .count();
        assert_eq!(reads, MAX_JSON_BYTES / chunk.len());
        assert_eq!(head.bytes.len(), MAX_JSON_BYTES);
        assert_eq!(head.bytes.capacity(), MAX_JSON_BYTES);
        assert_eq!(head.into_json().unwrap_err().to_string(), TOO_LARGE);
    }

    #[test]
    fn a_file_over_its_cap_is_refused() {
        let file = |max, chunks: &[&[u8]]| {
            let mut head = HeadBuffer::new(max);
            for chunk in chunks {
                if !head.push(chunk) {
                    break;
                }
            }
            head.into_file().map_err(|e| e.to_string())
        };
        assert_eq!(file(6, &[b"one", b"two"]), Ok("onetwo".to_string()));
        assert_eq!(
            file(5, &[b"one", b"two"]),
            Err("The file is too large".to_string())
        );
    }
}
