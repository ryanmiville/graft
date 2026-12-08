//! GitLab.com and self-managed GitLab REST API (v4) client.
//!
//! GitLab names things differently from GitHub, and this module maps them onto the shared
//! model: a project is a repository (its `namespace` may contain `/` for subgroups), a merge
//! request is a `PullRequest` (numbered by its project-local `iid`), and the jobs of a commit's
//! latest pipeline are its `CheckRun`s (with the pipeline id as `workflow_run_id`).

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::model::{
    AutocompleteItem, CheckRun, CheckStatus, ForgeKind, GitAccount, GitError, PublishRepoOptions,
    PullRequest, RemoteRepoInfo, Result,
};

/// API root of GitLab.com.
pub const GITLAB_API: &str = "https://gitlab.com/api/v4";

/// Accept a server address with or without the `/api/v4` suffix
/// (`https://gitlab.example.com` and `https://gitlab.example.com/api/v4` both work).
pub fn normalize_endpoint(endpoint: &str) -> String {
    let endpoint = endpoint.trim().trim_end_matches('/');
    if endpoint.ends_with("/api/v4") {
        endpoint.to_string()
    } else {
        format!("{endpoint}/api/v4")
    }
}

/// Verify a personal access token (scope `api`) and return the signed-in account.
pub fn authenticate_token(
    endpoint: &str,
    token: &str,
    is_self_managed: bool,
) -> Result<GitAccount> {
    let endpoint = normalize_endpoint(endpoint);
    let user: UserResponse = get_json(&http_agent(), token, &format!("{endpoint}/user"))?;
    let email = [user.commit_email, user.public_email, user.email]
        .into_iter()
        .flatten()
        .find(|email| !email.trim().is_empty())
        .unwrap_or_else(|| {
            format!(
                "{}-{}@users.noreply.{}",
                user.id,
                user.username,
                endpoint_host(&endpoint)
            )
        });
    Ok(GitAccount {
        id: format!("gitlab:{}:{}", endpoint_host(&endpoint), user.id),
        login: user.username,
        name: user.name.unwrap_or_default(),
        email,
        endpoint,
        avatar_url: user.avatar_url,
        token: token.to_string(),
        is_enterprise: is_self_managed,
        kind: ForgeKind::GitLab,
    })
}

/// Projects the account is a member of, most recently active first, for the Clone dialog.
pub fn list_user_repos(account: &GitAccount) -> Result<Vec<RemoteRepoInfo>> {
    let url = api_url(
        account,
        "/projects?membership=true&per_page=100&order_by=last_activity_at&sort=desc",
    );
    let projects: Vec<ProjectResponse> = get_json(&http_agent(), &account.token, &url)?;
    Ok(projects
        .into_iter()
        .map(|project| RemoteRepoInfo {
            full_name: project.path_with_namespace,
            owner: project.namespace.full_path,
            name: project.path,
            description: project.description.filter(|d| !d.is_empty()),
            clone_url: project.http_url_to_repo,
            ssh_url: project.ssh_url_to_repo,
            html_url: project.web_url,
            is_private: project.visibility != "public",
            is_fork: project.forked_from_project.is_some(),
            default_branch: project.default_branch.unwrap_or_default(),
            updated_at: project.last_activity_at,
        })
        .collect())
}

