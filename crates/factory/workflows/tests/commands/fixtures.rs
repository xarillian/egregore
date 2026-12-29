//! A default-branch checkout, a pull request on a mock GitHub, and the git and model that stand behind a triage job.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use egregore_factory_forge::github::GitHubAdapter;
use egregore_factory_rules::diff::ChangeDiff;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{
    ClassificationRequest, ClassificationResponse, ClassifierAnswer, ClassifierBackend, ClassifierUsage, CommitMessage,
    GitInspector, RepoId,
};
use egregore_factory_workflows::triage::review::{CiEvidence, CommitSource, ReviewTriageInput};
use egregore_test_support::http::{MockHttpServer, MockResponse, RecordedRequest};

const DIFF: &str = "diff --git a/src/lib.rs b/src/lib.rs\n+++ b/src/lib.rs\n+pub fn ok() -> u8 { 2 }\n";

/// A default-branch checkout holding the files a job judges by.
pub(crate) struct Checkout(pub(crate) PathBuf);

impl Checkout {
    pub(crate) fn with(files: &[(&str, &str)]) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = format!("egregore-commands-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let checkout = Self(std::env::temp_dir().join(name));
        fs::create_dir_all(&checkout.0)?;
        for (path, contents) in files {
            let full = checkout.0.join(path);
            fs::create_dir_all(full.parent().ok_or_else(|| io::Error::other("a file has a parent"))?)?;
            fs::write(full, contents)?;
        }
        Ok(checkout)
    }
}

impl Drop for Checkout {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.0));
    }
}

/// Git that serves one change, recording the pull requests whose refs were fetched.
#[derive(Default)]
pub(crate) struct Change {
    pub(crate) fetched: RefCell<Vec<u64>>,
}

impl GitInspector for Change {
    fn check_out_tip(&self, _: &Path, _: &Path, _: &str, _: &str) -> Result<()> {
        Err(Error::Git("these tests judge the checkout itself".to_owned()))
    }

    fn fetch_pr_refs(&self, _: &Path, _: &str, number: u64) -> Result<()> {
        self.fetched.borrow_mut().push(number);
        Ok(())
    }

    fn merge_base(&self, _: &Path, base: &str, _: &str) -> Result<String> {
        Ok(base.to_owned())
    }

    fn changed_paths(&self, _: &Path, _: &str, _: &str) -> Result<Vec<PathBuf>> {
        Ok(vec![PathBuf::from("src/lib.rs")])
    }

    fn commit_messages(&self, _: &Path, _: &str, _: &str) -> Result<Vec<CommitMessage>> {
        Ok(Vec::new())
    }

    fn diff(&self, _: &Path, _: &str, _: &str) -> Result<ChangeDiff> {
        Ok(ChangeDiff { authored: DIFF.to_owned(), generated: Vec::new() })
    }

    fn working_tree_diff(&self, _: &Path, _: &str) -> Result<ChangeDiff> {
        Err(Error::Git("a triage job reads no working tree".to_owned()))
    }

    fn snapshot_working_tree(&self, _: &Path) -> Result<String> {
        Err(Error::Git("a triage job reads no working tree".to_owned()))
    }
}

