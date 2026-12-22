//! Where a provider request may be redirected to.
//!
//! Every request carries a token. reqwest drops `Authorization` when the host
//! or port changes, but not other headers, and by default it follows a redirect
//! from https to http. This module decides which redirects are followed at all.
//!
//! There are two clients. The shared one, for every API request and everything
//! GitLab does, stays on the same host. `log_client` is only for the GitHub and
//! Azure job log requests, whose logs can be stored on another host.

use std::fmt;
use std::net::IpAddr;
use std::sync::OnceLock;
use std::time::Duration;

use reqwest::{redirect, Response, Url};

/// Redirects followed for one request.
const MAX_REDIRECTS: usize = 5;

/// The tests' servers speak plain http. No other build allows it.
const ALLOW_LOOPBACK_HTTP: bool = cfg!(test);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Follow,
    Stop,
}

/// Whether the redirect from `from` to `to` is followed.
pub fn decide(from: &Url, to: &Url) -> Verdict {
    let web = matches!(to.scheme(), "http" | "https");
    let downgrade = from.scheme() == "https" && to.scheme() != "https";
    let same_host = from.host_str() == to.host_str()
        && from.port_or_known_default() == to.port_or_known_default();
    if web && !downgrade && same_host {
        Verdict::Follow
    } else {
        Verdict::Stop
    }
}

/// Whether a job log request, redirected through `previous`, goes on to `to`.
/// Besides the strict same-host rule it may move to any host, as long as every
/// URL of the chain is https.
fn log_follows(previous: &[Url], to: &Url, loopback_http: bool) -> bool {
    let secure = |url: &Url| {
        url.scheme() == "https" || (loopback_http && url.scheme() == "http" && is_loopback(url))
    };
    previous.last().is_some_and(|from| {
        decide(from, to) == Verdict::Follow || (previous.iter().all(secure) && secure(to))
    })
}

fn is_loopback(url: &Url) -> bool {
    url.host_str()
        .and_then(|host| host.parse::<IpAddr>().ok())
        .is_some_and(|ip| ip.is_loopback())
}

/// The settings both HTTP clients share.
pub fn client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .connect_timeout(Duration::from_secs(8))
}

/// The client for GitHub and Azure job log requests, and for nothing else:
/// choosing it is what marks a request as one. GitLab never uses it.
pub fn log_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        let builder = client_builder()
            .redirect(log_redirect_policy())
            // The other host has no use for the API address of the log.
            .referer(false);
        #[cfg(test)]
        let builder = builder.no_proxy();
        // The shared client was built with the same TLS setup at startup.
        builder
            .build()
            .expect("Failed to build the log HTTP client")
    })
}

/// The redirect policy of the shared HTTP client. A stopped redirect comes back
/// as its 3xx response, which `blocked_redirect` turns into an error.
pub fn redirect_policy() -> redirect::Policy {
    policy(|previous, to| {
        previous
            .last()
            .is_some_and(|from| decide(from, to) == Verdict::Follow)
    })
}

fn log_redirect_policy() -> redirect::Policy {
    policy(|previous, to| log_follows(previous, to, ALLOW_LOOPBACK_HTTP))
}

/// Whether following would hand the token to another host. reqwest restores the
/// first request's headers on every hop and drops `Authorization` only when the
/// host or port differs from the hop before. So a second request in a row to
/// the same other host would carry it.
fn returns_token(previous: &[Url], to: &Url) -> bool {
    let same = |other: Option<&Url>| {
        other.is_some_and(|url| {
            url.host_str() == to.host_str()
                && url.port_or_known_default() == to.port_or_known_default()
        })
    };
    same(previous.last()) && !same(previous.first())
}

/// The stop for `returns_token`. It is an error, not a plain stop, because the
/// last response alone does not show why it was not followed.
#[derive(Debug)]
struct TokenWouldReturn;

impl fmt::Display for TokenWouldReturn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "the log storage redirected to itself, which would send it your token; \
             open the log in the browser.",
        )
    }
}

impl std::error::Error for TokenWouldReturn {}

/// The user-facing text when a request failed because a hop would have carried
/// the token to another host. Only `log_client` leaves the first host.
pub fn refused_hop(err: &reqwest::Error) -> Option<String> {
    std::iter::successors(std::error::Error::source(err), |e| e.source())
        .find_map(|e| e.downcast_ref::<TokenWouldReturn>())
        .map(ToString::to_string)
}

/// A policy that follows what `allowed` accepts, up to the hop limit and as long
/// as the token stays on the first host.
fn policy(allowed: fn(&[Url], &Url) -> bool) -> redirect::Policy {
    redirect::Policy::custom(move |attempt| {
        // `previous` holds every URL requested so far, the first one included.
        let previous = attempt.previous();
        let to = attempt.url();
        if returns_token(previous, to) {
            attempt.error(TokenWouldReturn)
        } else if previous.len() <= MAX_REDIRECTS && allowed(previous, to) {
            attempt.follow()
        } else {
            attempt.stop()
        }
    })
}

