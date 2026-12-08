//! Provider-neutral interface over code-hosting services ("forges") such as GitHub and GitLab.
//!
//! Plain `git` work (status, diff, commit, push) never comes through here. This covers only
//! what needs a forge's own API or website: accounts, repository lists, pull/merge requests,
//! CI checks, publishing, autocomplete, and "open in browser" links.
//!
//! Callers pick an implementation from an account (`for_account`) or a repository
//! (`for_repo`), so they never name a provider directly.

use std::path::Path;

use crate::model::{
    AutocompleteItem, CheckRun, ForgeKind, ForgeRepo, GitAccount, PublishRepoOptions, PullRequest,
    RemoteRepoInfo, Result,
};
use crate::{github, gitlab};

/// Everything Graft asks of a forge. `owner` is a GitHub owner or a GitLab namespace (which
/// may contain `/`).
pub trait Forge: Sync {
    fn kind(&self) -> ForgeKind;

    /// Verify `token` against the API at `endpoint` and return the signed-in account.
    fn authenticate_token(
        &self,
        endpoint: &str,
        token: &str,
        is_self_hosted: bool,
    ) -> Result<GitAccount>;

    /// Repositories the account can clone, for the Clone dialog.
    fn list_user_repos(&self, account: &GitAccount) -> Result<Vec<RemoteRepoInfo>>;

    /// Open pull requests (GitHub) or merge requests (GitLab), newest first, with CI status.
    fn list_pull_requests(
        &self,
        account: &GitAccount,
        owner: &str,
        repo: &str,
    ) -> Result<Vec<PullRequest>>;

    /// CI results for one commit.
    fn list_check_runs(
        &self,
        account: &GitAccount,
        owner: &str,
        repo: &str,
        commit_sha: &str,
    ) -> Result<Vec<CheckRun>>;

    /// Re-run a CI run (GitHub Actions workflow run / GitLab pipeline).
    fn rerun_workflow(
        &self,
        account: &GitAccount,
        owner: &str,
        repo: &str,
        run_id: u64,
        failed_only: bool,
    ) -> Result<()>;

    /// Create the repository on the forge, point `origin` at it, and push. Returns its web URL.
    fn publish_repository(
        &self,
        account: &GitAccount,
        repo_path: &Path,
        opts: &PublishRepoOptions,
    ) -> Result<String>;

    /// Open issues and people, for `#` and `@` completion in the commit message.
    fn fetch_autocomplete_items(
        &self,
        account: &GitAccount,
        owner: &str,
        repo: &str,
    ) -> Result<Vec<AutocompleteItem>>;

    fn web_repo_url(&self, repo: &ForgeRepo) -> String;
    fn web_commit_url(&self, repo: &ForgeRepo, sha: &str) -> String;
    /// Page for opening a pull/merge request from `branch` into `base`.
    fn web_compare_url(&self, repo: &ForgeRepo, branch: &str, base: Option<&str>) -> String;
    fn web_new_issue_url(&self, repo: &ForgeRepo) -> String;
}

/// The implementation for a forge kind.
pub fn forge(kind: ForgeKind) -> &'static dyn Forge {
    match kind {
        ForgeKind::GitHub => &GitHubForge,
        ForgeKind::GitLab => &GitLabForge,
    }
}

/// The implementation that owns `account`.
pub fn for_account(account: &GitAccount) -> &'static dyn Forge {
    forge(account.kind)
}

/// The implementation that hosts `repo`.
pub fn for_repo(repo: &ForgeRepo) -> &'static dyn Forge {
    forge(repo.kind)
}

/// GitHub.com and GitHub Enterprise, backed by the existing `github` module.
pub struct GitHubForge;

impl Forge for GitHubForge {
    fn kind(&self) -> ForgeKind {
        ForgeKind::GitHub
    }

    fn authenticate_token(
        &self,
        endpoint: &str,
        token: &str,
        is_self_hosted: bool,
    ) -> Result<GitAccount> {
        github::authenticate_token(endpoint, token, is_self_hosted)
    }

    fn list_user_repos(&self, account: &GitAccount) -> Result<Vec<RemoteRepoInfo>> {
        github::list_user_repos(account)
    }

    fn list_pull_requests(
        &self,
        account: &GitAccount,
        owner: &str,
        repo: &str,
    ) -> Result<Vec<PullRequest>> {
        github::list_pull_requests(account, owner, repo)
    }

    fn list_check_runs(
        &self,
        account: &GitAccount,
        owner: &str,
        repo: &str,
        commit_sha: &str,
    ) -> Result<Vec<CheckRun>> {
        github::list_check_runs(account, owner, repo, commit_sha)
    }

    fn rerun_workflow(
        &self,
        account: &GitAccount,
        owner: &str,
        repo: &str,
        run_id: u64,
        failed_only: bool,
    ) -> Result<()> {
        github::rerun_workflow(account, owner, repo, run_id, failed_only)
    }

