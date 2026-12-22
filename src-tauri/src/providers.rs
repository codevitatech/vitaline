//! Provider dispatch layer.
//!
//! Each provider lives in its own module (gitlab, github, azure) and all of
//! them produce the same canonical model (PipelineInfo / MergeRequestInfo).
//! This module builds the right client and routes the call to it.
//! Unsupported operations return a user-facing error message explaining
//! which provider doesn't support the requested action.

use std::collections::HashMap;
use std::future::Future;
use std::time::Duration;

use anyhow::{anyhow, Result};

use crate::azure::Azure;
use crate::github::Github;
use crate::gitlab::{ApiJob, Gitlab};
use crate::http_limit::Trace;
use crate::model::{
    aggregate, DownstreamInfo, JobInfo, MergeRequestInfo, PipelineInfo, ProviderKind, StageInfo,
};
use crate::state::AppState;

pub enum Client {
    Gitlab(Gitlab),
    Github(Github),
    Azure(Azure),
}

/// Client ready for the given provider. Returns a user-facing error if
/// there's no token, or (for Azure) the org URL is missing.
pub fn client_for(state: &AppState, kind: ProviderKind) -> Result<Client, String> {
    let token = state
        .tokens
        .read()
        .get(&kind)
        .cloned()
        .ok_or_else(|| format!("Enter a token for {} in Settings first.", kind.label()))?;
    let config = state.config.read().clone();

    Ok(match kind {
        ProviderKind::Gitlab => {
            Client::Gitlab(Gitlab::new(state.http.clone(), config.gitlab_url, token))
        }
        ProviderKind::Github => {
            Client::Github(Github::new(state.http.clone(), config.github_url, token))
        }
        ProviderKind::Azure => {
            if config.azure_org_url.trim().is_empty() {
                return Err("Enter the organization URL for Azure in Settings first \
                     (https://dev.azure.com/organization)."
                    .to_string());
            }
            Client::Azure(Azure::new(state.http.clone(), config.azure_org_url, token))
        }
    })
}

impl Client {
    pub async fn current_user(&self) -> Result<String> {
        match self {
            Client::Gitlab(c) => c.current_user().await,
            Client::Github(c) => c.current_user().await,
            Client::Azure(c) => c.current_user().await,
        }
    }

    /// Latest pipeline + stage/job breakdown + open MR/PR list.
    pub async fn fetch(
        &self,
        id: &str,
        git_ref: Option<&str>,
        watch_mrs: bool,
    ) -> Result<(Option<PipelineInfo>, Vec<MergeRequestInfo>)> {
        match self {
            Client::Gitlab(c) => fetch_gitlab(c, id, git_ref, watch_mrs).await,
            Client::Github(c) => c.fetch(id, git_ref, watch_mrs).await,
            Client::Azure(c) => c.fetch(id, git_ref, watch_mrs).await,
        }
    }

    pub async fn retry_pipeline(&self, id: &str, pipeline_id: u64) -> Result<()> {
        match self {
            Client::Gitlab(c) => c.retry_pipeline(id, pipeline_id).await,
            Client::Github(c) => c.rerun(id, pipeline_id).await,
            Client::Azure(c) => c.retry(id, pipeline_id).await,
        }
    }

    pub async fn cancel_pipeline(&self, id: &str, pipeline_id: u64) -> Result<()> {
        match self {
            Client::Gitlab(c) => c.cancel_pipeline(id, pipeline_id).await,
            Client::Github(c) => c.cancel(id, pipeline_id).await,
            Client::Azure(c) => c.cancel(id, pipeline_id).await,
        }
    }

    pub async fn retry_job(&self, id: &str, job_id: u64) -> Result<()> {
        match self {
            Client::Gitlab(c) => c.retry_job(id, job_id).await,
            Client::Github(c) => c.rerun_job(id, job_id).await,
            Client::Azure(_) => Err(unsupported("Azure DevOps", "retrying a single job")),
        }
    }

