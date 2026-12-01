//! End-to-end tests: the real `ghcheck` binary run against a fake `gh`.
//!
//! The unit tests cover the decisions; nothing else covers the wiring — that
//! each flag reaches the filter it names, that the owners discovered are the
//! owners searched, that a failed `gh` call fails the run. A stub `gh` script
//! is put first on `PATH`; it logs every invocation and answers from the JSON
//! fixtures in `tests/fixtures/`.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// The stub. It answers by the kind of request:
///
/// - the viewer query → `viewer.json`
/// - the open-PR search → `open.json`
/// - a merged-PR search → `merged.json` for exactly one of the per-day
///   searches (whichever wins the atomic `mkdir`), an empty result for the
///   rest — every merged PR was merged on one day, never on all eight.
///
/// A `fail-<kind>` file in the stub's directory makes that kind of call fail.
const FAKE_GH: &str = r#"#!/bin/sh
dir="$(dirname "$0")"
# Log one short line per call (the query document is elided), so concurrent
# appends from the parallel searches cannot interleave.
line=""
for arg in "$@"; do
  case "$arg" in
    query=*viewer*) line="$line query=<viewer>" ;;
    query=*) line="$line query=<search>" ;;
    *) line="$line $arg" ;;
  esac
done
printf '%s\n' "$line" >> "$dir/calls.log"
fail() {
  if [ -e "$dir/fail-$1" ]; then
    echo "gh: simulated $1 failure" >&2
    exit 1
  fi
}
case "$*" in
  *viewer*)
    fail viewer
    cat "$dir/viewer.json" ;;
  *is:open*)
    fail open
    cat "$dir/open.json" ;;
  *is:merged*)
    fail merged
    if mkdir "$dir/merged.served" 2>/dev/null; then
      cat "$dir/merged.json"
    else
      cat "$dir/empty.json"
    fi ;;
  *)
    echo "fake gh: unexpected call: $*" >&2
    exit 1 ;;
esac
"#;

const VIEWER: &str = r#"{"data":{"viewer":{"login":"me","organizations":{
    "nodes":[{"login":"my-org"}],"pageInfo":{"hasNextPage":false,"endCursor":null}}}}}"#;

const EMPTY: &str = r#"{"data":{"search":{"issueCount":0,
    "pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":[]}}}"#;

/// A directory holding the fake `gh` and its fixtures, private to one test.
struct FakeGh {
    dir: PathBuf,
}

impl FakeGh {
    fn new(test_name: &str) -> Self {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("fake-gh-{test_name}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        fs::copy(fixtures.join("open.json"), dir.join("open.json")).unwrap();
        fs::copy(fixtures.join("merged.json"), dir.join("merged.json")).unwrap();
        fs::write(dir.join("viewer.json"), VIEWER).unwrap();
        fs::write(dir.join("empty.json"), EMPTY).unwrap();

        let gh = dir.join("gh");
        fs::write(&gh, FAKE_GH).unwrap();
        fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).unwrap();
        FakeGh { dir }
    }

    /// Make every call of one kind (`viewer`, `open`, `merged`) fail.
    fn fail(&self, kind: &str) {
        fs::write(self.dir.join(format!("fail-{kind}")), "").unwrap();
    }