    fn publish_repository(
        &self,
        account: &GitAccount,
        repo_path: &Path,
        opts: &PublishRepoOptions,
    ) -> Result<String> {
        github::publish_repository(account, repo_path, opts)
    }

    fn fetch_autocomplete_items(
        &self,
        account: &GitAccount,
        owner: &str,
        repo: &str,
    ) -> Result<Vec<AutocompleteItem>> {
        github::fetch_autocomplete_items(account, owner, repo)
    }

    fn web_repo_url(&self, repo: &ForgeRepo) -> String {
        github::web_repo_url(repo.owner, repo.name, repo.host)
    }

    fn web_commit_url(&self, repo: &ForgeRepo, sha: &str) -> String {
        github::web_commit_url(repo.owner, repo.name, sha, repo.host)
    }

    fn web_compare_url(&self, repo: &ForgeRepo, branch: &str, base: Option<&str>) -> String {
        github::web_compare_url(repo.owner, repo.name, branch, base, repo.host)
    }

    fn web_new_issue_url(&self, repo: &ForgeRepo) -> String {
        github::web_new_issue_url(repo.owner, repo.name, repo.host)
    }
}

/// GitLab.com and self-managed GitLab, backed by the `gitlab` module.
pub struct GitLabForge;

impl Forge for GitLabForge {
    fn kind(&self) -> ForgeKind {
        ForgeKind::GitLab
    }

    fn authenticate_token(
        &self,
        endpoint: &str,
        token: &str,
        is_self_hosted: bool,
    ) -> Result<GitAccount> {
        gitlab::authenticate_token(endpoint, token, is_self_hosted)
    }

    fn list_user_repos(&self, account: &GitAccount) -> Result<Vec<RemoteRepoInfo>> {
        gitlab::list_user_repos(account)
    }

    fn list_pull_requests(
        &self,
        account: &GitAccount,
        owner: &str,
        repo: &str,
    ) -> Result<Vec<PullRequest>> {
        gitlab::list_pull_requests(account, owner, repo)
    }

    fn list_check_runs(
        &self,
        account: &GitAccount,
        owner: &str,
        repo: &str,
        commit_sha: &str,
    ) -> Result<Vec<CheckRun>> {
        gitlab::list_check_runs(account, owner, repo, commit_sha)
    }

    fn rerun_workflow(
        &self,
        account: &GitAccount,
        owner: &str,
        repo: &str,
        run_id: u64,
        failed_only: bool,
    ) -> Result<()> {
        gitlab::rerun_workflow(account, owner, repo, run_id, failed_only)
    }

    fn publish_repository(
        &self,
        account: &GitAccount,
        repo_path: &Path,
        opts: &PublishRepoOptions,
    ) -> Result<String> {
        gitlab::publish_repository(account, repo_path, opts)
    }

    fn fetch_autocomplete_items(
        &self,
        account: &GitAccount,
        owner: &str,
        repo: &str,
    ) -> Result<Vec<AutocompleteItem>> {
        gitlab::fetch_autocomplete_items(account, owner, repo)
    }

    fn web_repo_url(&self, repo: &ForgeRepo) -> String {
        format!("https://{}/{}/{}", repo.web_host(), repo.owner, repo.name)
    }

    fn web_commit_url(&self, repo: &ForgeRepo, sha: &str) -> String {
        format!("{}/-/commit/{sha}", self.web_repo_url(repo))
    }

    fn web_compare_url(&self, repo: &ForgeRepo, branch: &str, base: Option<&str>) -> String {
        let mut url = format!(
            "{}/-/merge_requests/new?merge_request%5Bsource_branch%5D={branch}",
            self.web_repo_url(repo)
        );
        if let Some(base) = base.filter(|base| !base.is_empty()) {
            url.push_str(&format!("&merge_request%5Btarget_branch%5D={base}"));
        }
        url
    }

    fn web_new_issue_url(&self, repo: &ForgeRepo) -> String {
        format!("{}/-/issues/new", self.web_repo_url(repo))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_urls() {
        let gh = ForgeRepo {
            kind: ForgeKind::GitHub,
            owner: "anomalyco",
            name: "graft",
            host: None,
        };
        assert_eq!(
            for_repo(&gh).web_commit_url(&gh, "abc"),
            "https://github.com/anomalyco/graft/commit/abc"
        );

        let gl = ForgeRepo {
            kind: ForgeKind::GitLab,
            owner: "group/sub",
            name: "app",
            host: Some("gitlab.example.com"),
        };
        assert_eq!(
            for_repo(&gl).web_repo_url(&gl),
            "https://gitlab.example.com/group/sub/app"
        );
        assert_eq!(
            for_repo(&gl).web_compare_url(&gl, "feat", Some("main")),
            "https://gitlab.example.com/group/sub/app/-/merge_requests/new\
             ?merge_request%5Bsource_branch%5D=feat&merge_request%5Btarget_branch%5D=main"
        );
    }
}
