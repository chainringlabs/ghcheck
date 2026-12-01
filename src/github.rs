use crate::model::{
    GraphQLResponse, MergedPullRequest, PullRequest, Search, Viewer, ViewerResponse,
};
use anyhow::{Context, Result};
use jiff::{SignedDuration, Timestamp};
use std::process::Command;

/// Maximum number of characters of child-process stderr echoed into an error.
const MAX_STDERR_CHARS: usize = 2048;

/// Render child-process stderr for inclusion in an error message.
///
/// `gh`'s stderr is not this process's own text: it can carry whatever an
/// upstream response persuaded `gh` to print. Encode it before it reaches the
/// terminal, and cap it so a child that floods stderr cannot flood the
/// operator's screen.
fn describe_stderr(stderr: &[u8]) -> String {
    let lossy = String::from_utf8_lossy(stderr);
    let encoded = crate::text::sanitize(lossy.trim());
    if encoded.chars().count() <= MAX_STDERR_CHARS {
        return encoded;
    }
    let head: String = encoded.chars().take(MAX_STDERR_CHARS).collect();
    format!("{head}… (truncated)")
}

/// Hard ceiling on records accumulated across pages, so a looping or
/// pathological cursor cannot spin forever.
const MAX_RECORDS: usize = 2000;

/// Longest login GitHub allows for a user or organization.
const MAX_LOGIN_LEN: usize = 39;

/// Walk a paginated search to exhaustion.
///
/// GitHub's search returns a *relevance-ordered page*, not a complete set.
/// Consuming only the first page meant a repository's true latest merge could
/// be absent with nothing to indicate anything had been dropped — and
/// `latest_failing_per_repo`'s correctness depends on observing exactly that
/// record. Paginating removes the possibility rather than reducing its odds.
///
/// A response with no `pageInfo` is treated as a single complete page, so an
/// endpoint that does not return one still works.
fn paginate<T, F>(mut fetch_page: F) -> Result<Vec<T>>
where
    F: FnMut(Option<&str>) -> Result<Search<T>>,
{
    let mut cursor: Option<String> = None;
    let mut all: Vec<T> = Vec::new();

    loop {
        let page = fetch_page(cursor.as_deref())?;
        let info = page.page_info.clone().unwrap_or_default();
        all.extend(page.nodes);

        if !info.has_next_page {
            // GitHub's search caps at 1000 results regardless of paging, so a
            // larger issueCount is a real signal that the answer is partial.
            if let Some(total) = page.issue_count {
                if (all.len() as u32) < total {
                    eprintln!(
                        "⚠ search reported {total} matches but only {} were retrievable; \
                         post-merge status may be incomplete",
                        all.len()
                    );
                }
            }
            return Ok(all);
        }

        // Fail loudly rather than return a quietly short list.
        if all.len() >= MAX_RECORDS {
            anyhow::bail!(
                "more than {MAX_RECORDS} records returned for one query — \
                 narrow the window rather than trusting a truncated result"
            );
        }
        cursor = Some(info.end_cursor.ok_or_else(|| {
            anyhow::anyhow!("search reported another page but returned no end cursor")
        })?);
    }
}

const QUERY_TEMPLATE: &str = r#"
query($q: String!, $cursor: String) {
  search(query: $q, type: ISSUE, first: 100, after: $cursor) {
    issueCount
    pageInfo { hasNextPage endCursor }
    nodes {
      ... on PullRequest {
        number
        title
        url
        createdAt
        author { login }
        mergeable
        isDraft
        body
        autoMergeRequest { enabledAt }
        repository { nameWithOwner }
        commits(last: 1) {
          nodes {
            commit {
              statusCheckRollup {
                state
                contexts(first: 50) {
                  nodes {
                    __typename
                    ... on CheckRun {
                      name
                      conclusion
                      status
                      detailsUrl
                    }
                    ... on StatusContext {
                      context
                      state
                      targetUrl
                    }
                  }
                }
              }
            }
          }
        }
      }
    }
  }
}
"#;