/// Open merge requests for `namespace/project`, most recently updated first, with CI status.
pub fn list_pull_requests(
    account: &GitAccount,
    namespace: &str,
    project: &str,
) -> Result<Vec<PullRequest>> {
    let agent = http_agent();
    let id = project_id(namespace, project);
    let url = api_url(
        account,
        &format!(
            "/projects/{id}/merge_requests?state=opened&per_page=50&order_by=updated_at&sort=desc"
        ),
    );
    let responses: Vec<MergeRequestResponse> = get_json(&agent, &account.token, &url)?;

    // A merge request from a fork names its source project by id; look each one up once.
    let mut fork_urls: HashMap<u64, Option<String>> = HashMap::new();
    let mut pulls = Vec::with_capacity(responses.len());
    for mr in responses {
        let head_repo_clone_url = if mr.source_project_id == mr.target_project_id {
            None
        } else {
            fork_urls
                .entry(mr.source_project_id)
                .or_insert_with(|| {
                    let url = api_url(account, &format!("/projects/{}", mr.source_project_id));
                    get_json::<CloneUrlResponse>(&agent, &account.token, &url)
                        .ok()
                        .map(|project| project.http_url_to_repo)
                })
                .clone()
        };
        pulls.push(PullRequest {
            number: mr.iid,
            title: mr.title,
            body: mr.description.unwrap_or_default(),
            author_login: mr.author.map(|user| user.username).unwrap_or_default(),
            head_ref: mr.source_branch,
            head_sha: mr.sha.unwrap_or_default(),
            head_repo_clone_url,
            base_ref: mr.target_branch,
            draft: mr.draft || mr.work_in_progress,
            html_url: mr.web_url,
            updated_at: mr.updated_at,
            ci_status: None,
            checks: Vec::new(),
        });
    }

    // Like GitHub: only the newest few get CI fetched eagerly; a failure leaves the badge empty.
    for pull in pulls.iter_mut().take(5) {
        if pull.head_sha.is_empty() {
            continue;
        }
        let pipeline = latest_merge_request_pipeline(&agent, account, &id, pull.number);
        if let Ok(Some(pipeline)) = pipeline
            && let Ok(checks) = fetch_jobs(&agent, account, &pipeline)
        {
            pull.ci_status = rollup_status(&checks);
            pull.checks = checks;
        }
    }
    Ok(pulls)
}

/// Jobs of the latest pipeline for a commit.
pub fn list_check_runs(
    account: &GitAccount,
    namespace: &str,
    project: &str,
    commit_sha: &str,
) -> Result<Vec<CheckRun>> {
    fetch_pipeline_jobs(
        &http_agent(),
        account,
        &project_id(namespace, project),
        commit_sha,
    )
}

/// Re-run a pipeline. "Failed only" is GitLab's pipeline Retry (failed and canceled jobs);
/// otherwise every finished job is retried.
pub fn rerun_workflow(
    account: &GitAccount,
    namespace: &str,
    project: &str,
    pipeline_id: u64,
    failed_only: bool,
) -> Result<()> {
    let agent = http_agent();
    // A merge request from a fork runs its pipeline in the fork's project.
    let id = pipeline_project(pipeline_id).unwrap_or_else(|| project_id(namespace, project));
    if failed_only {
        let url = api_url(
            account,
            &format!("/projects/{id}/pipelines/{pipeline_id}/retry"),
        );
        return post_json::<serde_json::Value>(
            &agent,
            &account.token,
            &url,
            &serde_json::json!({}),
        )
        .map(drop);
    }
    let jobs_url = api_url(
        account,
        &format!("/projects/{id}/pipelines/{pipeline_id}/jobs?per_page=100"),
    );
    let jobs: Vec<JobResponse> = get_json(&agent, &account.token, &jobs_url)?;
    for job in jobs
        .iter()
        .filter(|job| matches!(job.status.as_str(), "success" | "failed" | "canceled"))
    {
        let url = api_url(account, &format!("/projects/{id}/jobs/{}/retry", job.id));
        post_json::<serde_json::Value>(&agent, &account.token, &url, &serde_json::json!({}))?;
    }
    Ok(())
}

/// Create the project on GitLab (in a group when `opts.org` names one), then push to it.
pub fn publish_repository(
    account: &GitAccount,
    repo_path: &Path,
    opts: &PublishRepoOptions,
) -> Result<String> {
    let agent = http_agent();
    let namespace_id = match opts
        .org
        .as_deref()
        .map(str::trim)
        .filter(|org| !org.is_empty())
    {
        Some(group) => {
            let url = api_url(account, &format!("/namespaces/{}", encode(group)));
            Some(get_json::<IdResponse>(&agent, &account.token, &url)?.id)
        }
        None => None,
    };
    let body = CreateProjectRequest {
        name: &opts.name,
        path: &opts.name,
        description: &opts.description,
        visibility: if opts.private { "private" } else { "public" },
        namespace_id,
    };
    let url = api_url(account, "/projects");
    let created: CreatedProjectResponse = post_json(&agent, &account.token, &url, &body)?;
    crate::remote_ops::push_to_new_origin(repo_path, &created.http_url_to_repo)?;
    Ok(created.web_url)
}