/// The user-facing text for a redirect that was not followed, or `None` when
/// `resp` is not one. It names the target's origin only: the path and query of
/// a redirect target can be a signed URL. For the same reason the caller must
/// not show the body of such a response.
pub fn blocked_redirect(resp: &Response) -> Option<String> {
    if !resp.status().is_redirection() {
        return None;
    }
    let target = resp
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| resp.url().join(v).ok());
    Some(refusal(resp.url(), target.as_ref()))
}

/// Why the redirect from `from` to `target` was not followed.
fn refusal(from: &Url, target: Option<&Url>) -> String {
    // The policy stops at an allowed redirect only at the hop limit.
    if target.is_some_and(|to| decide(from, to) == Verdict::Follow) {
        return "too many redirects from the server.".to_string();
    }
    if is_job_log(from) {
        return "the job log is stored on another host; open it in the browser.".to_string();
    }
    let target = target
        .filter(|url| matches!(url.scheme(), "http" | "https"))
        .map(|url| url.origin().ascii_serialization())
        .unwrap_or_else(|| "another address".to_string());
    format!(
        "the server redirected to {target}, which is not followed to protect your token. \
         Check the server address in Settings."
    )
}

/// Whether `url` is one of the three providers' job log requests.
fn is_job_log(url: &Url) -> bool {
    let path = url.path();
    (path.contains("/jobs/") && path.ends_with("/trace"))
        || (path.contains("/actions/jobs/") && path.ends_with("/logs"))
        || (path.contains("/_apis/build/builds/") && path.contains("/logs/"))
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    use super::*;
    use crate::azure::Azure;
    use crate::github::Github;
    use crate::gitlab::Gitlab;

    #[test]
    fn a_redirect_is_followed_only_to_the_same_host_and_never_down_to_http() {
        use Verdict::{Follow, Stop};
        let gl = "https://gitlab.example.com/api/v4/user";
        let gh = "https://api.github.com/repos/o/r/actions/jobs/1/logs";
        let blob = "https://productionresultssa2.blob.core.windows.net/x?sig=s";
        for (from, to, expected) in [
            (gl, "https://gitlab.example.com/moved", Follow),
            (gl, "https://gitlab.example.com:443/moved", Follow),
            (gl, "https://sso.example.com/login", Stop),
            (gl, "https://gitlab.example.com.evil.test/", Stop),
            (gl, "http://gitlab.example.com/moved", Stop),
            (gl, "http://gitlab.example.com:443/moved", Stop),
            (gl, "https://gitlab.example.com:8443/moved", Stop),
            ("http://gl.test/a", "http://gl.test/b", Follow),
            ("http://gl.test/a", "https://gl.test/a", Stop),
            ("https://dev.azure.com/o", "http://dev.azure.com/o", Stop),
            ("http://h:8080/a", "https://h:8080/a", Follow),
            ("http://h/a", "ftp://h:80/a", Stop),
            (gh, blob, Stop),
        ] {
            let verdict = decide(&Url::parse(from).unwrap(), &Url::parse(to).unwrap());
            assert_eq!(verdict, expected, "{from} -> {to}");
        }
    }

    #[test]
    fn a_hop_is_refused_only_when_it_would_carry_the_token_to_another_host() {
        let (a, b, c) = ("https://a.test/", "https://b.test/", "https://c.test/");
        let (b1, b2) = ("https://b.test:8001/", "https://b.test:8002/");
        for (previous, to, expected) in [
            (vec![a], a, false),
            (vec![a], b, false),
            (vec![a, b], b, true),
            (vec![a, b, c], c, true),
            (vec![a, b, c], b, false),
            (vec![a, b], a, false),
            (vec![a, b, a], a, false),
            (vec![a, b1], b2, false),
            (vec![a, b1, b2], b1, false),
            (vec![a, b1, b2], b2, true),
        ] {
            let urls: Vec<Url> = previous.iter().map(|u| Url::parse(u).unwrap()).collect();
            let refused = returns_token(&urls, &Url::parse(to).unwrap());
            assert_eq!(refused, expected, "{previous:?} -> {to}");
        }
    }

    #[test]
    fn the_refusal_says_what_the_user_can_do() {
        let elsewhere = "https://logs.example.com/x?sig=secret";
        let same = "https://gl.test/next";
        for (from, to, expected) in [
            ("https://gl.test/api/v4/user", same, "too many redirects"),
            (
                "https://gl.test/api/v4/projects/1/jobs/2/trace",
                elsewhere,
                "job log",
            ),
            (
                "https://api.github.com/repos/o/r/actions/jobs/1/logs",
                elsewhere,
                "job log",
            ),
            (
                "https://dev.azure.com/o/p/_apis/build/builds/1/logs/2",
                elsewhere,
                "job log",
            ),
            ("https://api.github.com/repos/o/logs", elsewhere, "Settings"),
            (
                "https://gl.test/api/v4/user",
                elsewhere,
                "https://logs.example.com,",
            ),
        ] {
            let from = Url::parse(from).unwrap();
            let message = refusal(&from, Some(&Url::parse(to).unwrap()));
            assert!(message.contains(expected), "{from} -> {to}: {message}");
            assert!(!message.contains("secret"), "{message}");
        }
        let from = Url::parse("https://gl.test/api/v4/user").unwrap();
        assert!(refusal(&from, None).contains("another address"));
    }

    /// Answers one request with `response` and returns what was received.
    fn serve_once(listener: TcpListener, response: String) -> std::thread::JoinHandle<String> {
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut chunk = [0u8; 1024];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut chunk).unwrap();
                if n == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..n]);
            }
            stream.write_all(response.as_bytes()).unwrap();
            String::from_utf8_lossy(&request).to_lowercase()
        })
    }

    #[test]
    fn a_log_redirect_leaves_the_host_only_over_https() {
        let api = "https://ghes.example.com/api/v3/repos/o/r/actions/jobs/1/logs";
        let s3 = "https://s3.example.com/x?sig=s";
        let gh = "https://api.github.com/repos/o/r/actions/jobs/1/logs";
        let blob = "https://productionresultssa2.blob.core.windows.net/x?sig=s";
        for (previous, to, expected) in [
            (vec![gh], blob, true),
            (vec![api], s3, true),
            (vec![api], "https://minio.example.com:9000/x", true),
            (vec![api, s3], "https://other.example.com/x", true),
            (vec![api], "http://s3.example.com/x", false),
            (vec![api], "http://127.0.0.1:9000/x", false),
            (vec![api], "ftp://s3.example.com/x", false),
            (vec![api, s3], "http://s3.example.com/x", false),
            (vec!["http://ghes.test/logs"], s3, false),
            (
                vec!["http://ghes.test/logs", "http://ghes.test/b"],
                s3,
                false,
            ),
            (vec!["http://127.0.0.1:1/logs"], s3, false),
            (vec!["http://ghes.test/logs"], "http://ghes.test/b", true),
        ] {
            let urls: Vec<Url> = previous.iter().map(|u| Url::parse(u).unwrap()).collect();
            let followed = log_follows(&urls, &Url::parse(to).unwrap(), false);
            assert_eq!(followed, expected, "{previous:?} -> {to}");
        }
    }

    fn listen() -> (TcpListener, String) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        (listener, base)
    }

    fn found(location: &str) -> String {
        format!(
            "HTTP/1.1 302 Found\r\nLocation: {location}\r\n\
             Content-Length: 0\r\nConnection: close\r\n\r\n"
        )
    }

    fn ok(body: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    fn assert_not_contacted(listener: &TcpListener) {
        listener.set_nonblocking(true).unwrap();
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock,
            "the redirect target must not be contacted"
        );
    }

    fn api_client() -> reqwest::Client {
        client_builder()
            .redirect(redirect_policy())
            .no_proxy()
            .build()
            .unwrap()
    }

    /// Runs one job log request whose answer is a redirect to a second server,
    /// and returns the log and what each server received.
    fn log_through_redirect<F>(fetch: impl FnOnce(String) -> F) -> (String, String, String)
    where
        F: std::future::Future<Output = anyhow::Result<crate::http_limit::Trace>>,
    {
        let (first, base) = listen();
        let (second, store) = listen();
        let api = serve_once(first, found(&format!("{store}/log?sig=secret")));
        let storage = serve_once(second, ok("the log line"));
        let trace = tauri::async_runtime::block_on(fetch(base)).unwrap();
        let log = trace.whole(|text| text);
        (log, api.join().unwrap(), storage.join().unwrap())
    }

    #[test]
    fn a_github_log_is_read_from_another_host_without_the_token() {
        let (log, api, storage) = log_through_redirect(|base| async move {
            Github::new(api_client(), base, "t0ken".into())
                .job_trace("o/r", 1)
                .await
        });
        assert_eq!(log, "the log line");
        assert!(api.contains("authorization: bearer t0ken"));
        assert!(!storage.contains("authorization"), "{storage}");
        assert!(!storage.contains("referer"), "{storage}");
    }

    #[test]
    fn an_azure_log_is_read_from_another_host_without_the_token() {
        let (log, api, storage) = log_through_redirect(|base| async move {
            Azure::new(api_client(), base, "t0ken".into())
                .job_trace("p", 1, 2)
                .await
        });
        assert_eq!(log, "the log line");
        assert!(api.contains("authorization: basic "));
        assert!(!storage.contains("authorization"), "{storage}");
        assert!(!storage.contains("referer"), "{storage}");
    }

    #[test]
    fn a_later_hop_never_gets_the_token_back() {
        let (first, base) = listen();
        let (second, store) = listen();
        let (third, mirror) = listen();
        let hops = [
            serve_once(first, found(&format!("{store}/a"))),
            serve_once(second, found(&format!("{mirror}/b"))),
            serve_once(third, ok("the log line")),
        ];
        let github = Github::new(api_client(), base, "t0ken".into());
        tauri::async_runtime::block_on(github.job_trace("o/r", 1)).unwrap();
        let received: Vec<String> = hops.map(|h| h.join().unwrap()).into();
        assert!(received[1..].iter().all(|r| !r.contains("authorization")));

        // reqwest would put the token back on a second request to the same
        // other host, so that hop is not made.
        let (first, base) = listen();
        let (second, store) = listen();
        let api = serve_once(first, found(&format!("{store}/a")));
        let again = second.try_clone().unwrap();
        let storage = serve_once(second, found(&format!("{store}/b")));
        let github = Github::new(api_client(), base, "t0ken".into());
        let result =
            std::thread::spawn(move || tauri::async_runtime::block_on(github.job_trace("o/r", 1)));
        api.join().unwrap();
        storage.join().unwrap();
        again.set_nonblocking(true).unwrap();
        while !result.is_finished() {
            if let Ok((mut stream, _)) = again.accept() {
                stream.set_nonblocking(false).unwrap();
                let mut buffer = [0u8; 4096];
                let n = stream.read(&mut buffer).unwrap();
                let request = String::from_utf8_lossy(&buffer[..n]).to_lowercase();
                panic!("requested again: {request}");
            }
            std::thread::yield_now();
        }
        let message = result.join().unwrap().unwrap_err().to_string();
        assert!(message.contains("would send it your token"), "{message}");
        assert!(!message.contains("127.0.0.1:"), "{message}");
    }

    #[test]
    fn api_requests_and_gitlab_logs_stay_on_their_host() {
        type Call = fn(String) -> anyhow::Result<()>;
        let calls: [Call; 3] = [
            |base| {
                let github = Github::new(api_client(), base, "t0ken".into());
                tauri::async_runtime::block_on(github.current_user()).map(drop)
            },
            |base| {
                let azure = Azure::new(api_client(), base, "t0ken".into());
                tauri::async_runtime::block_on(azure.current_user()).map(drop)
            },
            |base| {
                let gitlab = Gitlab::new(api_client(), base, "t0ken".into());
                tauri::async_runtime::block_on(gitlab.job_trace("1", 2)).map(drop)
            },
        ];
        for call in calls {
            let (first, base) = listen();
            let (other, store) = listen();
            let api = serve_once(first, found(&format!("{store}/x?sig=secret")));
            let message = call(base).unwrap_err().to_string();
            api.join().unwrap();
            assert!(!message.contains("secret"), "{message}");
            assert_not_contacted(&other);
        }
    }

    #[test]
    fn a_cross_host_redirect_is_not_requested_and_its_query_is_not_shown() {
        let first = TcpListener::bind("127.0.0.1:0").unwrap();
        let other = TcpListener::bind("127.0.0.1:0").unwrap();
        other.set_nonblocking(true).unwrap();
        let url = format!("http://{}/api/v4/user", first.local_addr().unwrap());
        let target = format!(
            "http://localhost:{}/signed?sig=secret",
            other.local_addr().unwrap().port()
        );
        let server = serve_once(
            first,
            format!(
                "HTTP/1.1 302 Found\r\nLocation: {target}\r\n\
                 Content-Length: 0\r\nConnection: close\r\n\r\n"
            ),
        );
        let client = reqwest::Client::builder()
            .redirect(redirect_policy())
            .no_proxy()
            // A followed redirect would wait forever on the second listener.
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .unwrap();

        let resp = tauri::async_runtime::block_on(async {
            client.get(url).bearer_auth("t0ken").send().await
        })
        .unwrap();

        assert_eq!(resp.status(), 302);
        let message = blocked_redirect(&resp).unwrap();
        assert!(message.contains("http://localhost:"), "{message}");
        assert!(!message.contains("secret"), "{message}");
        assert!(!message.contains("signed"), "{message}");
        assert!(server
            .join()
            .unwrap()
            .contains("authorization: bearer t0ken"));
        assert_eq!(
            other.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock,
            "the redirect target must not be contacted"
        );
    }
}
