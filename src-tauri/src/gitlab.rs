//! GitLab REST API v4 client.
//!
//! All HTTP traffic happens here, on the Rust side. The webview never sees
//! the token, and we don't have to deal with CORS.

use std::collections::BTreeMap;

use anyhow::{anyhow, Result};
use parking_lot::Mutex;
use reqwest::{Client, Response, StatusCode};
use serde::de::DeserializeOwned;
use serde::Deserialize;

use crate::http_limit::{
    read_error_body, read_file_body, read_json_body, read_trace, Trace, MAX_TRACE_BYTES,
};
use crate::http_policy::blocked_redirect;
use crate::providers::ChangedFiles;

const USER_AGENT: &str = concat!("vitaline/", env!("CARGO_PKG_VERSION"));
/// Number of jobs fetched per page. For pipelines with more than this, the
/// last page gets cut off; in practice 100 jobs is plenty.
const JOBS_PER_PAGE: u32 = 100;
/// Number of open merge requests fetched at once.
const MR_PER_PAGE: u32 = 20;
/// One page of a commit's diff, which carries the patches too; further files
/// are not asked for.
const DIFF_PER_PAGE: u32 = 50;
/// The most of `.gitlab-ci.yml` that is read; a job's block can be anywhere in
/// it, so this is far above what the prompt keeps.
const MAX_CI_FILE_BYTES: usize = 1024 * 1024;