    pub async fn cancel_job(&self, id: &str, job_id: u64) -> Result<()> {
        match self {
            Client::Gitlab(c) => c.cancel_job(id, job_id).await,
            Client::Github(_) => Err(unsupported("GitHub", "canceling a single job")),
            Client::Azure(_) => Err(unsupported("Azure DevOps", "canceling a single job")),
        }
    }

    pub async fn play_job(&self, id: &str, job_id: u64) -> Result<()> {
        match self {
            Client::Gitlab(c) => c.play_job(id, job_id).await,
            Client::Github(_) => Err(unsupported("GitHub", "manually starting a job")),
            Client::Azure(_) => Err(unsupported("Azure DevOps", "manually starting a job")),
        }
    }

    /// Fetches the changed files and the job's CI definition of the commit
    /// `sha`, at once and with a short timeout: one request each, plus one for
    /// a GitLab project's CI file path the first time.
    /// Never fails as a whole: a section that cannot be had says why.
    pub async fn prompt_sections(&self, id: &str, sha: &str, job: &str) -> PromptSections {
        if !is_sha(sha) {
            let why = "The pipeline has no commit".to_string();
            return PromptSections {
                ci_definition: Err(why.clone()),
                changed_files: Err(why),
            };
        }
        let (ci_definition, changed_files) = tokio::join!(
            async {
                match self {
                    Client::Gitlab(c) => {
                        within_timeout("CI job definition", c.ci_job_definition(id, sha, job))
                            .await
                            .and_then(|fetched| fetched)
                    }
                    Client::Github(_) => Err(not_available("GitHub")),
                    Client::Azure(_) => Err(not_available("Azure DevOps")),
                }
            },
            async {
                let files = match self {
                    Client::Gitlab(c) => {
                        within_timeout("Changed files", c.changed_files(id, sha)).await
                    }
                    Client::Github(c) => {
                        within_timeout("Changed files", c.changed_files(id, sha)).await
                    }
                    // The build's changes list commits, not files.
                    Client::Azure(_) => Err(not_available("Azure DevOps")),
                };
                files.map(ChangedFiles::into_lines)
            }
        );
        PromptSections {
            ci_definition,
            changed_files,
        }
    }

    /// The whole kept log; the caller decides how much of it to show.
    pub async fn job_trace(&self, id: &str, pipeline_id: u64, job_id: u64) -> Result<Trace> {
        match self {
            Client::Gitlab(c) => c.job_trace(id, job_id).await,
            Client::Github(c) => c.job_trace(id, job_id).await,
            Client::Azure(c) => c.job_trace(id, pipeline_id, job_id).await,
        }
    }
}

fn unsupported(provider: &str, what: &str) -> anyhow::Error {
    anyhow!("The {provider} API doesn't support {what}.")
}

// --------------------------------------------------------- prompt sections --

/// The preview opens without a section rather than wait longer than this.
const SECTION_TIMEOUT: Duration = Duration::from_secs(6);
/// The most changed paths a prompt lists.
const MAX_CHANGED_FILES: usize = 300;

/// The paths a commit changed, as far as one request lists them.
#[derive(Debug, PartialEq)]
pub struct ChangedFiles {
    pub paths: Vec<String>,
    /// The provider may have more than `paths`.
    pub more: bool,
}

impl ChangedFiles {
    /// The lines of the prompt section: the paths, then what was left out.
    pub fn into_lines(self) -> Vec<String> {
        let mut lines = self.paths;
        let left = lines.len().saturating_sub(MAX_CHANGED_FILES);
        lines.truncate(MAX_CHANGED_FILES);
        if self.more {
            // One request does not say how many there are.
            lines.push("…and more".to_string());
        } else if left > 0 {
            lines.push(format!("…and {left} more"));
        }
        lines
    }
}

/// What the preview's two fetched sections got: the data, or why there is none.
pub struct PromptSections {
    pub ci_definition: Result<String, String>,
    pub changed_files: Result<Vec<String>, String>,
}