    fn run(&self, args: &[&str]) -> Output {
        let path = format!(
            "{}:{}",
            self.dir.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        Command::new(env!("CARGO_BIN_EXE_ghcheck"))
            .args(args)
            .env("PATH", path)
            .output()
            .expect("failed to run ghcheck")
    }

    /// Run with `--json` plus `args` and parse stdout.
    fn json(&self, args: &[&str]) -> serde_json::Value {
        let mut all = vec!["--json"];
        all.extend_from_slice(args);
        let output = self.run(&all);
        assert!(
            output.status.success(),
            "ghcheck {all:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).expect("stdout was not JSON")
    }

    /// One entry per `gh` invocation: its argv, with the query document elided.
    fn calls(&self) -> Vec<String> {
        fs::read_to_string(self.dir.join("calls.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn calls_containing(&self, needle: &str) -> Vec<String> {
        self.calls()
            .into_iter()
            .filter(|call| call.contains(needle))
            .collect()
    }
}

/// The open PR numbers in a `--json` payload, sorted.
fn open_numbers(payload: &serde_json::Value) -> Vec<u64> {
    let mut numbers: Vec<u64> = payload["open"]
        .as_array()
        .expect("`open` is not an array")
        .iter()
        .map(|pr| pr["number"].as_u64().unwrap())
        .collect();
    numbers.sort_unstable();
    numbers
}

// The fixture's four open PRs:
//   #1 o/app  alice          passing            → you
//   #2 o/app  renovate[bot]  failing, automerge → stuck
//   #3 o/lib  renovate[bot]  passing, automerge → auto
//   #4 o/lib  bob            pending, draft     → you

#[test]
fn no_flags_reports_every_open_pr_and_the_post_merge_failure() {
    let gh = FakeGh::new("no_flags");
    let payload = gh.json(&[]);

    assert_eq!(open_numbers(&payload), vec![1, 2, 3, 4]);

    let action = |number: u64| {
        payload["open"]
            .as_array()
            .unwrap()
            .iter()
            .find(|pr| pr["number"] == number)
            .unwrap()["action"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(action(1), "you");
    assert_eq!(action(2), "stuck");
    assert_eq!(action(3), "auto");
    assert_eq!(action(4), "you");

    // Of the four merged PRs only o/app #10 has a settled, failing verdict.
    let failures = payload["post_merge_failures"].as_array().unwrap();
    assert_eq!(failures.len(), 1, "post-merge failures: {failures:?}");
    assert_eq!(failures[0]["number"], 10);
    assert_eq!(failures[0]["repository"]["nameWithOwner"], "o/app");
}

#[test]
fn each_flag_reaches_the_filter_it_names() {
    // `render::filter` takes four positional booleans; passing them in the
    // wrong order compiles. Each flag selects a different subset here, so a
    // swap cannot go unnoticed.
    let gh = FakeGh::new("flags");
    for (flag, expected) in [
        ("--failing", vec![2, 4]),
        ("--bot", vec![2, 3]),
        ("--no-drafts", vec![1, 2, 3]),
        ("--needs-me", vec![1, 2, 4]),
    ] {
        assert_eq!(
            open_numbers(&gh.json(&[flag])),
            expected,
            "{flag} selected the wrong PRs"
        );
    }
}

#[test]
fn flags_combine_and_do_not_filter_the_post_merge_section() {
    let gh = FakeGh::new("flags_combined");
    let payload = gh.json(&["--bot", "--failing"]);
    assert_eq!(open_numbers(&payload), vec![2]);
    // The filters are about open PRs; a red default branch is reported anyway.
    assert_eq!(payload["post_merge_failures"].as_array().unwrap().len(), 1);
}

#[test]
fn the_json_payload_never_carries_the_pr_body() {
    let gh = FakeGh::new("json_body");
    let output = gh.run(&["--json"]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(!stdout.contains("Automerge"), "PR body leaked into --json");
    assert!(!stdout.contains("\"body\""));
}

#[test]
fn by_default_the_viewer_and_every_org_are_searched() {
    let gh = FakeGh::new("default_owners");
    gh.json(&[]);

    assert_eq!(gh.calls_containing("viewer").len(), 1);
    let open = gh.calls_containing("is:open");
    assert_eq!(open.len(), 1);
    assert!(
        open[0].contains("q=is:pr is:open archived:false user:me user:my-org"),
        "open search not scoped to the discovered owners: {}",
        open[0]
    );
    for call in gh.calls_containing("is:merged") {
        assert!(call.contains("user:me user:my-org"), "unscoped: {call}");
    }
}

#[test]
fn the_merged_window_is_searched_one_day_at_a_time() {
    let gh = FakeGh::new("merged_days");
    gh.json(&[]);

    let merged = gh.calls_containing("is:merged");
    assert_eq!(merged.len(), 8, "expected one search per day of the window");

    // Eight distinct, single-day `merged:YYYY-MM-DD` qualifiers — no ranges,
    // and no day searched twice or skipped.
    let mut days: Vec<String> = merged
        .iter()
        .map(|call| {
            let (_, rest) = call.split_once(" merged:").expect("no merged: qualifier");
            rest.chars().take(10).collect()
        })
        .collect();
    days.sort();
    days.dedup();
    assert_eq!(days.len(), 8, "days were repeated: {days:?}");
    for day in &days {
        let bytes = day.as_bytes();
        let well_formed = day.len() == 10
            && bytes[4] == b'-'
            && bytes[7] == b'-'
            && day.chars().filter(char::is_ascii_digit).count() == 8;
        assert!(well_formed, "not a single day: {day:?}");
    }
}

#[test]
fn owner_flag_replaces_discovery_entirely() {
    let gh = FakeGh::new("owner_flag");
    gh.json(&["--owner", "solo", "--owner", "other-org"]);

    assert!(
        gh.calls_containing("viewer").is_empty(),
        "--owner still looked up the viewer"
    );
    let searches = gh.calls();
    assert_eq!(searches.len(), 9, "1 open + 8 merged searches expected");
    for call in searches {
        assert!(call.contains("user:solo user:other-org"), "{call}");
        assert!(!call.contains("user:me"), "{call}");
    }
}

#[test]
fn an_invalid_owner_is_rejected_before_any_request() {
    let gh = FakeGh::new("bad_owner");
    let output = gh.run(&["--owner", "me is:closed"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("invalid owner"));
    assert!(
        gh.calls().is_empty(),
        "a request was made: {:?}",
        gh.calls()
    );
}

#[test]
fn a_failed_owner_lookup_fails_the_run_instead_of_narrowing_the_scope() {
    // The regression this tool has already had once: org lookup fails, the
    // run quietly searches the personal account only, and reports all clear.
    let gh = FakeGh::new("viewer_fails");
    gh.fail("viewer");
    let output = gh.run(&[]);

    assert!(!output.status.success());
    assert!(output.stdout.is_empty(), "printed a report anyway");
    assert!(String::from_utf8_lossy(&output.stderr).contains("simulated viewer failure"));
    assert!(gh.calls_containing("is:open").is_empty());
    assert!(gh.calls_containing("is:merged").is_empty());
}

#[test]
fn a_failed_search_fails_the_run_and_prints_no_partial_report() {
    for kind in ["open", "merged"] {
        let gh = FakeGh::new(&format!("{kind}_fails"));
        gh.fail(kind);
        for args in [&[][..], &["--json"][..]] {
            let output = gh.run(args);
            assert!(!output.status.success(), "{kind} failure exited 0");
            assert!(
                output.stdout.is_empty(),
                "{kind} failure still printed: {}",
                String::from_utf8_lossy(&output.stdout)
            );
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(stderr.starts_with("Error: "), "stderr: {stderr}");
            assert!(stderr.contains(&format!("simulated {kind} failure")));
        }
    }
}

#[test]
fn table_mode_prints_the_table_and_both_failure_sections() {
    let gh = FakeGh::new("table");
    let output = gh.run(&[]);
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();

    for header in ["REPO", "STATUS", "ACTION"] {
        assert!(stdout.contains(header), "table header {header} missing");
    }
    assert!(stdout.contains("o/app") && stdout.contains("o/lib"));
    assert!(stdout.contains("(draft)"));

    let failing = stdout
        .split("Failing checks:")
        .nth(1)
        .expect("Failing checks section missing");
    assert!(failing.contains("https://github.com/o/app/pull/2"));

    assert!(stdout.contains("Mergeability not determined:"));
    assert!(stdout.contains(
        "4 open PR(s) — 3 need you, 1 failing, 0 conflicting, 1 undetermined, 2 from bots"
    ));

    let post_merge = stdout
        .split("Post-merge CI failures:")
        .nth(1)
        .expect("Post-merge section missing");
    assert!(post_merge.contains("docker-publish"));
    assert!(!post_merge.contains("supply-chain-scan"));
    assert!(post_merge.contains("https://github.com/o/app/pull/10"));
}

#[test]
fn an_empty_account_reports_no_prs_and_exits_cleanly() {
    let gh = FakeGh::new("empty");
    fs::write(gh.dir.join("open.json"), EMPTY).unwrap();
    fs::write(gh.dir.join("merged.json"), EMPTY).unwrap();

    let output = gh.run(&[]);
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("No open PRs match the filters."));
    assert!(!stdout.contains("Post-merge CI failures"));

    let payload = gh.json(&[]);
    assert!(payload["open"].as_array().unwrap().is_empty());
    assert!(payload["post_merge_failures"]
        .as_array()
        .unwrap()
        .is_empty());
}
