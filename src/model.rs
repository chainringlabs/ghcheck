use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize)]
pub struct GraphQLResponse<T> {
    pub data: Data<T>,
}

#[derive(Debug, Deserialize)]
pub struct Data<T> {
    pub search: Search<T>,
}

#[derive(Debug, Deserialize)]
pub struct Search<T> {
    pub nodes: Vec<T>,
    /// Total matches GitHub reports for the query, independent of page size.
    #[serde(rename = "issueCount", default)]
    pub issue_count: Option<u32>,
    /// Absent when the caller did not request it, so an unpaginated response
    /// still deserializes. Absent is treated as "no further pages".
    #[serde(rename = "pageInfo", default)]
    pub page_info: Option<PageInfo>,
}

/// Response to the viewer query: who is authenticated, and their orgs.
#[derive(Debug, Deserialize)]
pub struct ViewerResponse {
    pub data: ViewerData,
}

#[derive(Debug, Deserialize)]
pub struct ViewerData {
    pub viewer: Viewer,
}

#[derive(Debug, Deserialize)]
pub struct Viewer {
    pub login: String,
    /// Required, and its nodes are non-optional: a response without the org
    /// list must fail to parse rather than read as "no organizations".
    pub organizations: Organizations,
}

#[derive(Debug, Deserialize)]
pub struct Organizations {
    pub nodes: Vec<Organization>,
    #[serde(rename = "pageInfo", default)]
    pub page_info: Option<PageInfo>,
}

#[derive(Debug, Deserialize)]
pub struct Organization {
    pub login: String,
}