/// Runs one section fetch; a failure or a slow answer becomes the text its
/// disabled chip shows.
async fn within_timeout<T>(
    what: &str,
    fetch: impl Future<Output = Result<T>>,
) -> Result<T, String> {
    let why = match tokio::time::timeout(SECTION_TIMEOUT, fetch).await {
        Ok(Ok(data)) => return Ok(data),
        Ok(Err(err)) => err.to_string(),
        Err(_) => "timed out".to_string(),
    };
    let text = format!("{what} could not be fetched: {why}");
    crate::log::line(&text);
    Err(text)
}

fn not_available(provider: &str) -> String {
    format!("Not available for {provider}")
}

/// A commit SHA from a server goes into a request path only when it is one.
fn is_sha(sha: &str) -> bool {
    (7..=64).contains(&sha.len()) && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

// ------------------------------------------------------------------ gitlab --

/// Combines GitLab's multi-endpoint shape (project + pipeline + jobs + MRs)
/// into a single fetch. The other providers do this within their own module.
async fn fetch_gitlab(
    gitlab: &Gitlab,
    id: &str,
    git_ref: Option<&str>,
    watch_mrs: bool,
) -> Result<(Option<PipelineInfo>, Vec<MergeRequestInfo>)> {
    let meta = gitlab.project(id).await?;

    // If the MR list can't be fetched, show the pipeline anyway; MRs are secondary info.
    let merge_requests = if watch_mrs {
        gitlab
            .open_merge_requests(id)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|mr| MergeRequestInfo {
                iid: mr.iid,
                title: mr.title,
                author: mr.author.and_then(|a| a.name.or(a.username)),
                source_branch: mr.source_branch,
                target_branch: mr.target_branch,
                web_url: mr.web_url,
                created_at: mr.created_at,
                draft: mr.draft,
            })
            .collect()
    } else {
        Vec::new()
    };

    let Some(pipeline) = gitlab.latest_pipeline(id, git_ref).await? else {
        return Ok((None, merge_requests));
    };

    // If the job list can't be fetched, show the pipeline anyway, just without stages.
    let mut jobs = gitlab.jobs(id, pipeline.id).await.unwrap_or_default();

    // Bridge (trigger) jobs come from a separate endpoint; `/jobs` never
    // returns them. Since they have the same shape, we append them straight
    // to the list -- that way they show up in their own stage, in the right
    // order, and carry the downstream pipeline's status along with them.
    let bridges = gitlab.bridges(id, pipeline.id).await.unwrap_or_default();

    // For each bridge, also fetch the downstream pipeline's own jobs. The
    // downstream pipeline can live in a different project, so we address it
    // by its numeric project_id. Sequential: a pipeline usually has only a
    // few bridges, and the poll interval is already 30s.
    let mut child_stages: HashMap<u64, Vec<StageInfo>> = HashMap::new();
    for bridge in &bridges {
        let Some(down) = &bridge.downstream_pipeline else {
            continue;
        };
        let Some(project_id) = down.project_id else {
            continue;
        };
        // If we don't have access (no permission on the other project), the
        // downstream pipeline still shows as a badge, just with an empty job breakdown.
        let child = gitlab
            .jobs(&project_id.to_string(), down.id)
            .await
            .unwrap_or_default();
        if !child.is_empty() {
            child_stages.insert(down.id, group_stages(&child));
        }
    }

    jobs.extend(bridges);
    let commit_title = jobs
        .iter()
        .find_map(|j| j.commit.as_ref().and_then(|c| c.title.clone()));

    Ok((
        Some(PipelineInfo {
            project_id: id.to_string(),
            project_name: meta.name_with_namespace,
            project_url: meta.web_url,
            id: pipeline.id,
            git_ref: pipeline.git_ref.unwrap_or_else(|| "-".to_string()),
            sha: pipeline.sha.unwrap_or_default(),
            status: pipeline.status,
            source: pipeline.source,
            web_url: pipeline.web_url,
            created_at: pipeline.created_at,
            duration: pipeline.duration,
            triggered_by: pipeline.user.and_then(|u| u.name.or(u.username)),
            commit_title,
            stages: {
                let mut stages = group_stages(&jobs);
                attach_downstream_stages(&mut stages, &child_stages);
                stages
            },
        }),
        merge_requests,
    ))
}