/// Model that gives each question its passing choice at a fixed probability.
#[derive(Clone, Copy)]
pub(crate) struct Model(pub(crate) &'static [(&'static str, &'static str, f64)]);

impl ClassifierBackend for Model {
    fn label(&self) -> &str {
        "fixed"
    }

    fn evaluate(&self, _: &ClassificationRequest) -> Result<ClassificationResponse> {
        let answers = self
            .0
            .iter()
            .map(|(question, passing, probability)| {
                let probabilities =
                    BTreeMap::from([((*passing).to_owned(), *probability), ("other".to_owned(), 1.0 - probability)]);
                ((*question).to_owned(), ClassifierAnswer { choice: (*passing).to_owned(), probabilities })
            })
            .collect();
        Ok(ClassificationResponse { model: "fixed".to_owned(), usage: ClassifierUsage::default(), answers })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Origin {
    Internal,
    Fork,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Comments {
    Accepted,
    Refused,
}

/// What the mock GitHub says about pull request 42, whose head is `head` on base `base`.
#[derive(Clone, Copy)]
pub(crate) struct PullRequest {
    pub(crate) ci_conclusion: &'static str,
    pub(crate) reviews: &'static str,
    pub(crate) origin: Origin,
    pub(crate) labels: &'static [&'static str],
    pub(crate) events: &'static str,
    /// The comments already on the pull request.
    pub(crate) comments: &'static str,
    pub(crate) posting: Comments,
}

pub(crate) const UNTOUCHED: PullRequest = PullRequest {
    ci_conclusion: "success",
    reviews: "[]",
    origin: Origin::Internal,
    labels: &[],
    events: "[]",
    comments: "[]",
    posting: Comments::Accepted,
};

impl PullRequest {
    pub(crate) fn serve(self) -> io::Result<Forge> {
        let server = MockHttpServer::with_handler(move |request| self.answer(request))?;
        Ok(Forge(Arc::new(Mutex::new(server))))
    }

    fn answer(&self, request: &RecordedRequest) -> MockResponse {
        let path = request.path.strip_prefix("/repos/acme/app/").unwrap_or(&request.path);
        let found = |body: String| MockResponse::json(200, body);
        match (request.method.as_str(), path) {
            ("GET", "pulls/42") => found(self.payload()),
            ("GET", reviews) if reviews.starts_with("pulls/42/reviews") => found(self.reviews.to_owned()),
            ("GET", events) if events.starts_with("issues/42/events") => found(self.events.to_owned()),
            ("GET", "commits/head/pulls") => {
                found(r#"[{"number":42,"state":"open","head":{"sha":"head","ref":"egregore/12"}}]"#.to_owned())
            }
            ("GET", open) if open.starts_with("pulls?state=open") => found("[]".to_owned()),
            ("GET", runs) if runs.starts_with("actions/runs") => found(
                serde_json::json!({ "workflow_runs": [{
                    "name": "CI", "html_url": "https://ci.example/5", "conclusion": self.ci_conclusion,
                    "created_at": "2026-12-04T10:00:00Z",
                }] })
                .to_string(),
            ),
            ("GET", comments) if comments.starts_with("issues/42/comments") => found(self.comments.to_owned()),
            ("POST", "/graphql") => found(
                r#"{"data":{"repository":{"issue":{"number":12,"title":"Return two","body":"Return 2.",
                    "labels":{"nodes":[]},"blockedBy":{"nodes":[]},"comments":{"nodes":[]}}}}}"#
                    .to_owned(),
            ),
            ("POST" | "PATCH", comment) if comment.contains("comments") && self.posting == Comments::Refused => {
                MockResponse::json(500, "{}")
            }
            ("POST" | "PATCH", _) => MockResponse::json(201, "{}"),
            _ => MockResponse::json(404, "{}"),
        }
    }

    fn payload(&self) -> String {
        let head_repo = match self.origin {
            Origin::Internal => 1,
            Origin::Fork => 2,
        };
        let labels: Vec<serde_json::Value> =
            self.labels.iter().map(|name| serde_json::json!({ "name": name })).collect();
        serde_json::json!({
            "node_id": "PR_1", "number": 42, "title": "Return two", "body": "Closes #12",
            "head": { "sha": "head", "ref": "egregore/12", "repo": { "id": head_repo } },
            "base": { "sha": "base", "ref": "main", "repo": { "id": 1 } },
            "user": { "login": "dev" }, "labels": labels,
        })
        .to_string()
    }
}

/// The mock GitHub and every write it took.
pub(crate) struct Forge(Arc<Mutex<MockHttpServer>>);

impl Forge {
    fn server(&self) -> std::sync::MutexGuard<'_, MockHttpServer> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn adapter(&self) -> Result<GitHubAdapter> {
        let base = self.server().base_url();
        let graphql = format!("{base}/graphql");
        Ok(GitHubAdapter::with_urls(RepoId::parse("acme/app")?, base, graphql, "tok"))
    }

    fn writes(&self) -> Vec<RecordedRequest> {
        let requests = self.server().requests();
        requests.into_iter().filter(|request| request.method != "GET" && request.path != "/graphql").collect()
    }

    /// Returns each write as its method and path, oldest first.
    pub(crate) fn written(&self) -> Vec<String> {
        self.writes()
            .iter()
            .map(|request| format!("{} {}", request.method, request.path.trim_start_matches("/repos/acme/app/")))
            .collect()
    }

    /// Returns the state and description of the `context` status posted on the head.
    pub(crate) fn status(&self, context: &str) -> Option<(String, String)> {
        self.writes().into_iter().filter(|request| request.path.ends_with("/statuses/head")).find_map(|request| {
            let status: serde_json::Value = serde_json::from_str(&request.body).ok()?;
            (status["context"] == context).then_some(())?;
            Some((status["state"].as_str()?.to_owned(), status["description"].as_str()?.to_owned()))
        })
    }

    /// Returns the body of the comment written, whether new or edited.
    pub(crate) fn comment(&self) -> Option<String> {
        let written = self.writes().into_iter().find(|request| request.path.contains("comments"))?;
        let comment: serde_json::Value = serde_json::from_str(&written.body).ok()?;
        comment["body"].as_str().map(str::to_owned)
    }
}

pub(crate) fn posted(state: &str, description: &str) -> Option<(String, String)> {
    Some((state.to_owned(), description.to_owned()))
}

/// The input of a job that `event` started for the pull request.
pub(crate) fn input(checkout: &Checkout, event: &str) -> ReviewTriageInput {
    ReviewTriageInput {
        pr_number: Some(42),
        head_sha: None,
        event_name: event.to_owned(),
        run_url: "https://ci.example/9".to_owned(),
        step_summary: None,
        repo_path: checkout.0.clone(),
        maintainer: "maintainer".to_owned(),
        commit_source: CommitSource::LocalRepo,
        ci: CiEvidence::LatestRun,
    }
}