/// The authenticated user's login and their organizations, in one request.
///
/// This used to be two REST calls (`user`, then `user/orgs`); asking for both
/// under `viewer` halves the round trips spent before any search can start.
const VIEWER_QUERY: &str = r#"
query($cursor: String) {
  viewer {
    login
    organizations(first: 100, after: $cursor) {
      nodes { login }
      pageInfo { hasNextPage endCursor }
    }
  }
}
"#;

/// Run `gh api graphql` with the given arguments and return its stdout.
fn run_graphql(args: Vec<String>) -> Result<Vec<u8>> {
    let output = Command::new("gh")
        .args(args)
        .output()
        .context("failed to invoke gh — is the GitHub CLI installed and authenticated?")?;

    if !output.status.success() {
        anyhow::bail!(
            "`gh api graphql` failed: {}",
            describe_stderr(&output.stderr)
        );
    }
    Ok(output.stdout)
}

/// Parse one page of the viewer query.
///
/// A null organization node fails the parse rather than being skipped: an org
/// quietly missing from the scope is the failure this lookup must not have.
fn parse_viewer(stdout: &[u8]) -> Result<Viewer> {
    let response: ViewerResponse =
        serde_json::from_slice(stdout).context("failed to parse gh viewer response")?;
    Ok(response.data.viewer)
}

/// Build the argv for one page of the viewer query. Split out for the same
/// reason as `graphql_args`: a dropped cursor would re-fetch page one forever.
fn viewer_args(cursor: Option<&str>) -> Vec<String> {
    let mut args = vec![
        "api".to_string(),
        "graphql".to_string(),
        "-f".to_string(),
        format!("query={VIEWER_QUERY}"),
    ];
    if let Some(cursor) = cursor {
        args.push("-f".to_string());
        args.push(format!("cursor={cursor}"));
    }
    args
}

fn viewer_page(cursor: Option<&str>) -> Result<Viewer> {
    parse_viewer(&run_graphql(viewer_args(cursor))?)
}

/// The owners searched when `--owner` is not given: the authenticated user
/// plus every organization they belong to.
///
/// A failure here is an error, never a shorter list: silently narrowing the
/// scope to the personal account is how repos that moved to an org vanished
/// from the output with nothing to say so.
pub fn default_owners() -> Result<Vec<String>> {
    collect_owners(viewer_page)
}

/// Walk the viewer's organizations to exhaustion. Split from `default_owners`
/// so the paging is testable without spawning a subprocess.
fn collect_owners<F>(mut fetch_page: F) -> Result<Vec<String>>
where
    F: FnMut(Option<&str>) -> Result<Viewer>,
{
    let mut owners: Vec<String> = Vec::new();
    let mut cursor: Option<String> = None;

    loop {
        let viewer = fetch_page(cursor.as_deref())?;
        if owners.is_empty() {
            if viewer.login.trim().is_empty() {
                anyhow::bail!("gh returned empty username — run `gh auth login`");
            }
            owners.push(viewer.login);
        }
        owners.extend(viewer.organizations.nodes.into_iter().map(|org| org.login));

        let info = viewer.organizations.page_info.unwrap_or_default();
        if !info.has_next_page {
            return Ok(owners);
        }
        if owners.len() >= MAX_RECORDS {
            anyhow::bail!("more than {MAX_RECORDS} organizations returned — refusing to continue");
        }
        cursor = Some(info.end_cursor.ok_or_else(|| {
            anyhow::anyhow!("organization list reported another page but returned no end cursor")
        })?);
    }
}