pub struct Gitlab {
    http: Client,
    base: String,
    token: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ApiProject {
    pub name_with_namespace: String,
    pub web_url: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ApiUser {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ApiPipeline {
    pub id: u64,
    #[serde(rename = "ref", default)]
    pub git_ref: Option<String>,
    #[serde(default)]
    pub sha: Option<String>,
    pub status: String,
    #[serde(default)]
    pub source: Option<String>,
    pub web_url: String,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub duration: Option<f64>,
    #[serde(default)]
    pub user: Option<ApiUser>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ApiMergeRequest {
    pub iid: u64,
    pub title: String,
    #[serde(default)]
    pub author: Option<ApiUser>,
    #[serde(default)]
    pub source_branch: String,
    #[serde(default)]
    pub target_branch: String,
    pub web_url: String,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub draft: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ApiCommit {
    #[serde(default)]
    pub title: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ApiJob {
    pub id: u64,
    pub name: String,
    #[serde(default)]
    pub stage: String,
    pub status: String,
    #[serde(default)]
    pub allow_failure: bool,
    #[serde(default)]
    pub duration: Option<f64>,
    #[serde(default)]
    pub web_url: Option<String>,
    #[serde(default)]
    pub finished_at: Option<String>,
    #[serde(default)]
    pub commit: Option<ApiCommit>,
    /// Only populated for records coming from the `/bridges` endpoint.
    #[serde(default)]
    pub downstream_pipeline: Option<ApiDownstream>,
}

/// The downstream (child/multi-project) pipeline triggered by a bridge job.
#[derive(Debug, Clone, Deserialize)]
pub struct ApiDownstream {
    pub id: u64,
    pub status: String,
    #[serde(default)]
    pub web_url: Option<String>,
    #[serde(default, rename = "ref")]
    pub git_ref: Option<String>,
    /// The downstream pipeline can live in a different project (multi-project
    /// trigger); this numeric id is needed to fetch its jobs.
    #[serde(default)]
    pub project_id: Option<u64>,
}

impl Gitlab {
    pub fn new(http: Client, base: String, token: String) -> Self {
        Self {
            http,
            base: base.trim_end_matches('/').to_string(),
            token,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}/api/v4{}", self.base, path)
    }

    /// Since the project id is also accepted as a path ("group/project"), we
    /// URL-encode it in full; `/` -> `%2F`.
    fn pid(id: &str) -> String {
        urlencoding::encode(id).into_owned()
    }

    /// The token goes in `Authorization`, never in a custom header: reqwest
    /// drops only the standard ones when a redirect leaves the host.
    fn authorize(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        req.bearer_auth(&self.token)
            .header(reqwest::header::USER_AGENT, USER_AGENT)
    }

    async fn send(&self, req: reqwest::RequestBuilder) -> Result<Response> {
        let resp =
            self.authorize(req).send().await.map_err(|e| {
                anyhow!("Could not reach {}: {}", self.base, friendly_transport(&e))
            })?;
        check(resp).await
    }

    async fn get_json<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let resp = self.send(self.http.get(self.url(path))).await?;
        let body = read_json_body(resp).await?;
        serde_json::from_str(&body)
            .map_err(|e| anyhow!("Could not parse GitLab's response ({}): {}", path, e))
    }

    async fn post(&self, path: &str) -> Result<()> {
        self.send(self.http.post(self.url(path))).await?;
        Ok(())
    }

    /// Verifies the token and returns the username.
    pub async fn current_user(&self) -> Result<String> {
        let user: ApiUser = self.get_json("/user").await?;
        Ok(user
            .username
            .or(user.name)
            .unwrap_or_else(|| "(unnamed)".to_string()))
    }

    pub async fn project(&self, id: &str) -> Result<ApiProject> {
        self.get_json(&format!("/projects/{}", Self::pid(id))).await
    }

    /// Fetches the details of the given branch's pipeline (or the project's
    /// most recent one, if no branch is given).
    pub async fn latest_pipeline(
        &self,
        id: &str,
        git_ref: Option<&str>,
    ) -> Result<Option<ApiPipeline>> {
        let pid = Self::pid(id);

        if let Some(git_ref) = git_ref {
            // `pipelines/latest` returns full detail (duration, user) in one request.
            let path = format!(
                "/projects/{}/pipelines/latest?ref={}",
                pid,
                urlencoding::encode(git_ref)
            );
            return match self.get_json::<ApiPipeline>(&path).await {
                Ok(p) => Ok(Some(p)),
                // GitLab returns 403/404 if this branch has no pipeline at all.
                Err(e) if is_missing(&e) => Ok(None),
                Err(e) => Err(e),
            };
        }

        // No branch given: first find the most recent pipeline's id, then
        // fetch its detail (the list endpoint doesn't include duration/user).
        let list: Vec<ApiPipeline> = self
            .get_json(&format!(
                "/projects/{}/pipelines?per_page=1&order_by=id&sort=desc",
                pid
            ))
            .await?;
        let Some(head) = list.into_iter().next() else {
            return Ok(None);
        };
        match self
            .get_json::<ApiPipeline>(&format!("/projects/{}/pipelines/{}", pid, head.id))
            .await
        {
            Ok(p) => Ok(Some(p)),
            // If the detail fetch fails, the summary from the list is still useful.
            Err(_) => Ok(Some(head)),
        }
    }

    /// The pipeline's jobs, INCLUDING older retries (`include_retried=true`).
    ///
    /// Deliberate: a retried job gets a new, higher id. If we only fetched
    /// the current attempts, our heuristic for deriving stage order from job
    /// id would break -- a retried stage would jump to the end of the list.
    /// With older retries included, we have each job's FIRST attempt's id
    /// available, and the real flow order is preserved. Deduplication
    /// happens inside `group_stages`.
    pub async fn jobs(&self, id: &str, pipeline_id: u64) -> Result<Vec<ApiJob>> {
        self.get_json(&format!(
            "/projects/{}/pipelines/{}/jobs?per_page={}&include_retried=true",
            Self::pid(id),
            pipeline_id,
            JOBS_PER_PAGE
        ))
        .await
    }

    /// The pipeline's bridge (trigger) jobs and the downstream pipelines they trigger.
    ///
    /// NEEDED because `/pipelines/:id/jobs` never returns bridge jobs at
    /// all, so downstream/child pipelines used to be completely invisible in
    /// the UI. The returned records have the same shape as regular jobs, so
    /// they decode straight into `ApiJob` and get appended to the job list;
    /// the only difference is a populated `downstream_pipeline` field.
    pub async fn bridges(&self, id: &str, pipeline_id: u64) -> Result<Vec<ApiJob>> {
        self.get_json(&format!(
            "/projects/{}/pipelines/{}/bridges?per_page={}",
            Self::pid(id),
            pipeline_id,
            JOBS_PER_PAGE
        ))
        .await
    }

    /// The project's open merge requests, newest first.
    pub async fn open_merge_requests(&self, id: &str) -> Result<Vec<ApiMergeRequest>> {
        self.get_json(&format!(
            "/projects/{}/merge_requests?state=opened&order_by=created_at&sort=desc&per_page={}",
            Self::pid(id),
            MR_PER_PAGE
        ))
        .await
    }

    /// The first page of the paths the commit changed.
    pub async fn changed_files(&self, id: &str, sha: &str) -> Result<ChangedFiles> {
        let path = format!(
            "/projects/{}/repository/commits/{}/diff?per_page={}",
            Self::pid(id),
            sha,
            DIFF_PER_PAGE
        );
        // Not `get_json`: the paging header is needed too.
        let resp = self.send(self.http.get(self.url(&path))).await?;
        let next = resp.headers().get("x-next-page");
        let next = next.and_then(|v| v.to_str().ok()).unwrap_or_default();
        let next = next.to_string();
        let body = read_json_body(resp).await?;
        let diffs = serde_json::from_str(&body)
            .map_err(|e| anyhow!("Could not parse GitLab's response ({}): {}", path, e))?;
        Ok(changed_paths(diffs, &next))
    }

    /// The project's `ci_config_path`, empty when it has none.
    async fn ci_config_path(&self, id: &str) -> Result<String> {
        let path = format!("/projects/{}", Self::pid(id));
        let key = self.url(&path);
        if let Some(known) = CI_CONFIG_PATHS.lock().get(&key) {
            return Ok(known.clone());
        }
        let project: ApiProjectCi = self.get_json(&path).await?;
        let setting = project.ci_config_path.unwrap_or_default();
        CI_CONFIG_PATHS.lock().insert(key, setting.clone());
        Ok(setting)
    }

    /// The job's block of the project's CI file at the commit, or the whole
    /// file, labelled so, when no top-level key has the job's name. Files pulled in with
    /// `include:` are not followed, so a job defined there gets the file that
    /// includes it. The inner error says why the CI file is not fetched at all.
    pub async fn ci_job_definition(
        &self,
        id: &str,
        sha: &str,
        job: &str,
    ) -> Result<Result<String, String>> {
        let file = match ci_file(&self.ci_config_path(id).await?) {
            Ok(file) => file,
            Err(why) => return Ok(Err(why)),
        };
        let path = format!(
            "/projects/{}/repository/files/{}/raw?ref={}",
            Self::pid(id),
            urlencoding::encode(&file),
            sha
        );
        let resp = self
            .send(self.http.get(self.url(&path)))
            .await
            .map_err(
                |e| match e.downcast_ref::<ApiError>().map(|api| api.status) {
                    Some(404) => anyhow!("No {file} at this commit"),
                    _ => e,
                },
            )?;
        let text = read_file_body(resp, MAX_CI_FILE_BYTES).await?;
        Ok(Ok(definition(&text, job)))
    }

    pub async fn job_trace(&self, id: &str, job_id: u64) -> Result<Trace> {
        let path = format!("/projects/{}/jobs/{}/trace", Self::pid(id), job_id);
        // Asks only for the end of a finished log. One byte more than the cap,
        // so the reader can tell that something came before. A running job's
        // log ignores the header, and the reader caps that one itself.
        let range = format!("bytes=-{}", MAX_TRACE_BYTES + 1);
        let ranged = self
            .http
            .get(self.url(&path))
            .header(reqwest::header::RANGE, range);
        let answer = self.send(ranged).await;
        let retry = match &answer {
            Ok(resp) => needs_whole_log(
                resp.status(),
                resp.headers()
                    .get(reqwest::header::CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok()),
            ),
            Err(e) => e
                .downcast_ref::<ApiError>()
                .and_then(|e| StatusCode::from_u16(e.status).ok())
                .is_some_and(|status| needs_whole_log(status, None)),
        };
        let resp = if retry {
            self.send(self.http.get(self.url(&path))).await?
        } else {
            answer?
        };
        read_trace(resp).await
    }

    pub async fn retry_pipeline(&self, id: &str, pipeline_id: u64) -> Result<()> {
        self.post(&format!(
            "/projects/{}/pipelines/{}/retry",
            Self::pid(id),
            pipeline_id
        ))
        .await
    }

    pub async fn cancel_pipeline(&self, id: &str, pipeline_id: u64) -> Result<()> {
        self.post(&format!(
            "/projects/{}/pipelines/{}/cancel",
            Self::pid(id),
            pipeline_id
        ))
        .await
    }

    pub async fn retry_job(&self, id: &str, job_id: u64) -> Result<()> {
        self.post(&format!(
            "/projects/{}/jobs/{}/retry",
            Self::pid(id),
            job_id
        ))
        .await
    }

    pub async fn cancel_job(&self, id: &str, job_id: u64) -> Result<()> {
        self.post(&format!(
            "/projects/{}/jobs/{}/cancel",
            Self::pid(id),
            job_id
        ))
        .await
    }

    pub async fn play_job(&self, id: &str, job_id: u64) -> Result<()> {
        self.post(&format!("/projects/{}/jobs/{}/play", Self::pid(id), job_id))
            .await
    }
}

#[derive(Deserialize)]
struct ApiDiff {
    new_path: String,
    #[serde(default)]
    deleted_file: bool,
    #[serde(default)]
    renamed_file: bool,
}

/// Maps a commit diff and its `x-next-page` header, empty on the last page.
fn changed_paths(diffs: Vec<ApiDiff>, next_page: &str) -> ChangedFiles {
    let line = |d: ApiDiff| {
        let mark = match (d.deleted_file, d.renamed_file) {
            (true, _) => "D ",
            (_, true) => "R ",
            _ => "",
        };
        format!("{mark}{}", d.new_path)
    };
    ChangedFiles {
        more: !next_page.is_empty(),
        paths: diffs.into_iter().map(line).collect(),
    }
}

/// The job's block of the CI file, or the whole file under a line that says so.
fn definition(file: &str, job: &str) -> String {
    let block = job_block(file, job).or_else(|| job_block(file, base_name(job)?));
    match block {
        Some(block) => block,
        None if file.trim().is_empty() => file.to_string(),
        None => format!("# job not found; whole file\n{file}"),
    }
}

/// The key behind a generated job name: `test 2/3` (parallel) and
/// `test: [a, b]` (matrix) both come from `test`.
fn base_name(job: &str) -> Option<&str> {
    if let Some(head) = job.strip_suffix(']') {
        let (name, _) = head.rsplit_once(" [")?;
        return Some(name.strip_suffix(':').unwrap_or(name));
    }
    let (name, count) = job.rsplit_once(' ')?;
    let (n, of) = count.split_once('/')?;
    let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    (number(n) && number(of)).then_some(name)
}

/// The top-level block of the YAML file that is keyed `job`: its key line and
/// all up to the next top-level key. A line scan, not a YAML parser.
fn job_block(file: &str, job: &str) -> Option<String> {
    let mut lines = file.lines().skip_while(|l| top_level_key(l) != Some(job));
    let mut block = vec![lines.next()?];
    block.extend(lines.take_while(|l| !l.starts_with("---") && top_level_key(l).is_none()));
    // Blank lines and unindented comments at the end belong to what follows.
    while block
        .last()
        .is_some_and(|l| l.trim().is_empty() || l.starts_with('#'))
    {
        block.pop();
    }
    Some(block.join("\n") + "\n")
}

/// The key of a line that starts a top-level mapping entry, without quotes.
fn top_level_key(line: &str) -> Option<&str> {
    if line.starts_with([' ', '\t', '#', '-']) {
        return None;
    }
    // A `:` ends a key only before a space or the end of the line.
    let ends_key = |rest: &str| rest.is_empty() || rest.starts_with([' ', '\t']);
    if let Some(quote) = line.chars().next().filter(|c| matches!(c, '"' | '\'')) {
        let (key, rest) = line[1..].split_once(quote)?;
        let rest = rest.trim_start().strip_prefix(':')?;
        return ends_key(rest).then_some(key);
    }
    let (colon, _) = line
        .match_indices(':')
        .find(|(i, _)| ends_key(&line[i + 1..]))?;
    Some(line[..colon].trim_end())
}

/// Each project's `ci_config_path` setting, by API URL. Kept in memory for the
/// run, so a preview asks for it once; a changed setting needs a restart.
static CI_CONFIG_PATHS: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());

#[derive(Deserialize)]
struct ApiProjectCi {
    #[serde(default)]
    ci_config_path: Option<String>,
}

/// The repository path of the CI file for a `ci_config_path` setting, or why
/// it is not followed: it can name a file in another project or at a URL.
fn ci_file(setting: &str) -> Result<String, String> {
    let elsewhere = |shown: &str| Err(format!("CI file is in another project: {shown}"));
    if setting.contains("://") {
        // A URL may carry credentials; they are not shown. One that cannot be
        // parsed is not shown at all.
        let Ok(mut address) = reqwest::Url::parse(setting) else {
            return elsewhere("a URL");
        };
        let _ = address.set_username("");
        let _ = address.set_password(None);
        address.set_query(None);
        address.set_fragment(None);
        return elsewhere(address.as_str());
    }
    if setting.contains('@') {
        return elsewhere(setting.split('?').next().unwrap_or_default());
    }
    if setting.is_empty() {
        return Ok(".gitlab-ci.yml".to_string());
    }
    // Dot segments would be resolved away from the file's endpoint.
    if setting.split('/').any(|s| matches!(s, "" | "." | "..")) {
        return Err("The project's CI file path cannot be used".to_string());
    }
    Ok(setting.to_string())
}

/// An HTTP error returned by GitLab. The status code is kept so we can tell
/// "no pipeline on this branch" (404/403) apart from real errors.
#[derive(Debug)]
pub struct ApiError {
    pub status: u16,
    pub message: String,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ApiError {}

fn is_missing(err: &anyhow::Error) -> bool {
    err.downcast_ref::<ApiError>()
        .is_some_and(|e| e.status == 403 || e.status == 404)
}

/// Whether the answer to a suffix range request is unusable, so the log has to
/// be asked for again without `Range`.
fn needs_whole_log(status: StatusCode, content_range: Option<&str>) -> bool {
    match status {
        // An empty log has no range to give.
        StatusCode::RANGE_NOT_SATISFIABLE => true,
        // A part is only of use when it is the end of the log.
        StatusCode::PARTIAL_CONTENT => !content_range.is_some_and(reaches_the_end),
        _ => false,
    }
}

/// Whether a `Content-Range` of the form `bytes a-b/total` ends at the last byte.
fn reaches_the_end(content_range: &str) -> bool {
    let parse = || {
        let (range, total) = content_range.strip_prefix("bytes ")?.split_once('/')?;
        let (first, last) = range.split_once('-')?;
        let (first, last) = (first.parse::<u64>().ok()?, last.parse::<u64>().ok()?);
        let total = total.parse::<u64>().ok()?;
        Some(first <= last && last.checked_add(1) == Some(total))
    };
    parse().unwrap_or(false)
}

async fn check(resp: Response) -> Result<Response> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    if let Some(message) = blocked_redirect(&resp) {
        return Err(anyhow::Error::new(ApiError {
            status: status.as_u16(),
            message: format!("GitLab {}: {}", status.as_u16(), message),
        }));
    }

    let body = read_error_body(resp).await;
    let detail = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| {
            v.get("message")
                .or_else(|| v.get("error"))
                .or_else(|| v.get("error_description"))
                .map(|m| {
                    m.as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| m.to_string())
                })
        })
        .unwrap_or_else(|| body.chars().take(160).collect());

    let hint = match status {
        StatusCode::UNAUTHORIZED => " - token is invalid or expired",
        StatusCode::FORBIDDEN => " - token lacks permission (needs read_api/api scope)",
        StatusCode::NOT_FOUND => " - project/pipeline doesn't exist or the token can't see it",
        StatusCode::TOO_MANY_REQUESTS => " - GitLab rate limit; increase the refresh interval",
        _ => "",
    };

    Err(anyhow::Error::new(ApiError {
        status: status.as_u16(),
        message: format!("GitLab {}{}: {}", status.as_u16(), hint, detail),
    }))
}

fn friendly_transport(err: &reqwest::Error) -> String {
    if err.is_timeout() {
        "timed out".to_string()
    } else if err.is_connect() {
        "could not connect (check the address or VPN?)".to_string()
    } else {
        err.to_string()
    }
}

/// Returns the last `n` lines of the text.
pub(crate) fn tail(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() <= n {
        return text.to_string();
    }
    let skipped = lines.len() - n;
    let mut out = format!("… first {} lines skipped …\n", skipped);
    out.push_str(&lines[skipped..].join("\n"));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_text_stays_as_is() {
        assert_eq!(tail("a\nb", 5), "a\nb");
    }

    #[test]
    fn a_range_answer_is_used_only_when_it_ends_the_log() {
        let partial = StatusCode::PARTIAL_CONTENT;
        for good in ["bytes 9038-9237/9238", "bytes 0-132580/132581"] {
            assert!(!needs_whole_log(partial, Some(good)), "{good}");
        }
        for bad in [
            "bytes 0-199/9238",
            "bytes 9038-9237/*",
            "bytes */9238",
            "bytes 9237-9038/9238",
            "items 0-9/10",
            "bytes x-9/10",
            "bytes 0-18446744073709551615/0",
            "",
        ] {
            assert!(needs_whole_log(partial, Some(bad)), "{bad}");
        }
        assert!(needs_whole_log(partial, None));
        assert!(needs_whole_log(StatusCode::RANGE_NOT_SATISFIABLE, None));
        // A whole log, and real errors, are not asked for again.
        for status in [StatusCode::OK, StatusCode::NOT_FOUND] {
            assert!(!needs_whole_log(status, None), "{status}");
        }
    }

    #[test]
    fn long_text_is_truncated_to_tail() {
        let text = (1..=10)
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let out = tail(&text, 3);
        assert!(out.starts_with("… first 7 lines skipped …"));
        assert!(out.ends_with("8\n9\n10"));
    }

    #[test]
    fn the_token_goes_in_authorization_and_never_in_private_token() {
        let gitlab = Gitlab::new(Client::new(), "https://gitlab.com".into(), "t0ken".into());
        let request = gitlab
            .authorize(gitlab.http.get(gitlab.url("/user")))
            .build()
            .unwrap();
        let auth = &request.headers()[reqwest::header::AUTHORIZATION];
        assert_eq!(auth, "Bearer t0ken");
        assert!(auth.is_sensitive());
        assert!(!request.headers().contains_key("private-token"));
    }

    #[test]
    fn a_commit_diff_maps_to_its_paths() {
        // The shape of `repository/commits/:sha/diff`, anonymised.
        let body = r#"[
          {"diff":"@@ -1 +1 @@","collapsed":false,"too_large":false,"new_path":"src/a.rs",
           "old_path":"src/a.rs","a_mode":"100644","b_mode":"100644","new_file":false,
           "renamed_file":false,"deleted_file":false,"generated_file":null},
          {"diff":"","new_path":"docs/new.md","old_path":"docs/old.md","renamed_file":true},
          {"diff":"","new_path":"gone.txt","old_path":"gone.txt","deleted_file":true}
        ]"#;
        let files = changed_paths(serde_json::from_str(body).unwrap(), "");
        assert_eq!(files.paths, ["src/a.rs", "R docs/new.md", "D gone.txt"]);
        assert!(!files.more);
        assert!(changed_paths(serde_json::from_str(body).unwrap(), "2").more);
    }

    #[test]
    fn a_job_block_runs_to_the_next_top_level_key() {
        let file = "stages: [test]\n\nunit tests:\n  script:\n    - cargo test\n\n# end\n\n\
                    \"lint: all\": &l\n  script: [x]\n'e2e':\n  stage: test\n";
        assert_eq!(
            job_block(file, "unit tests").unwrap(),
            "unit tests:\n  script:\n    - cargo test\n"
        );
        assert_eq!(
            job_block(file, "lint: all").unwrap(),
            "\"lint: all\": &l\n  script: [x]\n"
        );
        assert_eq!(job_block(file, "e2e").unwrap(), "'e2e':\n  stage: test\n");
        assert_eq!(job_block(file, "stages").unwrap(), "stages: [test]\n");
        for missing in ["deploy", "script", "lint"] {
            assert_eq!(job_block(file, missing), None, "{missing}");
        }
        // A colon without a space is part of the name.
        let file = "test:unit:\r\n  script: x\r\n---\r\nother: 1\r\n";
        assert_eq!(
            job_block(file, "test:unit").unwrap(),
            "test:unit:\n  script: x\n"
        );
    }

    #[test]
    fn the_ci_file_path_comes_from_the_project_setting() {
        // `projects/:id`, cut to the setting.
        for (body, path) in [
            (r#"{"id":1}"#, ".gitlab-ci.yml"),
            (r#"{"ci_config_path":null}"#, ".gitlab-ci.yml"),
            (r#"{"ci_config_path":""}"#, ".gitlab-ci.yml"),
            (
                r#"{"ci_config_path":".gitlab/.gitlab-ci.yml"}"#,
                ".gitlab/.gitlab-ci.yml",
            ),
        ] {
            let project: ApiProjectCi = serde_json::from_str(body).unwrap();
            let setting = project.ci_config_path.unwrap_or_default();
            assert_eq!(ci_file(&setting), Ok(path.to_string()), "{body}");
        }
        for (setting, shown) in [
            ("ci.yml@group/other", "ci.yml@group/other"),
            ("ci.yml@group/other:main", "ci.yml@group/other:main"),
            ("https://example.com/ci.yml", "https://example.com/ci.yml"),
            // Nothing secret from a URL is shown, whatever the scheme's case.
            (
                "https://user:pw@example.com/ci.yml?token=abc#f",
                "https://example.com/ci.yml",
            ),
            (
                "HTTPS://user:pw@example.com/ci.yml",
                "https://example.com/ci.yml",
            ),
            (
                "Https://example.com/ci.yml?private_token=abc",
                "https://example.com/ci.yml",
            ),
            (
                "ftp://user:pw@example.com/ci.yml",
                "ftp://example.com/ci.yml",
            ),
            ("https://user:pw@[bad/ci.yml", "a URL"),
            ("ci.yml@group/other?private_token=abc", "ci.yml@group/other"),
        ] {
            let why = format!("CI file is in another project: {shown}");
            assert_eq!(ci_file(setting), Err(why), "{setting}");
        }
    }

    #[test]
    fn a_ci_path_with_dot_or_empty_segments_is_refused() {
        for bad in [".", "..", "a/../b", "./ci.yml", "/ci.yml", "a//b", "ci/"] {
            let why = "The project's CI file path cannot be used".to_string();
            assert_eq!(ci_file(bad), Err(why), "{bad}");
        }
        assert!(ci_file(".gitlab/..ci.yml").is_ok());
    }

    #[test]
    fn parallel_and_matrix_jobs_find_their_block() {
        let file = "test:\n  parallel: 3\n\"deploy: [x]\":\n  stage: d\ndeploy:\n  stage: e\n";
        let test = "test:\n  parallel: 3\n";
        for name in ["test", "test 2/3", "test: [aws, eu]", "test [aws]"] {
            assert_eq!(definition(file, name), test, "{name}");
        }
        // A job really named like that wins.
        assert_eq!(
            definition(file, "deploy: [x]"),
            "\"deploy: [x]\":\n  stage: d\n"
        );
    }

    #[test]
    fn the_whole_file_says_that_the_job_was_not_found() {
        let file = "other:\n  stage: x\n";
        for name in ["build", "build 1/2", "other 1/x"] {
            let whole = format!("# job not found; whole file\n{file}");
            assert_eq!(definition(file, name), whole, "{name}");
        }
        assert_eq!(definition(" \n", "build"), " \n");
    }

    #[test]
    fn project_path_is_encoded() {
        assert_eq!(Gitlab::pid("group/sub/project"), "group%2Fsub%2Fproject");
        assert_eq!(Gitlab::pid("12345"), "12345");
    }
}