/// Open issues and project members for `#` and `@` commit message autocompletion.
pub fn fetch_autocomplete_items(
    account: &GitAccount,
    namespace: &str,
    project: &str,
) -> Result<Vec<AutocompleteItem>> {
    let agent = http_agent();
    let id = project_id(namespace, project);
    let issues_url = api_url(
        account,
        &format!("/projects/{id}/issues?state=opened&per_page=40"),
    );
    let issues: Vec<IssueResponse> = get_json(&agent, &account.token, &issues_url)?;

    // Member lists can be hidden from some roles; fall back to issues only.
    let members_url = api_url(account, &format!("/projects/{id}/members/all?per_page=40"));
    let members: Vec<UsernameResponse> = match get_json(&agent, &account.token, &members_url) {
        Ok(members) => members,
        Err(GitError::ForgeApi {
            status: 401 | 403, ..
        }) => Vec::new(),
        Err(err) => return Err(err),
    };

    let mut items: Vec<AutocompleteItem> = issues
        .into_iter()
        .map(|issue| AutocompleteItem {
            key: format!("#{}", issue.iid),
            label: format!("#{} {}", issue.iid, issue.title),
            subtitle: issue
                .author
                .map(|user| format!("@{}", user.username))
                .unwrap_or_default(),
            insert_text: format!("#{}", issue.iid),
            is_issue: true,
        })
        .collect();
    items.extend(members.into_iter().map(|user| AutocompleteItem {
        key: format!("@{}", user.username),
        label: user.username.clone(),
        subtitle: String::new(),
        insert_text: format!("@{}", user.username),
        is_issue: false,
    }));
    Ok(items)
}

/// Jobs of the latest pipeline for `commit_sha`. The pipeline is looked for in the project
/// itself first, then in the source projects of merge requests containing the commit (forks).
fn fetch_pipeline_jobs(
    agent: &ureq::Agent,
    account: &GitAccount,
    project_id: &str,
    commit_sha: &str,
) -> Result<Vec<CheckRun>> {
    let sha = encode(commit_sha);
    let latest_for = |project: &str| -> Result<Option<PipelineResponse>> {
        let url = api_url(
            account,
            &format!("/projects/{project}/pipelines?sha={sha}&per_page=1&order_by=id&sort=desc"),
        );
        let pipelines: Vec<PipelineResponse> = get_json(agent, &account.token, &url)?;
        Ok(pipelines.into_iter().next())
    };

    let mut pipeline = latest_for(project_id)?;
    if pipeline.is_none() {
        let url = api_url(
            account,
            &format!("/projects/{project_id}/repository/commits/{sha}/merge_requests"),
        );
        let mrs: Vec<MergeRequestProjectsResponse> =
            get_json(agent, &account.token, &url).unwrap_or_default();
        for mr in mrs
            .iter()
            .filter(|mr| mr.source_project_id != mr.target_project_id)
        {
            pipeline = latest_for(&mr.source_project_id.to_string())?;
            if pipeline.is_some() {
                break;
            }
        }
    }
    match pipeline {
        Some(pipeline) => fetch_jobs(agent, account, &pipeline),
        None => Ok(Vec::new()),
    }
}

/// Newest pipeline GitLab ran for a merge request (in whichever project it ran).
fn latest_merge_request_pipeline(
    agent: &ureq::Agent,
    account: &GitAccount,
    project_id: &str,
    iid: u64,
) -> Result<Option<PipelineResponse>> {
    let url = api_url(
        account,
        &format!("/projects/{project_id}/merge_requests/{iid}/pipelines?per_page=1"),
    );
    let pipelines: Vec<PipelineResponse> = get_json(agent, &account.token, &url)?;
    Ok(pipelines.into_iter().next())
}

fn fetch_jobs(
    agent: &ureq::Agent,
    account: &GitAccount,
    pipeline: &PipelineResponse,
) -> Result<Vec<CheckRun>> {
    remember_pipeline_project(pipeline);
    let url = api_url(
        account,
        &format!(
            "/projects/{}/pipelines/{}/jobs?per_page=100",
            pipeline.project_id, pipeline.id
        ),
    );
    let jobs: Vec<JobResponse> = get_json(agent, &account.token, &url)?;
    Ok(jobs
        .into_iter()
        .map(|job| to_check_run(job, pipeline.id))
        .collect())
}

/// Pipeline id -> id of the project it ran in. `CheckRun` carries only the pipeline id, and a
/// re-run must address the pipeline through its own project (a fork, for fork merge requests).
fn pipeline_projects() -> &'static Mutex<HashMap<u64, u64>> {
    static PROJECTS: OnceLock<Mutex<HashMap<u64, u64>>> = OnceLock::new();
    PROJECTS.get_or_init(Default::default)
}

