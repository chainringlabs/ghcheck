# ghcheck

A single command that gives you a consolidated, color-coded view of your GitHub repositories' open PRs and CI status, across your own account and every organization you belong to — so you can quickly spot the ones that need attention (especially Renovate/Dependabot PRs blocked by failing checks).

## Why

The GitHub UI makes it tedious to answer "which of my PRs are stuck and why?" across many repos. `ghcheck` answers that in one terminal command:

- 🔴 PRs with failing CI (and *which* check failed)
- 🟡 PRs pending review or with running checks
- 🟢 PRs that are mergeable and just waiting on a click
- ⚠️ PRs with merge conflicts

By default it covers your own account plus every organization you belong to, so repos you move into an org stay visible. Use `--owner` to narrow that.

## Install

Requires the [GitHub CLI](https://cli.github.com/) (`gh`) to be installed and authenticated:

```bash
gh auth login
```

Then build and install:

```bash
cargo build --release
cp target/release/ghcheck ~/.local/bin/
```

(Make sure `~/.local/bin` is on your `PATH`.)

## Usage

```bash
ghcheck                      # all open PRs across your account and your orgs
ghcheck --failing            # only PRs with failing CI
ghcheck --bot                # only Renovate/Dependabot PRs
ghcheck --failing --bot      # the "stuck dependency PRs" view
ghcheck --needs-me           # only PRs that will not merge without you
ghcheck --no-drafts          # hide draft PRs
ghcheck --json               # machine-readable output
ghcheck --owner my-org       # only this user or org (repeatable)
```

## How it works

`ghcheck` asks `gh` for your login and your organizations, then shells out to `gh api graphql` with a single search query (`is:pr is:open user:<you> user:<org> …`; GitHub ORs repeated `user:` qualifiers, and `user:` matches orgs too) and parses the resulting `statusCheckRollup` per PR. No tokens to manage — it reuses your `gh` authentication.

## Tech stack

- Language: Rust (2021 edition)
- CLI: `clap`
- Tables: `comfy-table`
- Colors: `owo-colors`
- JSON: `serde` / `serde_json`
- Time: `jiff`

## Contributing

Issues and pull requests are welcome. Please read [CONTRIBUTING.md](CONTRIBUTING.md) first.

## License

Released under the [MIT License](LICENSE).