/// Build the owner part of a search query: one `user:` qualifier per owner.
///
/// GitHub ORs repeated `user:` qualifiers, and `user:` matches organizations
/// as well as user accounts, so one query covers every owner.
///
/// Each login is interpolated into the search string, so it is held to the
/// characters a GitHub login can contain. Anything else — a space above all —
/// would let an owner value smuggle in extra qualifiers and change what the
/// query means.
fn owner_qualifiers(owners: &[String]) -> Result<String> {
    let mut seen: Vec<String> = Vec::new();
    for owner in owners {
        let valid = !owner.is_empty()
            && owner.len() <= MAX_LOGIN_LEN
            && owner.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
        if !valid {
            anyhow::bail!(
                "invalid owner {:?}: expected a GitHub user or organization login",
                crate::text::sanitize(owner)
            );
        }
        let lower = owner.to_ascii_lowercase();
        if !seen.contains(&lower) {
            seen.push(lower);
        }
    }
    if seen.is_empty() {
        anyhow::bail!("no owners to search");
    }
    Ok(seen
        .iter()
        .map(|owner| format!("user:{owner}"))
        .collect::<Vec<_>>()
        .join(" "))
}

pub fn fetch_prs(owners: &[String]) -> Result<Vec<PullRequest>> {
    let search = format!("is:pr is:open archived:false {}", owner_qualifiers(owners)?);
    paginate(|cursor| search_page::<PullRequest>(QUERY_TEMPLATE, &search, cursor))
}

/// Build the argv for one `gh api graphql` page request.
///
/// Split out from `search_page` so the cursor wiring is testable without
/// spawning a subprocess: dropping the `cursor=` variable would silently
/// re-fetch page one forever, which looks identical to "no more pages".
fn graphql_args(query: &str, search: &str, cursor: Option<&str>) -> Vec<String> {
    let mut args = vec![
        "api".to_string(),
        "graphql".to_string(),
        "-f".to_string(),
        format!("query={query}"),
        "-f".to_string(),
        format!("q={search}"),
    ];
    if let Some(cursor) = cursor {
        args.push("-f".to_string());
        args.push(format!("cursor={cursor}"));
    }
    args
}

/// Run one page of a search query through `gh api graphql`.
fn search_page<T: serde::de::DeserializeOwned>(
    query: &str,
    search: &str,
    cursor: Option<&str>,
) -> Result<Search<T>> {
    parse_search(&run_graphql(graphql_args(query, search, cursor))?)
}

/// Parse one search response. Split out so the shape GitHub actually returns
/// can be pinned by a fixture without spawning `gh`.
fn parse_search<T: serde::de::DeserializeOwned>(stdout: &[u8]) -> Result<Search<T>> {
    let response: GraphQLResponse<T> =
        serde_json::from_slice(stdout).context("failed to parse gh GraphQL response")?;
    Ok(response.data.search)
}

const MERGED_QUERY_TEMPLATE: &str = r#"
query($q: String!, $cursor: String) {
  search(query: $q, type: ISSUE, first: 100, after: $cursor) {
    issueCount
    pageInfo { hasNextPage endCursor }
    nodes {
      ... on PullRequest {
        number
        title
        url
        mergedAt
        author { login }
        repository { nameWithOwner }
        mergeCommit {
          statusCheckRollup {
            state
            contexts(first: 50) {
              nodes {
                __typename
                ... on CheckRun {
                  name
                  conclusion
                  status
                  detailsUrl
                }
                ... on StatusContext {
                  context
                  state
                  targetUrl
                }
              }
            }
          }
        }
      }
    }
  }
}
"#;

/// The UTC calendar days (`YYYY-MM-DD`, oldest first) covering the post-merge
/// lookback window: the day `lookback_days` ago through today, inclusive.
///
/// Together they cover exactly what `merged:>=<oldest day>` covers. The window
/// is cut into days so each can be searched concurrently — see
/// `fetch_merged_prs`.
pub fn merged_window_days(now: Timestamp, lookback_days: i64) -> Vec<String> {
    (0..=lookback_days.max(0))
        .rev()
        .map(|back| {
            (now - SignedDuration::from_hours(24 * back))
                .strftime("%Y-%m-%d")
                .to_string()
        })
        .collect()
}

/// The search string for PRs merged on one UTC day.
fn merged_search(owner_qualifiers: &str, day: &str) -> String {
    format!("is:pr is:merged archived:false {owner_qualifiers} merged:{day}")
}

