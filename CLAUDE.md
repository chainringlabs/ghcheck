# ghcheck

## Overview

A small Rust CLI that prints a consolidated, color-coded view of the user's GitHub PRs and their CI status, across their own account and the organizations they belong to. Built to surface stuck Renovate/Dependabot PRs faster than the GitHub web UI can.

## Tech Stack

- Language: Rust (2021 edition)
- CLI parsing: `clap`
- Tables: `comfy-table`
- Colors: `owo-colors`
- JSON: `serde` / `serde_json`
- Time: `jiff`
- Authentication: shells out to `gh` CLI — no token handling in this codebase

## Commands

- `cargo build --release` — Build optimized binary at `target/release/ghcheck`
- `cargo run -- [flags]` — Run during development
- `cargo test` — Run tests (unit tests in each module, plus `tests/cli.rs`)
- `cargo clippy --all-targets -- -D warnings` — Lint
- `cargo fmt` — Format

## Architecture

Single-binary CLI with three internal modules:

- `src/main.rs` — clap arg parsing, top-level orchestration
- `src/github.rs` — shells out to `gh api graphql`. `fetch_prs` fetches open PRs for a list of owners; `fetch_merged_prs` fetches PRs merged in the last 7 days and their merge-commit check rollup (post-merge CI); `fetch_all` runs both at once. `default_owners` discovers the owners at runtime with one GraphQL `viewer { login organizations }` query. `owner_qualifiers` validates each login and turns the list into repeated `user:` search qualifiers
- `src/model.rs` — serde structs mirroring the GraphQL responses (generic `GraphQLResponse<T>` wrapper), plus convenience methods. `PullRequest` (`is_failing`, `is_bot`, `rollup`, `author_login`) and `MergedPullRequest` (`merge_rollup`, `is_failing`)
- `src/render.rs` — filtering logic and colored table output. Includes a "Failing checks" detail section for open PRs and a "Post-merge CI failures" section that names each failed default-branch check inline; both stay silent when empty. `latest_failing_per_repo` reduces the merged PRs to the most-recently-merged one per repo (then keeps only the still-failing ones) — see the post-merge note below

Data flow: `main` → `github::default_owners` (or the `--owner` values) → `github::fetch_all(owners, merged_days)` (`fetch_prs` + `fetch_merged_prs`, concurrently) → `render::filter` → `render::print` + `render::latest_failing_per_repo` → `render::print_post_merge` (or combined JSON under `open` / `post_merge_failures` keys).

All the runtime is network wait, so the fetches overlap (`std::thread::scope`, one `gh` process per search). The merged search dominated it: a single `merged:>=<since>` search pages serially and every page is slow because each node carries a check rollup. `merged_window_days` cuts the window into UTC days and `fetch_merged_prs` searches each day concurrently (`merged:<day>`), then concatenates. Any day failing fails the run — a missing day could hide the merge `latest_failing_per_repo` needs.

The post-merge section exists because post-merge workflows (supply-chain scan, docker build+push) are triggered by the push to the default branch, so their check suite attaches to the **merge commit** — not the PR head commit the open-PR rollup reflects. Without this, a PR that merges green but fails its delivery pipeline is silent.

Within the 7-day window, each repo reports its **newest merge that has a settled verdict**, and only when that verdict is a failure. Each merge to the default branch re-runs the full pipeline over the rolled-up tree, so a later **green** merge supersedes earlier red ones — their changes are already in the passing build.

Only a green one. Supersession is justified by a *passing* rebuild, because that is the argument that the earlier changes are now fine; a pending, absent or unrecognized verdict proves nothing and must not consume the evidence. `latest_failing_per_repo` therefore scans newest-first and treats `Verdict::Unknown` as deciding nothing, falling through to the newest merge that does have a verdict. The reduction is per-repo, so one red repo never suppresses another.

(This paragraph previously described the reduction as picking the most-recently-merged PR and *then* filtering by failure. That was the implementation, and it was the bug — VULN-005: a newer merge whose CI had not finished evicted a real failure, which then never printed.)

## Testing

Unit tests sit beside the code and cover the decisions. `tests/cli.rs` runs the real binary against a stub `gh` placed first on `PATH`, and covers the wiring: each flag reaching the filter it names, the discovered owners being the ones searched, one search per day of the merged window, and a failed `gh` call failing the run with no partial report. The stub answers from `tests/fixtures/*.json`, which the `github.rs` unit tests also deserialize — keep those files in the shape GitHub really returns.

To stay testable without spawning `gh` or capturing stdout: fetch functions take their page fetcher as a parameter (`paginate`, `collect_owners`, `fetch_concurrently`), and `render::print` / `render::print_post_merge` write to a `Write` passed in by `main`.

## The ACTION column

Each open PR is labelled with who has to act (`PullRequest::action`): `you` (nothing merges it without the user), `auto` (automerge is on and nothing known blocks it) or `stuck` (automerge is on but CI is failing or it conflicts). `--needs-me` keeps `you` and `stuck`; `--json` carries it as `action`.

The signal is the line Renovate writes into the PR body — `**Automerge**: Enabled.` versus `**Automerge**: Disabled by config…` — plus GitHub's native `autoMergeRequest`. The native field alone is not enough: Renovate merges these PRs itself, so it is null on them.

It fails towards `you`. No line, a reworded line, a draft, or a non-bot author all read as `you`, and because the body also contains upstream release notes, every automerge line in it must say enabled. The body is fetched for this only: it is never rendered and is excluded from `--json`.

## Environment Variables

None. Authentication and identity come from the user's existing `gh` CLI session.

## Scope

By default, the authenticated user's own repos plus the repos of every organization they belong to. The GraphQL search query is `is:pr is:open archived:false user:<login> user:<org> …` — GitHub ORs repeated `user:` qualifiers, and `user:` matches organizations as well as user accounts. `--owner <login>` (repeatable) replaces the default list.

Org repos used to be excluded, and that was the bug: once most repos moved from the personal account to an org, `ghcheck` truthfully reported "no open PRs" while the org had fourteen. For the same reason a failed org lookup is an error, never a silent fallback to personal-only.

Owner logins are interpolated into the search string, so `owner_qualifiers` rejects anything that is not a plain GitHub login.