fn remember_pipeline_project(pipeline: &PipelineResponse) {
    if let Ok(mut projects) = pipeline_projects().lock() {
        projects.insert(pipeline.id, pipeline.project_id);
    }
}

fn pipeline_project(pipeline_id: u64) -> Option<String> {
    let projects = pipeline_projects().lock().ok()?;
    projects.get(&pipeline_id).map(u64::to_string)
}

fn to_check_run(job: JobResponse, pipeline_id: u64) -> CheckRun {
    let status = map_job_status(&job.status, job.allow_failure);
    let finished = !matches!(status, CheckStatus::Pending);
    CheckRun {
        id: job.id,
        name: job.name,
        app_name: format!("GitLab CI · {}", job.stage),
        status,
        conclusion: finished.then(|| job.status.clone()),
        details_url: Some(job.web_url),
        duration_secs: job.duration.map(|secs| secs.max(0.0).round() as u64),
        workflow_run_id: Some(pipeline_id),
    }
}

fn map_job_status(status: &str, allow_failure: bool) -> CheckStatus {
    match status {
        "success" => CheckStatus::Success,
        "failed" if allow_failure => CheckStatus::Neutral,
        "failed" => CheckStatus::Failure,
        "canceled" | "canceling" => CheckStatus::Cancelled,
        "skipped" => CheckStatus::Skipped,
        "manual" => CheckStatus::Neutral,
        _ => CheckStatus::Pending,
    }
}

/// Most severe job status, used for a merge request's CI badge.
fn rollup_status(checks: &[CheckRun]) -> Option<CheckStatus> {
    checks
        .iter()
        .map(|check| check.status)
        .max_by_key(|status| match *status {
            CheckStatus::Success => 0,
            CheckStatus::Skipped => 1,
            CheckStatus::Neutral => 2,
            CheckStatus::Cancelled => 3,
            CheckStatus::Pending => 4,
            CheckStatus::Failure => 5,
        })
}

/// URL-encoded `namespace/project`, which the API accepts wherever a numeric project id goes.
fn project_id(namespace: &str, project: &str) -> String {
    encode(&format!("{namespace}/{project}"))
}

/// Percent-encode everything but RFC 3986 unreserved characters.
fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// `gitlab.example.com` from `https://gitlab.example.com/api/v4`.
fn endpoint_host(endpoint: &str) -> &str {
    let rest = endpoint
        .split_once("://")
        .map_or(endpoint, |(_, rest)| rest);
    rest.split('/').next().unwrap_or(rest)
}

fn api_url(account: &GitAccount, path: &str) -> String {
    format!("{}{path}", normalize_endpoint(&account.endpoint))
}

fn http_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(15)))
        .build()
        .into()
}

fn with_headers<B>(request: ureq::RequestBuilder<B>, token: &str) -> ureq::RequestBuilder<B> {
    let request = request
        .header("Accept", "application/json")
        .header("User-Agent", "graft/0.1");
    if token.is_empty() {
        request
    } else {
        request.header("PRIVATE-TOKEN", token)
    }
}

fn get_json<T: DeserializeOwned>(agent: &ureq::Agent, token: &str, url: &str) -> Result<T> {
    let mut response = with_headers(agent.get(url), token)
        .call()
        .map_err(|err| api_error("GET", url, err))?;
    let body = response
        .body_mut()
        .read_to_string()
        .map_err(|err| api_error("GET", url, err))?;
    Ok(serde_json::from_str(&body)?)
}

fn post_json<T: DeserializeOwned>(
    agent: &ureq::Agent,
    token: &str,
    url: &str,
    body: &impl Serialize,
) -> Result<T> {
    let mut response = with_headers(agent.post(url), token)
        .send_json(body)
        .map_err(|err| api_error("POST", url, err))?;
    let body = response
        .body_mut()
        .read_to_string()
        .map_err(|err| api_error("POST", url, err))?;
    Ok(serde_json::from_str(&body)?)
}

fn api_error(method: &str, url: &str, err: ureq::Error) -> GitError {
    match err {
        ureq::Error::StatusCode(status) => GitError::ForgeApi {
            status,
            message: format!("{method} {url} failed"),
        },
        other => GitError::ForgeApi {
            status: 0,
            message: format!("{method} {url}: {other}"),
        },
    }
}

#[derive(Deserialize)]
struct UserResponse {
    id: u64,
    username: String,
    name: Option<String>,
    email: Option<String>,
    public_email: Option<String>,
    commit_email: Option<String>,
    avatar_url: Option<String>,
}