/// Join a fetch thread, turning a panic into an error instead of unwinding.
fn join_fetch<T>(handle: std::thread::ScopedJoinHandle<'_, Result<T>>) -> Result<T> {
    handle
        .join()
        .unwrap_or_else(|_| Err(anyhow::anyhow!("a GitHub fetch thread panicked")))
}

/// Fetch PRs merged on any of `days` (`YYYY-MM-DD`, from `merged_window_days`),
/// so we can inspect post-merge CI on the default branch. The merge-commit
/// check suite is the supply-chain scan / docker build+push that runs after
/// the PR lands.
///
/// One search per day, all running at once. A single `merged:>=<since>` search
/// has to be paged serially — each page needs the previous page's cursor — and
/// every page is slow because each node carries a check rollup; that one
/// search was most of the tool's runtime. Days do not depend on each other, so
/// they can overlap. A day with more than one page still paginates, and any
/// day failing fails the whole fetch: a missing day could hide the very merge
/// `latest_failing_per_repo` needs to see.
pub fn fetch_merged_prs(owners: &[String], days: &[String]) -> Result<Vec<MergedPullRequest>> {
    let qualifiers = owner_qualifiers(owners)?;
    let searches: Vec<String> = days
        .iter()
        .map(|day| merged_search(&qualifiers, day))
        .collect();

    fetch_concurrently(&searches, |search| {
        paginate(|cursor| search_page::<MergedPullRequest>(MERGED_QUERY_TEMPLATE, search, cursor))
    })
}

/// Run `fetch` for every search at once and concatenate the results in the
/// order the searches were given.
///
/// All or nothing: one search failing (or panicking) fails the lot, because a
/// partial answer is indistinguishable from a complete one downstream. The
/// fetcher is a parameter so this is testable without spawning `gh`.
fn fetch_concurrently<T, F>(searches: &[String], fetch: F) -> Result<Vec<T>>
where
    T: Send,
    F: Fn(&str) -> Result<Vec<T>> + Sync,
{
    let fetch = &fetch;
    std::thread::scope(|scope| {
        let handles: Vec<_> = searches
            .iter()
            .map(|search| scope.spawn(move || fetch(search)))
            .collect();

        let mut all = Vec::new();
        for handle in handles {
            all.extend(join_fetch(handle)?);
        }
        Ok(all)
    })
}