#[derive(Debug, Deserialize, Default, Clone)]
pub struct PageInfo {
    #[serde(rename = "hasNextPage", default)]
    pub has_next_page: bool,
    #[serde(rename = "endCursor", default)]
    pub end_cursor: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct PullRequest {
    pub number: u32,
    pub title: String,
    pub url: String,
    #[serde(rename = "createdAt")]
    pub created_at: String,
    pub author: Option<Author>,
    pub mergeable: String,
    #[serde(rename = "isDraft")]
    pub is_draft: bool,
    pub repository: Repository,
    pub commits: Commits,
    /// The PR description. Read only to find Renovate's automerge line (see
    /// `PullRequest::action`); never rendered and never serialized — it is
    /// large, and it is untrusted text.
    #[serde(default, skip_serializing)]
    pub body: String,
    /// GitHub's native auto-merge, set when someone clicked "Enable
    /// auto-merge". Null when Renovate does the merging itself.
    #[serde(rename = "autoMergeRequest", default, skip_serializing)]
    pub auto_merge_request: Option<AutoMergeRequest>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct AutoMergeRequest {}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct Author {
    pub login: String,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct Repository {
    #[serde(rename = "nameWithOwner")]
    pub name_with_owner: String,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct Commits {
    pub nodes: Vec<CommitNode>,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct CommitNode {
    pub commit: Commit,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct Commit {
    #[serde(rename = "statusCheckRollup")]
    pub status_check_rollup: Option<StatusCheckRollup>,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct StatusCheckRollup {
    pub state: String,
    pub contexts: Contexts,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct Contexts {
    pub nodes: Vec<CheckContext>,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
#[serde(tag = "__typename")]
pub enum CheckContext {
    CheckRun {
        name: String,
        conclusion: Option<String>,
        status: String,
        #[serde(rename = "detailsUrl")]
        details_url: Option<String>,
    },
    StatusContext {
        context: String,
        state: String,
        #[serde(rename = "targetUrl")]
        target_url: Option<String>,
    },
}

/// A recently-merged PR, used to check post-merge CI on the default branch.
///
/// The post-merge supply-chain scan / docker build+push workflows are triggered
/// by the push to the default branch, so their check suite attaches to the merge
/// commit — not the PR head commit. `merge_commit.status_check_rollup` is that
/// post-merge status.
#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct MergedPullRequest {
    pub number: u32,
    pub title: String,
    pub url: String,
    #[serde(rename = "mergedAt")]
    pub merged_at: String,
    pub author: Option<Author>,
    pub repository: Repository,
    #[serde(rename = "mergeCommit")]
    pub merge_commit: Option<Commit>,
}

/// The CI verdict for a pull request or a merge commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// CI ran and passed.
    Passing,
    /// CI ran and failed.
    Failing,
    /// No verdict yet — still running, not started, absent, or a state this
    /// build does not recognize. Deliberately distinct from `Passing`.
    Unknown,
}

impl Verdict {
    /// Combine two verdicts, keeping the more severe: `Failing` beats
    /// `Unknown` beats `Passing`. Used to reduce over several commits or
    /// checks without letting one green result mask a red one.
    fn worst(self, other: Verdict) -> Verdict {
        match (self, other) {
            (Verdict::Failing, _) | (_, Verdict::Failing) => Verdict::Failing,
            (Verdict::Unknown, _) | (_, Verdict::Unknown) => Verdict::Unknown,
            _ => Verdict::Passing,
        }
    }
}

/// Who has to act for an open pull request to land.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    /// Nothing will merge this without the user.
    You,
    /// Automerge is on and nothing known is blocking it.
    Auto,
    /// Automerge is on, but failing CI or a conflict means it will not land
    /// by itself.
    Stuck,
}

impl Action {
    pub fn as_str(self) -> &'static str {
        match self {
            Action::You => "you",
            Action::Auto => "auto",
            Action::Stuck => "stuck",
        }
    }

    /// Whether the user has something to do. `--needs-me` filters on this.
    pub fn needs_user(self) -> bool {
        !matches!(self, Action::Auto)
    }
}

/// Marker Renovate puts in front of its automerge decision in the PR body:
/// `🚦 **Automerge**: Enabled.` or `🚦 **Automerge**: Disabled by config. …`.
const RENOVATE_AUTOMERGE_MARKER: &str = "**Automerge**:";

/// Whether a Renovate PR body declares automerge enabled.
///
/// The body also carries upstream release notes, which anyone publishing a
/// dependency controls. So one "Enabled" line is not enough: *every* automerge
/// line must say enabled, and there must be at least one. A planted line can
/// then only move a PR towards "needs you", never towards "handled".
fn renovate_automerge_enabled(body: &str) -> bool {
    let mut verdicts = body.lines().filter_map(|line| {
        let (_, rest) = line.split_once(RENOVATE_AUTOMERGE_MARKER)?;
        Some(
            rest.trim_start()
                .to_ascii_lowercase()
                .starts_with("enabled"),
        )
    });
    verdicts.next() == Some(true) && verdicts.all(|enabled| enabled)
}

/// Whether a pull request can be merged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mergeability {
    /// GitHub has determined the PR merges cleanly.
    Clean,
    /// GitHub has determined the PR conflicts.
    Conflicting,
    /// Mergeability has not been determined — still being calculated, or a
    /// state this build does not recognize. Deliberately distinct from `Clean`.
    Unknown,
}

impl CheckContext {
    /// Whether this individual check has already concluded in failure.
    ///
    /// The conclusion set is wider than the rollup's aggregate state, and it
    /// is the authoritative one: a rollup can still read `PENDING` overall
    /// while one of its checks has already given up.
    pub fn has_failed(&self) -> bool {
        match self {
            CheckContext::CheckRun { conclusion, .. } => matches!(
                conclusion.as_deref(),
                Some("FAILURE")
                    | Some("TIMED_OUT")
                    | Some("CANCELLED")
                    | Some("STARTUP_FAILURE")
                    | Some("ACTION_REQUIRED")
            ),
            CheckContext::StatusContext { state, .. } => state == "FAILURE" || state == "ERROR",
        }
    }
}

/// Reduce one check-suite rollup to a verdict.
///
/// Every state that is not explicitly `SUCCESS`, `FAILURE` or `ERROR` — and an
/// absent rollup — is `Unknown` rather than passing. The domain is genuinely
/// tri-state; collapsing it to a boolean is what let "no verdict" be read as
/// "green".
fn rollup_verdict(rollup: Option<&StatusCheckRollup>) -> Verdict {
    let Some(rollup) = rollup else {
        return Verdict::Unknown;
    };
    if rollup.contexts.nodes.iter().any(CheckContext::has_failed) {
        return Verdict::Failing;
    }
    match rollup.state.as_str() {
        "SUCCESS" => Verdict::Passing,
        "FAILURE" | "ERROR" => Verdict::Failing,
        _ => Verdict::Unknown,
    }
}

impl MergedPullRequest {
    pub fn merge_rollup(&self) -> Option<&StatusCheckRollup> {
        self.merge_commit
            .as_ref()
            .and_then(|c| c.status_check_rollup.as_ref())
    }

    pub fn verdict(&self) -> Verdict {
        rollup_verdict(self.merge_rollup())
    }
}

impl PullRequest {
    pub fn author_login(&self) -> &str {
        self.author
            .as_ref()
            .map(|a| a.login.as_str())
            .unwrap_or("?")
    }

    pub fn rollup(&self) -> Option<&StatusCheckRollup> {
        self.commits
            .nodes
            .first()
            .and_then(|n| n.commit.status_check_rollup.as_ref())
    }

    /// The verdict across every commit node the API actually returned.
    ///
    /// `rollup()` reads only `commits.nodes.first()`, and the query asks for
    /// `commits(last: 1)` — a coupling nothing in the type system enforces.
    /// Reading a single node is what let a pushed commit with no checks yet
    /// hide a real `FAILURE` on the commit behind it: anyone able to push to
    /// the PR branch could reset the verdict on demand. Reducing over every
    /// node returned, worst-first, removes that lever.
    pub fn verdict(&self) -> Verdict {
        self.commits
            .nodes
            .iter()
            .map(|node| rollup_verdict(node.commit.status_check_rollup.as_ref()))
            .reduce(Verdict::worst)
            .unwrap_or(Verdict::Unknown)
    }

    pub fn is_failing(&self) -> bool {
        matches!(self.verdict(), Verdict::Failing)
    }

    /// Mergeability as a tri-state.
    ///
    /// `UNKNOWN` means GitHub is still calculating, not that the PR merges
    /// cleanly, and nothing here re-queries — so folding it into "clean" made
    /// an undetermined PR read as fine indefinitely. Unrecognized future
    /// members resolve the same way rather than defaulting to clean.
    pub fn mergeability(&self) -> Mergeability {
        match self.mergeable.as_str() {
            "MERGEABLE" => Mergeability::Clean,
            "CONFLICTING" => Mergeability::Conflicting,
            _ => Mergeability::Unknown,
        }
    }

    /// Whether something other than the user is set to merge this PR.
    ///
    /// The Renovate body line is only believed on a bot-authored PR; otherwise
    /// anyone opening a PR could mark it as handled by pasting the line.
    fn automerge_requested(&self) -> bool {
        self.auto_merge_request.is_some()
            || (self.is_bot() && renovate_automerge_enabled(&self.body))
    }

    /// Who has to act for this PR to land.
    ///
    /// Anything that is not positively known to be automerging is `You`: a
    /// missing or reworded Renovate line, a Dependabot PR, a draft. Showing a
    /// PR as handled when it is not is the failure this column must not have.
    pub fn action(&self) -> Action {
        if self.is_draft || !self.automerge_requested() {
            return Action::You;
        }
        if self.is_failing() || self.mergeability() == Mergeability::Conflicting {
            return Action::Stuck;
        }
        Action::Auto
    }

    pub fn is_bot(&self) -> bool {
        let login = self.author_login();
        login.ends_with("[bot]")
            || login.eq_ignore_ascii_case("renovate")
            || login.eq_ignore_ascii_case("dependabot")
            || login.eq_ignore_ascii_case("mend")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rollup(state: &str) -> Option<StatusCheckRollup> {
        Some(StatusCheckRollup {
            state: state.to_string(),
            contexts: Contexts { nodes: vec![] },
        })
    }

    fn pr_with_commits(rollups: Vec<Option<StatusCheckRollup>>) -> PullRequest {
        PullRequest {
            number: 1,
            title: "t".to_string(),
            url: "u".to_string(),
            created_at: "2026-06-20T10:00:00Z".to_string(),
            author: None,
            mergeable: "MERGEABLE".to_string(),
            is_draft: false,
            repository: Repository {
                name_with_owner: "o/r".to_string(),
            },
            commits: Commits {
                nodes: rollups
                    .into_iter()
                    .map(|r| CommitNode {
                        commit: Commit {
                            status_check_rollup: r,
                        },
                    })
                    .collect(),
            },
            body: String::new(),
            auto_merge_request: None,
        }
    }

    const AUTOMERGE_ON: &str = "🚦 **Automerge**: Enabled.";
    const AUTOMERGE_OFF: &str =
        "🚦 **Automerge**: Disabled by config. Please merge this manually once you are satisfied.";

    fn renovate_pr(body: &str, rollup_state: &str) -> PullRequest {
        let mut pr = pr_with_commits(vec![rollup(rollup_state)]);
        pr.author = Some(Author {
            login: "renovate".to_string(),
        });
        pr.body = format!("## Release notes\n\nstuff\n\n## Configuration\n\n{body}\n");
        pr
    }

    #[test]
    fn renovate_automerge_enabled_is_auto() {
        assert_eq!(renovate_pr(AUTOMERGE_ON, "SUCCESS").action(), Action::Auto);
        // Still running is not stuck.
        assert_eq!(renovate_pr(AUTOMERGE_ON, "PENDING").action(), Action::Auto);
    }

    #[test]
    fn renovate_automerge_disabled_needs_you() {
        assert_eq!(renovate_pr(AUTOMERGE_OFF, "SUCCESS").action(), Action::You);
    }

    #[test]
    fn an_automerge_pr_that_cannot_land_is_stuck() {
        assert_eq!(renovate_pr(AUTOMERGE_ON, "FAILURE").action(), Action::Stuck);
        let mut conflicting = renovate_pr(AUTOMERGE_ON, "SUCCESS");
        conflicting.mergeable = "CONFLICTING".to_string();
        assert_eq!(conflicting.action(), Action::Stuck);
    }

    #[test]
    fn a_bot_pr_with_no_automerge_line_needs_you() {
        // Dependabot, or Renovate rewording its body: never assume handled.
        assert_eq!(renovate_pr("", "SUCCESS").action(), Action::You);
    }

    #[test]
    fn a_human_pr_needs_you_even_if_it_pastes_the_line() {
        let mut pr = renovate_pr(AUTOMERGE_ON, "SUCCESS");
        pr.author = Some(Author {
            login: "someone".to_string(),
        });
        assert_eq!(pr.action(), Action::You);
    }

    #[test]
    fn a_planted_enabled_line_cannot_override_renovates_own() {
        // Release notes sit in the same body and are written upstream.
        let body = format!("{AUTOMERGE_ON}\n\n{AUTOMERGE_OFF}");
        assert_eq!(renovate_pr(&body, "SUCCESS").action(), Action::You);
    }

    #[test]
    fn github_native_auto_merge_counts_for_any_author() {
        let mut pr = pr_with_commits(vec![rollup("SUCCESS")]);
        pr.auto_merge_request = Some(AutoMergeRequest {});
        assert_eq!(pr.action(), Action::Auto);
    }

    #[test]
    fn a_draft_needs_you() {
        let mut pr = renovate_pr(AUTOMERGE_ON, "SUCCESS");
        pr.is_draft = true;
        assert_eq!(pr.action(), Action::You);
    }

    #[test]
    fn the_real_response_shape_deserializes() {
        let pr: PullRequest = serde_json::from_str(
            r#"{"number":1,"title":"t","url":"u","createdAt":"2026-06-20T10:00:00Z",
                "author":{"login":"renovate"},"mergeable":"MERGEABLE","isDraft":false,
                "repository":{"nameWithOwner":"o/r"},"commits":{"nodes":[]},
                "body":"🚦 **Automerge**: Enabled.",
                "autoMergeRequest":{"enabledAt":"2026-06-20T10:00:00Z"}}"#,
        )
        .unwrap();
        assert!(pr.auto_merge_request.is_some());
        assert_eq!(pr.action(), Action::Auto);
        let out = serde_json::to_string(&pr).unwrap();
        assert!(!out.contains("Automerge"), "body was serialized: {out}");
    }

    fn authored_by(login: &str) -> PullRequest {
        let mut pr = pr_with_commits(vec![rollup("SUCCESS")]);
        pr.author = Some(Author {
            login: login.to_string(),
        });
        pr
    }

    #[test]
    fn bot_authors_are_recognized() {
        // GraphQL reports app authors without the suffix ("renovate"); REST and
        // some integrations report it with ("renovate[bot]"). Both must count.
        for login in [
            "renovate[bot]",
            "dependabot[bot]",
            "some-new-app[bot]",
            "renovate",
            "Renovate",
            "dependabot",
            "mend",
        ] {
            assert!(authored_by(login).is_bot(), "{login} not seen as a bot");
        }
    }

    #[test]
    fn humans_and_missing_authors_are_not_bots() {
        for login in ["alice", "renovate-fan", "bot", "[bot]alice"] {
            assert!(!authored_by(login).is_bot(), "{login} seen as a bot");
        }
        // A deleted account comes back as a null author.
        let ghost = pr_with_commits(vec![]);
        assert_eq!(ghost.author_login(), "?");
        assert!(!ghost.is_bot());
    }

    #[test]
    fn every_failed_conclusion_counts_and_no_other_does() {
        let run = |conclusion: Option<&str>| CheckContext::CheckRun {
            name: "c".to_string(),
            conclusion: conclusion.map(str::to_string),
            status: "COMPLETED".to_string(),
            details_url: None,
        };
        for failed in [
            "FAILURE",
            "TIMED_OUT",
            "CANCELLED",
            "STARTUP_FAILURE",
            "ACTION_REQUIRED",
        ] {
            assert!(run(Some(failed)).has_failed(), "{failed} not a failure");
        }
        for fine in ["SUCCESS", "SKIPPED", "NEUTRAL"] {
            assert!(!run(Some(fine)).has_failed(), "{fine} read as a failure");
        }
        assert!(!run(None).has_failed(), "a running check read as failed");

        let status = |state: &str| CheckContext::StatusContext {
            context: "c".to_string(),
            state: state.to_string(),
            target_url: None,
        };
        assert!(status("FAILURE").has_failed() && status("ERROR").has_failed());
        assert!(!status("SUCCESS").has_failed() && !status("PENDING").has_failed());
    }

    #[test]
    fn a_failure_on_any_returned_commit_is_reported() {
        // The query asks for commits(last: 1) and rollup() reads .first() — an
        // invariant nothing enforces. When a pushed commit carries no checks
        // yet, reading only one node let a real FAILURE go unseen. Whatever
        // nodes GitHub returns, a FAILURE among them must surface.
        let pr = pr_with_commits(vec![None, rollup("FAILURE")]);
        assert!(
            pr.is_failing(),
            "FAILURE on a returned commit was not reported"
        );
    }

    #[test]
    fn a_null_rollup_is_not_treated_as_passing() {
        let pr = pr_with_commits(vec![None]);
        assert_ne!(
            pr.verdict(),
            Verdict::Passing,
            "absent verdict aliased onto passing"
        );
    }

    #[test]
    fn an_unrecognized_state_is_not_treated_as_passing() {
        // A member GitHub adds later must not default to green.
        let pr = pr_with_commits(vec![rollup("SOME_NEW_STATE")]);
        assert_ne!(pr.verdict(), Verdict::Passing);
    }

    #[test]
    fn pending_is_unknown_not_passing_and_not_failing() {
        let pr = pr_with_commits(vec![rollup("PENDING")]);
        assert_eq!(pr.verdict(), Verdict::Unknown);
        assert!(
            !pr.is_failing(),
            "PENDING must not be reported as a failure"
        );
    }

    fn pr_mergeable(state: &str) -> PullRequest {
        let mut pr = pr_with_commits(vec![rollup("SUCCESS")]);
        pr.mergeable = state.to_string();
        pr
    }

    #[test]
    fn unknown_mergeability_is_not_treated_as_clean() {
        // MergeableState::UNKNOWN means "still being calculated", not "merges
        // cleanly", and this codebase never re-queries — so an UNKNOWN observed
        // once would otherwise read as clean forever.
        assert_eq!(
            pr_mergeable("UNKNOWN").mergeability(),
            Mergeability::Unknown
        );
    }

    #[test]
    fn an_unrecognized_mergeable_state_is_not_treated_as_clean() {
        assert_eq!(
            pr_mergeable("SOME_NEW_STATE").mergeability(),
            Mergeability::Unknown
        );
    }

    #[test]
    fn known_mergeable_states_map_directly() {
        assert_eq!(
            pr_mergeable("MERGEABLE").mergeability(),
            Mergeability::Clean
        );
        assert_eq!(
            pr_mergeable("CONFLICTING").mergeability(),
            Mergeability::Conflicting
        );
    }

    #[test]
    fn success_is_passing() {
        assert_eq!(
            pr_with_commits(vec![rollup("SUCCESS")]).verdict(),
            Verdict::Passing
        );
    }

    #[test]
    fn a_concluded_failed_context_outranks_a_non_failure_aggregate() {
        // A rollup whose aggregate is not FAILURE but which contains a context
        // that has already concluded failed is Failing, not Unknown.
        let pr = PullRequest {
            commits: Commits {
                nodes: vec![CommitNode {
                    commit: Commit {
                        status_check_rollup: Some(StatusCheckRollup {
                            state: "PENDING".to_string(),
                            contexts: Contexts {
                                nodes: vec![CheckContext::CheckRun {
                                    name: "build".to_string(),
                                    conclusion: Some("TIMED_OUT".to_string()),
                                    status: "COMPLETED".to_string(),
                                    details_url: None,
                                }],
                            },
                        }),
                    },
                }],
            },
            ..pr_with_commits(vec![])
        };
        assert_eq!(pr.verdict(), Verdict::Failing);
    }

    #[test]
    fn merged_pr_null_rollup_is_not_passing() {
        let m = MergedPullRequest {
            number: 1,
            title: "t".to_string(),
            url: "u".to_string(),
            merged_at: "2026-06-20T10:00:00Z".to_string(),
            author: None,
            repository: Repository {
                name_with_owner: "o/r".to_string(),
            },
            merge_commit: None,
        };
        assert_eq!(m.verdict(), Verdict::Unknown);
    }
}