#[derive(Deserialize)]
struct UsernameResponse {
    username: String,
}

#[derive(Deserialize)]
struct NamespaceResponse {
    full_path: String,
}

#[derive(Deserialize)]
struct ProjectResponse {
    path: String,
    path_with_namespace: String,
    namespace: NamespaceResponse,
    description: Option<String>,
    http_url_to_repo: String,
    ssh_url_to_repo: String,
    web_url: String,
    #[serde(default)]
    visibility: String,
    forked_from_project: Option<serde_json::Value>,
    default_branch: Option<String>,
    last_activity_at: String,
}

#[derive(Deserialize)]
struct CloneUrlResponse {
    http_url_to_repo: String,
}

#[derive(Deserialize)]
struct MergeRequestResponse {
    iid: u64,
    title: String,
    description: Option<String>,
    author: Option<UsernameResponse>,
    source_branch: String,
    target_branch: String,
    sha: Option<String>,
    source_project_id: u64,
    target_project_id: u64,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    work_in_progress: bool,
    web_url: String,
    updated_at: String,
}

#[derive(Deserialize)]
struct PipelineResponse {
    id: u64,
    project_id: u64,
}

#[derive(Deserialize)]
struct MergeRequestProjectsResponse {
    source_project_id: u64,
    target_project_id: u64,
}

#[derive(Deserialize)]
struct IdResponse {
    id: u64,
}

#[derive(Deserialize)]
struct JobResponse {
    id: u64,
    name: String,
    #[serde(default)]
    stage: String,
    status: String,
    #[serde(default)]
    allow_failure: bool,
    duration: Option<f64>,
    web_url: String,
}

#[derive(Deserialize)]
struct IssueResponse {
    iid: u64,
    title: String,
    author: Option<UsernameResponse>,
}

#[derive(Serialize)]
struct CreateProjectRequest<'a> {
    name: &'a str,
    path: &'a str,
    description: &'a str,
    visibility: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    namespace_id: Option<u64>,
}

#[derive(Deserialize)]
struct CreatedProjectResponse {
    http_url_to_repo: String,
    web_url: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoints_and_ids() {
        assert_eq!(
            normalize_endpoint("https://gitlab.example.com/"),
            "https://gitlab.example.com/api/v4"
        );
        assert_eq!(normalize_endpoint(GITLAB_API), GITLAB_API);
        assert_eq!(endpoint_host(GITLAB_API), "gitlab.com");
        assert_eq!(project_id("group/sub", "app"), "group%2Fsub%2Fapp");
    }

    #[test]
    fn job_status() {
        assert_eq!(map_job_status("failed", false), CheckStatus::Failure);
        assert_eq!(map_job_status("failed", true), CheckStatus::Neutral);
        assert_eq!(map_job_status("running", false), CheckStatus::Pending);
        assert_eq!(map_job_status("canceled", false), CheckStatus::Cancelled);
    }

    /// Reads real public data from gitlab.com without a token. Needs network:
    /// `cargo test -p git-core -- --ignored`.
    #[test]
    #[ignore]
    fn live_gitlab_com_public_project() {
        let account = GitAccount {
            id: String::new(),
            login: String::new(),
            name: String::new(),
            email: String::new(),
            endpoint: GITLAB_API.to_string(),
            avatar_url: None,
            token: String::new(),
            is_enterprise: false,
            kind: ForgeKind::GitLab,
        };
        let pulls = list_pull_requests(&account, "gitlab-org", "gitlab-runner").unwrap();
        assert!(!pulls.is_empty());
        assert!(
            pulls
                .iter()
                .all(|pr| pr.html_url.contains("/-/merge_requests/"))
        );
        let items = fetch_autocomplete_items(&account, "gitlab-org", "gitlab-runner").unwrap();
        assert!(items.iter().any(|item| item.is_issue));
        let with_ci = pulls.iter().find(|pr| !pr.checks.is_empty());

        let sha_checks = pulls
            .first()
            .map(|pr| list_check_runs(&account, "gitlab-org", "gitlab-runner", &pr.head_sha));
        eprintln!(
            "checks by sha for first MR: {:?}",
            sha_checks.map(|r| r.map(|c| c.len()))
        );
        eprintln!(
            "{} open MRs; first with CI: {:?}",
            pulls.len(),
            with_ci.map(|pr| (pr.number, pr.ci_status, pr.checks.len()))
        );
    }
}