/// Fetch the open PRs and the recently merged PRs at the same time.
///
/// The two are independent, so the open-PR search rides alongside the merged
/// ones instead of in front of them.
pub fn fetch_all(
    owners: &[String],
    merged_days: &[String],
) -> Result<(Vec<PullRequest>, Vec<MergedPullRequest>)> {
    std::thread::scope(|scope| {
        let open = scope.spawn(|| fetch_prs(owners));
        let merged = fetch_merged_prs(owners, merged_days);
        Ok((join_fetch(open)?, merged?))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::PageInfo;

    fn page(nodes: Vec<u32>, next: Option<&str>, total: Option<u32>) -> Search<u32> {
        Search {
            nodes,
            issue_count: total,
            page_info: Some(PageInfo {
                has_next_page: next.is_some(),
                end_cursor: next.map(|c| c.to_string()),
            }),
        }
    }

    fn owners(logins: &[&str]) -> Vec<String> {
        logins.iter().map(|l| l.to_string()).collect()
    }

    #[test]
    fn owner_qualifiers_cover_every_owner() {
        // The regression this guards: searching only the personal account
        // reported "no PRs" while every repo that had moved to an org had some.
        assert_eq!(
            owner_qualifiers(&owners(&["me", "my-org", "other-org"])).unwrap(),
            "user:me user:my-org user:other-org"
        );
    }

    #[test]
    fn owner_qualifiers_drop_case_insensitive_duplicates() {
        assert_eq!(
            owner_qualifiers(&owners(&["ChainRingLabs", "chainringlabs"])).unwrap(),
            "user:chainringlabs"
        );
    }

    #[test]
    fn owner_qualifiers_reject_anything_that_could_extend_the_query() {
        for hostile in ["", "me is:closed", "me\nuser:x", "a:b", "a/b", "a\"b"] {
            assert!(
                owner_qualifiers(&owners(&[hostile])).is_err(),
                "accepted {hostile:?}"
            );
        }
        assert!(owner_qualifiers(&owners(&[&"a".repeat(40)])).is_err());
    }

    #[test]
    fn owner_qualifiers_refuse_an_empty_scope() {
        // An ownerless query would search all of GitHub.
        assert!(owner_qualifiers(&[]).is_err());
    }

    fn viewer_json(login: &str, orgs: &[&str], next: Option<&str>) -> String {
        let nodes: Vec<String> = orgs
            .iter()
            .map(|org| format!(r#"{{"login":"{org}"}}"#))
            .collect();
        let cursor = next.map_or("null".to_string(), |c| format!(r#""{c}""#));
        format!(
            r#"{{"data":{{"viewer":{{"login":"{login}","organizations":{{"nodes":[{}],
                "pageInfo":{{"hasNextPage":{},"endCursor":{cursor}}}}}}}}}}}"#,
            nodes.join(","),
            next.is_some()
        )
    }

    #[test]
    fn default_owners_are_the_login_then_every_org() {
        let all = collect_owners(|_| {
            parse_viewer(viewer_json("me", &["my-org", "other-org"], None).as_bytes())
        })
        .unwrap();
        assert_eq!(all, owners(&["me", "my-org", "other-org"]));
    }

    #[test]
    fn default_owners_follow_the_org_cursor_without_repeating_the_login() {
        let mut calls = 0usize;
        let all = collect_owners(|cursor| {
            calls += 1;
            let page = match cursor {
                None => viewer_json("me", &["org-a"], Some("c1")),
                Some("c1") => viewer_json("me", &["org-b"], None),
                other => panic!("unexpected cursor {other:?}"),
            };
            parse_viewer(page.as_bytes())
        })
        .unwrap();
        assert_eq!(all, owners(&["me", "org-a", "org-b"]));
        assert_eq!(calls, 2);
    }

    #[test]
    fn a_user_with_no_orgs_still_searches_their_own_account() {
        let all = collect_owners(|_| parse_viewer(viewer_json("me", &[], None).as_bytes()));
        assert_eq!(all.unwrap(), owners(&["me"]));
    }

    #[test]
    fn a_failed_or_malformed_org_lookup_is_an_error_not_a_shorter_list() {
        // Falling back to personal-only is how org repos vanished before.
        assert!(collect_owners(|_| anyhow::bail!("gh failed")).is_err());
        let null_org = r#"{"data":{"viewer":{"login":"me","organizations":{"nodes":[null]}}}}"#;
        assert!(parse_viewer(null_org.as_bytes()).is_err());
        let no_orgs_field = r#"{"data":{"viewer":{"login":"me"}}}"#;
        assert!(parse_viewer(no_orgs_field.as_bytes()).is_err());
        assert!(
            collect_owners(|_| parse_viewer(viewer_json("", &["org-a"], None).as_bytes())).is_err()
        );
    }

    #[test]
    fn the_viewer_query_pages_its_organizations() {
        assert!(VIEWER_QUERY.contains("$cursor: String"));
        assert!(VIEWER_QUERY.contains("after: $cursor"));
        assert!(VIEWER_QUERY.contains("hasNextPage") && VIEWER_QUERY.contains("endCursor"));
    }

    #[test]
    fn merged_window_days_cover_the_lookback_through_today() {
        // Must match what `merged:>=<7 days ago>` covered: 8 UTC days, no gaps,
        // including across a month boundary.
        let now: Timestamp = "2026-12-02T15:30:00Z".parse().unwrap();
        assert_eq!(
            merged_window_days(now, 7),
            owners(&[
                "2026-11-25",
                "2026-11-26",
                "2026-11-27",
                "2026-11-28",
                "2026-11-29",
                "2026-11-30",
                "2026-12-01",
                "2026-12-02",
            ])
        );
        assert_eq!(merged_window_days(now, 0), owners(&["2026-12-02"]));
    }

    #[test]
    fn each_merged_search_is_scoped_to_one_day_and_every_owner() {
        assert_eq!(
            merged_search("user:me user:my-org", "2026-11-30"),
            "is:pr is:merged archived:false user:me user:my-org merged:2026-11-30"
        );
    }

    #[test]
    fn concurrent_fetch_returns_every_searchs_results_in_search_order() {
        // Later searches finish first here; the result must not depend on it.
        let searches = owners(&["a", "b", "c"]);
        let all = fetch_concurrently(&searches, |search| {
            let delay = match search {
                "a" => 60,
                "b" => 30,
                _ => 0,
            };
            std::thread::sleep(std::time::Duration::from_millis(delay));
            Ok(vec![format!("{search}1"), format!("{search}2")])
        })
        .unwrap();
        assert_eq!(all, owners(&["a1", "a2", "b1", "b2", "c1", "c2"]));
    }

    #[test]
    fn concurrent_fetch_actually_overlaps() {
        // The point of the change: N searches must not cost N round trips.
        let searches: Vec<String> = (0..8).map(|i| i.to_string()).collect();
        let started = std::time::Instant::now();
        fetch_concurrently(&searches, |_| {
            std::thread::sleep(std::time::Duration::from_millis(100));
            Ok(vec![0u8])
        })
        .unwrap();
        assert!(
            started.elapsed() < std::time::Duration::from_millis(500),
            "8 x 100ms fetches took {:?} — they ran serially",
            started.elapsed()
        );
    }

    #[test]
    fn one_failed_search_fails_the_whole_fetch() {
        // A day silently missing could hide the one merge that matters.
        for failing in ["a", "b", "c"] {
            let result = fetch_concurrently(&owners(&["a", "b", "c"]), |search| {
                if search == failing {
                    anyhow::bail!("gh failed for {search}");
                }
                Ok(vec![search.to_string()])
            });
            let err = result.expect_err("a partial result was returned");
            assert!(format!("{err}").contains(failing), "wrong error: {err}");
        }
    }

    #[test]
    fn a_panicking_search_is_an_error_not_a_crash_or_a_partial_result() {
        let result = fetch_concurrently(&owners(&["a", "b"]), |search| {
            if search == "b" {
                panic!("simulated fetch panic (expected in this test)");
            }
            Ok(vec![search.to_string()])
        });
        assert!(result.is_err());
    }

    #[test]
    fn no_searches_means_no_results() {
        let all: Vec<u8> = fetch_concurrently(&[], |_| anyhow::bail!("must not run")).unwrap();
        assert!(all.is_empty());
    }

    #[test]
    fn the_org_cursor_is_passed_through_to_gh() {
        let first = viewer_args(None);
        assert!(!first.iter().any(|a| a.starts_with("cursor=")));
        assert!(first.iter().any(|a| a.starts_with("query=")));

        let next = viewer_args(Some("ORGCURSOR"));
        assert!(
            next.iter().any(|a| a == "cursor=ORGCURSOR"),
            "cursor was not forwarded to gh: {next:?}"
        );
        assert_eq!(next.iter().filter(|a| *a == "-f").count(), 2);
    }

    const OPEN_FIXTURE: &[u8] = include_bytes!("../tests/fixtures/open.json");
    const MERGED_FIXTURE: &[u8] = include_bytes!("../tests/fixtures/merged.json");

    #[test]
    fn a_full_open_search_response_deserializes() {
        use crate::model::{Action, CheckContext, Verdict};
        let search: Search<PullRequest> = parse_search(OPEN_FIXTURE).unwrap();
        assert_eq!(search.issue_count, Some(4));
        assert!(!search.page_info.unwrap().has_next_page);
        let by_number = |n: u32| search.nodes.iter().find(|p| p.number == n).unwrap();

        let human = by_number(1);
        assert_eq!(human.repository.name_with_owner, "o/app");
        assert_eq!(human.author_login(), "alice");
        assert_eq!(human.verdict(), Verdict::Passing);
        assert_eq!(human.action(), Action::You);

        // Both context kinds, and the fields each one carries.
        let failing = by_number(2);
        let contexts = &failing.rollup().unwrap().contexts.nodes;
        assert!(contexts.iter().any(|c| matches!(
            c,
            CheckContext::CheckRun { name, conclusion: Some(conclusion), details_url: Some(_), .. }
                if name == "build" && conclusion == "FAILURE"
        )));
        assert!(contexts.iter().any(|c| matches!(
            c,
            CheckContext::StatusContext { context, state, target_url: Some(_) }
                if context == "ci/legacy" && state == "SUCCESS"
        )));
        assert!(failing.is_bot());
        assert_eq!(failing.action(), Action::Stuck);

        assert_eq!(by_number(3).action(), Action::Auto);
        assert!(by_number(4).is_draft);
        assert_eq!(by_number(4).verdict(), Verdict::Unknown);
    }

    #[test]
    fn a_full_merged_search_response_deserializes() {
        use crate::model::Verdict;
        let search: Search<MergedPullRequest> = parse_search(MERGED_FIXTURE).unwrap();
        let by_number = |n: u32| search.nodes.iter().find(|p| p.number == n).unwrap();

        assert_eq!(by_number(10).verdict(), Verdict::Failing);
        assert_eq!(by_number(10).merged_at, "2026-11-29T10:00:00Z");
        assert_eq!(by_number(11).verdict(), Verdict::Passing);
        // A merge commit with no rollup, and no merge commit at all.
        assert_eq!(by_number(12).verdict(), Verdict::Unknown);
        assert_eq!(by_number(13).verdict(), Verdict::Unknown);
        assert!(by_number(13).merge_commit.is_none());
    }

    #[test]
    fn a_response_missing_the_search_payload_is_an_error() {
        assert!(parse_search::<PullRequest>(br#"{"data":{}}"#).is_err());
        assert!(parse_search::<PullRequest>(b"not json").is_err());
    }

    #[test]
    fn fetch_merged_prs_validates_owners_before_spawning_anything() {
        assert!(fetch_merged_prs(&owners(&["me is:closed"]), &owners(&["2026-11-30"])).is_err());
    }

    /// The truncation signals must be present in the documents actually sent
    /// to GitHub. The paginate() tests below drive a synthetic closure, so
    /// without this a revert of the query strings — the original defect —
    /// would leave every other test green.
    #[test]
    fn both_query_documents_request_the_truncation_signals() {
        for (name, doc) in [
            ("QUERY_TEMPLATE", QUERY_TEMPLATE),
            ("MERGED_QUERY_TEMPLATE", MERGED_QUERY_TEMPLATE),
        ] {
            assert!(
                doc.contains("issueCount"),
                "{name} does not request issueCount"
            );
            assert!(
                doc.contains("hasNextPage") && doc.contains("endCursor"),
                "{name} does not request pageInfo {{ hasNextPage endCursor }}"
            );
            assert!(
                doc.contains("$cursor: String") && doc.contains("after: $cursor"),
                "{name} does not accept or apply a cursor"
            );
        }
    }

    #[test]
    fn the_cursor_is_passed_through_to_gh() {
        // Dropping the cursor variable would silently re-request page one
        // forever, which is indistinguishable from "no further pages".
        let first = graphql_args("Q", "is:pr", None);
        assert!(
            !first.iter().any(|a| a.starts_with("cursor=")),
            "first page should not send a cursor: {first:?}"
        );

        let next = graphql_args("Q", "is:pr", Some("CURSOR1"));
        assert!(
            next.iter().any(|a| a == "cursor=CURSOR1"),
            "cursor was not forwarded to gh: {next:?}"
        );
        assert_eq!(
            next.iter().filter(|a| *a == "-f").count(),
            3,
            "cursor was not passed as its own -f variable: {next:?}"
        );
    }

    #[test]
    fn paginate_walks_every_page() {
        // GitHub search returns a relevance-ordered PAGE, not a complete set.
        // Stopping after the first one is how a repository's true latest merge
        // goes missing with no signal that anything was dropped.
        let mut seen = 0usize;
        let all = paginate(|cursor| {
            seen += 1;
            Ok(match cursor {
                None => page(vec![1, 2], Some("c1"), Some(5)),
                Some("c1") => page(vec![3, 4], Some("c2"), Some(5)),
                _ => page(vec![5], None, Some(5)),
            })
        })
        .unwrap();
        assert_eq!(all, vec![1, 2, 3, 4, 5], "pagination dropped records");
        assert_eq!(seen, 3, "did not follow the cursor to exhaustion");
    }

    #[test]
    fn paginate_handles_a_response_without_page_info() {
        // An unpaginated response must still deserialize and be treated as one
        // complete page, so a server that omits pageInfo does not break the tool.
        let all = paginate(|_| {
            Ok(Search {
                nodes: vec![7, 8],
                issue_count: None,
                page_info: None,
            })
        })
        .unwrap();
        assert_eq!(all, vec![7, 8]);
    }

    #[test]
    fn paginate_fails_loudly_rather_than_truncating_silently() {
        // A cursor that never terminates must produce a visible error, not a
        // quietly short list. Converting a silently wrong answer into an
        // obviously failed one is the whole point.
        let err = paginate(|_| Ok(page(vec![0u32; 500], Some("forever"), None)))
            .expect_err("runaway pagination was not caught");
        assert!(
            format!("{err}").contains("records"),
            "unhelpful error: {err}"
        );
    }

    #[test]
    fn paginate_reports_a_cursor_that_promises_more_but_gives_none() {
        let err = paginate(|_| {
            Ok(Search {
                nodes: vec![1u32],
                issue_count: None,
                page_info: Some(PageInfo {
                    has_next_page: true,
                    end_cursor: None,
                }),
            })
        })
        .expect_err("missing cursor was not caught");
        assert!(
            format!("{err}").contains("cursor"),
            "unhelpful error: {err}"
        );
    }

    /// A hostile stderr: clear screen, home cursor, green "all is well", then
    /// an OSC window-title set. On a real terminal this paints a reassuring lie
    /// at the moment the fetch has actually failed.
    const HOSTILE: &[u8] =
        b"\x1b[2J\x1b[H\x1b[32mHTTP 200: everything is fine\x1b[0m\x1b]0;pwned\x07";

    #[test]
    fn describe_stderr_encodes_terminal_control_sequences() {
        let out = describe_stderr(HOSTILE);
        assert!(!out.contains('\u{1b}'), "ESC survived: {out:?}");
        assert!(!out.contains('\u{7}'), "BEL survived: {out:?}");
    }

    #[test]
    fn describe_stderr_keeps_the_readable_message() {
        // Encoding must not destroy the diagnostic — the operator still needs
        // to know what gh said.
        assert!(describe_stderr(HOSTILE).contains("HTTP 200: everything is fine"));
        assert_eq!(
            describe_stderr(b"  gh: not authenticated  "),
            "gh: not authenticated"
        );
    }

    #[test]
    fn describe_stderr_caps_pathological_output() {
        // A child process that floods stderr must not flood the terminal.
        let flood = vec![b'A'; 200_000];
        let out = describe_stderr(&flood);
        assert!(
            out.chars().count() <= 4096,
            "output not capped: {} chars",
            out.chars().count()
        );
        assert!(
            out.contains("truncated"),
            "truncation not signalled: {out:?}"
        );
    }

    #[test]
    fn describe_stderr_handles_invalid_utf8() {
        // from_utf8_lossy must not panic on a non-UTF-8 byte stream.
        let out = describe_stderr(&[0xff, 0xfe, b'h', b'i']);
        assert!(out.contains("hi"));
    }
}