/// Fills in bridge jobs' `downstream.stages` field with the downstream
/// pipeline's jobs fetched earlier.
///
/// Not done inside `group_stages` because that function is a pure,
/// testable function that knows nothing about network requests; downstream
/// pipeline jobs come from separate requests.
fn attach_downstream_stages(stages: &mut [StageInfo], child_stages: &HashMap<u64, Vec<StageInfo>>) {
    for stage in stages {
        for job in &mut stage.jobs {
            let Some(down) = &mut job.downstream else {
                continue;
            };
            if let Some(child) = child_stages.get(&down.id) {
                down.stages = child.clone();
            }
        }
    }
}

/// Splits jobs into stages (GitLab only; the others build their own breakdown).
///
/// The list also includes older retries (see `Gitlab::jobs`). For the same
/// (stage, name), the DISPLAY uses the most recent retry, but the ORDERING
/// is based on the first attempt's id; that way retrying a job changes
/// neither the stage order nor the job's position within its stage. Since
/// jobs are created in stage order, the first attempt's ids reflect the
/// pipeline's actual flow.
pub fn group_stages(jobs: &[ApiJob]) -> Vec<StageInfo> {
    struct Slot<'a> {
        /// The first attempt's id; the only thing ordering is based on.
        earliest: u64,
        /// The most recent attempt; the status/duration shown on screen come from this.
        latest: &'a ApiJob,
    }

    let mut slots: HashMap<(String, String), Slot> = HashMap::new();
    for job in jobs {
        let stage = if job.stage.is_empty() {
            "(no stage)".to_string()
        } else {
            job.stage.clone()
        };
        slots
            .entry((stage, job.name.clone()))
            .and_modify(|slot| {
                slot.earliest = slot.earliest.min(job.id);
                if job.id > slot.latest.id {
                    slot.latest = job;
                }
            })
            .or_insert(Slot {
                earliest: job.id,
                latest: job,
            });
    }

    let mut stage_first: HashMap<String, u64> = HashMap::new();
    for ((stage, _), slot) in &slots {
        stage_first
            .entry(stage.clone())
            .and_modify(|id| *id = (*id).min(slot.earliest))
            .or_insert(slot.earliest);
    }

    let mut order: Vec<String> = stage_first.keys().cloned().collect();
    order.sort_by_key(|stage| stage_first[stage]);

    order
        .into_iter()
        .map(|name| {
            let mut rows: Vec<(u64, JobInfo)> = slots
                .iter()
                .filter(|((stage, _), _)| *stage == name)
                .map(|(_, slot)| {
                    let job = slot.latest;
                    (
                        slot.earliest,
                        JobInfo {
                            id: job.id,
                            name: job.name.clone(),
                            stage: job.stage.clone(),
                            status: job.status.clone(),
                            allow_failure: job.allow_failure,
                            duration: job.duration,
                            web_url: job.web_url.clone().unwrap_or_default(),
                            finished_at: job.finished_at.clone(),
                            downstream: job.downstream_pipeline.as_ref().map(|d| {
                                DownstreamInfo {
                                    id: d.id,
                                    status: d.status.clone(),
                                    web_url: d.web_url.clone().unwrap_or_default(),
                                    git_ref: d.git_ref.clone(),
                                    // The downstream pipeline's jobs aren't
                                    // filled in here, but by
                                    // `attach_downstream_stages`: this keeps
                                    // `group_stages` a pure function that
                                    // makes no network requests.
                                    stages: Vec::new(),
                                }
                            }),
                        },
                    )
                })
                .collect();
            rows.sort_by_key(|(earliest, _)| *earliest);
            let jobs: Vec<JobInfo> = rows.into_iter().map(|(_, job)| job).collect();
            let status = aggregate(jobs.iter().map(|j| (j.status.as_str(), j.allow_failure)));
            StageInfo { name, status, jobs }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(id: u64, name: &str, stage: &str, status: &str) -> ApiJob {
        ApiJob {
            id,
            name: name.to_string(),
            stage: stage.to_string(),
            status: status.to_string(),
            allow_failure: false,
            duration: None,
            web_url: None,
            finished_at: None,
            commit: None,
            downstream_pipeline: None,
        }
    }

    #[test]
    fn changed_files_are_capped_and_say_what_is_left_out() {
        let lines = |n: usize, more| {
            let paths = (0..n).map(|i| format!("f{i}")).collect();
            ChangedFiles { paths, more }.into_lines()
        };
        assert_eq!(lines(2, false), ["f0", "f1"]);
        assert_eq!(lines(2, true), ["f0", "f1", "…and more"]);
        let many = lines(302, false);
        assert_eq!((many.len(), many[300].as_str()), (301, "…and 2 more"));
        assert_eq!(lines(302, true)[300], "…and more");
    }

    #[test]
    fn only_a_commit_sha_is_put_into_a_request() {
        assert!(is_sha("0123456789abcdef0123456789abcdef01234567"));
        for bad in ["", "abc", "../../user", "main", "0123456?x=1"] {
            assert!(!is_sha(bad), "{bad}");
        }
    }

    #[test]
    fn retry_does_not_disturb_stage_order() {
        // build(1) -> test(2,3) flow; then the build job was retried with id 9.
        let jobs = vec![
            job(1, "compile", "build", "failed"),
            job(2, "unit", "test", "success"),
            job(3, "e2e", "test", "success"),
            job(9, "compile", "build", "running"), // retry: highest id
        ];
        let stages = group_stages(&jobs);

        let names: Vec<&str> = stages.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["build", "test"], "build should still come first");

        // The display uses the latest attempt (id 9, running); the older one is hidden.
        let build = &stages[0];
        assert_eq!(build.jobs.len(), 1);
        assert_eq!(build.jobs[0].id, 9);
        assert_eq!(build.jobs[0].status, "running");
        assert_eq!(build.status, "running");
    }

    #[test]
    fn retried_job_keeps_its_position_in_stage() {
        // test stage has unit(2), e2e(3); e2e was retried with id 8.
        // e2e should still come after unit.
        let jobs = vec![
            job(2, "unit", "test", "success"),
            job(3, "e2e", "test", "failed"),
            job(8, "e2e", "test", "success"),
        ];
        let stages = group_stages(&jobs);
        let names: Vec<&str> = stages[0].jobs.iter().map(|j| j.name.as_str()).collect();
        assert_eq!(names, ["unit", "e2e"]);
        assert_eq!(stages[0].jobs[1].id, 8);
    }

    #[test]
    fn stage_order_comes_from_first_attempt() {
        let jobs = vec![
            job(10, "a", "first", "success"),
            job(20, "b", "second", "success"),
            job(30, "c", "third", "success"),
            // the "first" stage's job was retried with a much higher id
            job(99, "a", "first", "success"),
        ];
        let stages = group_stages(&jobs);
        let names: Vec<&str> = stages.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["first", "second", "third"]);
    }

    /// The status and body for a request's first line.
    type Answer = fn(&str) -> (u16, String);

    /// Serves `requests` requests from `127.0.0.1`, each answered by `answer`
    /// from the request's first line.
    fn serve(requests: usize, answer: Answer) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for _ in 0..requests {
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
                let request = String::from_utf8_lossy(&request).into_owned();
                let (status, body) = answer(request.lines().next().unwrap_or_default());
                // The redirect case points at a port nothing is asked on.
                let location = if (300..400).contains(&status) {
                    "Location: https://127.0.0.1:1/api/v4/user\r\n"
                } else {
                    ""
                };
                let response = format!(
                    "HTTP/1.1 {status} X\r\n{location}Content-Length: {}\r\n\
                     Connection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).unwrap();
            }
        });
        base
    }

    fn gitlab_at(base: String) -> Client {
        let http = crate::http_policy::client_builder()
            .redirect(crate::http_policy::redirect_policy())
            .no_proxy()
            .build()
            .unwrap();
        Client::Gitlab(Gitlab::new(http, base, "t0ken".into()))
    }

    #[test]
    fn a_failing_section_says_why_for_each_status() {
        let cases: [(Answer, &str); 4] = [
            (|_| (401, String::new()), "token is invalid or expired"),
            (|_| (403, String::new()), "token lacks permission"),
            (|_| (404, String::new()), "doesn't exist"),
            (|_| (429, String::new()), "rate limit"),
        ];
        for (answer, expected) in cases {
            let client = gitlab_at(serve(2, answer));
            let got = tauri::async_runtime::block_on(client.prompt_sections("1", "abcdef1", "job"));
            for why in [
                got.ci_definition.unwrap_err(),
                got.changed_files.unwrap_err(),
            ] {
                assert!(why.contains("could not be fetched"), "{why}");
                assert!(why.contains(expected), "{why}");
                assert!(!why.contains("t0ken"), "{why}");
            }
        }
    }

    /// What a self-managed `http://` GitLab that redirects to https now shows.
    #[test]
    fn an_http_gitlab_that_redirects_to_https_is_told_to_check_the_address() {
        let client = gitlab_at(serve(1, |_| (301, String::new())));
        let error = tauri::async_runtime::block_on(client.current_user()).unwrap_err();
        assert_eq!(
            error.to_string(),
            "GitLab 301: the server redirected to https://127.0.0.1:1, which is not followed \
             to protect your token. Check the server address in Settings."
        );
    }

    #[test]
    fn an_early_error_in_a_long_log_reaches_the_prompt() {
        let client = gitlab_at(serve(1, |_| {
            let noise = "cleanup step\n".repeat(400);
            (200, format!("error: the root cause\n{noise}"))
        }));
        let trace = tauri::async_runtime::block_on(client.job_trace("1", 1, 2)).unwrap();
        let log = crate::commands::prompt_log(trace);
        let prepared = crate::prompt::prepare(crate::prompt::PromptInput {
            provider: "GitLab".into(),
            project: "group/app".into(),
            pipeline_id: 1,
            git_ref: "main".into(),
            sha: "abcdef1".into(),
            commit_title: None,
            job_name: "job".into(),
            stage: "test".into(),
            duration_s: None,
            log,
            ci_definition: None,
            changed_files: None,
        });
        let built = prepared.build(&Default::default(), crate::prompt::CAP_UNIX);
        assert!(built.text.contains("error: the root cause"));
    }

    fn local_http() -> reqwest::Client {
        crate::http_policy::client_builder()
            .redirect(crate::http_policy::redirect_policy())
            .no_proxy()
            .build()
            .unwrap()
    }

    #[test]
    fn every_provider_returns_the_whole_log_and_the_view_shows_its_end() {
        type At = fn(String) -> Client;
        let providers: [(At, &str); 3] = [
            (gitlab_at, "1"),
            (
                |base| Client::Github(Github::new(local_http(), base, "t0ken".into())),
                "o/r",
            ),
            (
                |base| Client::Azure(Azure::new(local_http(), base, "t0ken".into())),
                "p",
            ),
        ];
        for (at, project) in providers {
            let client = at(serve(1, |_| {
                let noise = "cleanup step\n".repeat(400);
                (200, format!("error: the root cause\n{noise}"))
            }));
            let trace = tauri::async_runtime::block_on(client.job_trace(project, 1, 2)).unwrap();
            let log = crate::commands::prompt_log(trace.clone());
            assert!(log.starts_with("error: the root cause\n"), "{project}");
            let view = crate::commands::view_log(trace);
            assert!(!view.contains("root cause"), "{project}");
            assert_eq!(view.matches("cleanup step").count(), 200, "{project}");
        }
    }
}
