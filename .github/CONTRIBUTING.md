# Contributing

Thank you for helping. Canaveral is MIT licensed. The
maintainers keep design documentation in Linear, not in this repository. Open
a pull request and ask when you need the reasons behind something. Report a vulnerability privately, not in an issue; see
[security](SECURITY.md).

## Checks

Run `npm run setup` once in a clone to install the checker dependencies and
the Git hooks, or `npm run hooks` for just the hooks.

Tools decide the layout, so do not format by hand and do not discuss it in a
review. Run these before you commit:

| Command | What it does |
| --- | --- |
| `npm run format` | Formats every file |
| `npm run lint:fix` | Applies the fixes that a tool can make, then formats |
| `npm run lint` | Lists what is left |

Each takes paths after `--`. The settings are in the root of the repository:

| Files | Format | Lint |
| --- | --- | --- |
| Rust | rustfmt, `rustfmt.toml` | Clippy, `[workspace.lints]` in `Cargo.toml` and `clippy.toml` |
| JavaScript | oxfmt, `.oxfmtrc.jsonc` | oxlint, `.oxlintrc.jsonc` |
| JSON, YAML, TOML | oxfmt, `.oxfmtrc.jsonc` | |
| Shell | shfmt, `tools/ci/style.mjs` | ShellCheck, `.shellcheckrc` |
| Swift | SwiftFormat, `.swiftformat` | |

`npm run setup` installs the npm tools. The first use of shfmt, ShellCheck or
SwiftFormat downloads the version pinned in `tools/ci/style-tools.json`. Clippy
has to compile, so run it for the crates you changed; see the table below.

Fix a finding instead of silencing it. When the rule is wrong for one place, turn
it off on that line and give the reason: `#[allow(…, reason = "…")]` in Rust,
`// oxlint-disable-next-line <rule> -- <reason>` in JavaScript and
`# shellcheck disable=<code> # <reason>` in shell. Change a rule for the whole
repository in its own pull request, together with its fixes.

The commit message hook checks the PR message rules. Pre-commit formats staged
files with the tools above and lints the staged JavaScript and shell. A missing
rustfmt blocks the commit; any other missing tool gives a warning. Formatting
updates the index and preserves local edits, so review both `git diff --cached`
and `git diff` after formatting.

The hook also checks whitespace, conflict markers, file size, Python sources,
config syntax and workflow lint. Install actionlint 1.7.12, ShellCheck and
Mike Farah yq v4 for workflow and TOML checks. The hook passes ShellCheck to
actionlint, so the shell in `run:` steps is checked as in CI. Missing optional
parsers or linters produce a local warning. CI requires the tools and checks
the committed diff without rewriting it. It also checks every file in the
repository, not only the changed ones.

Run focused tests as you work. Keep related commits on one integration branch
and check the whole stack locally before pushing. Fetch the base and integrate it
first. Run `npm run check:stack -- --plan` to see the selected commands, then
`npm run check:stack` to execute them. Both default to `origin/main`. For a
different base, append it after `--plan` or run `npm run check:stack -- <base>`.
Use a clean checkout with checker dependencies installed and Cargo dependencies
cached. The command pins both revisions, combines checks across commits and
reports additional [local suites](../tools/ci/local-suites.yaml) for review.
Run the relevant suites on the target platforms. For each tested revision,
record commands, platform, results, skips and outstanding acceptance checks.
The list is advisory. Only the commands printed with a result were executed.

| You changed | Run |
| --- | --- |
| A Rust crate | `cargo clippy -p <crate> --all-targets --locked -- -D warnings` and `cargo test -p <crate> --locked` |
| `src/core/compute/backends/vm/providers/apple/helper/` | `swift test --package-path src/core/compute/backends/vm/providers/apple/helper` |
| `tools/build/*.mjs`, the hook or boundary tools, or `tools/release/` | `npm run test:tools` |
| `tools/lab/` | `node --test tools/lab/lab.test.mjs` |
| How control nodes join, vote or fail over | `cargo build --locked -p canaverald -p canaveral-cli`, then `node tools/lab/local-cluster.mjs -- node tools/lab/local-cluster-failover.mjs` |
| `tools/ci/` or `.github/workflows/` | `npm --prefix tools/ci ci`, `node --test tools/ci/*.test.mjs`, `node tools/ci/check-coverage.mjs --sources` and `actionlint -shellcheck=shellcheck` |
| `tools/build/linux-guest-builder/` | `node --test tools/build/linux-guest-builder/*.test.mjs` |
| Other shell tooling under `tools/` | `npm run lint`; no other automated check exists |
| `src/apps/console/` | In that directory: `cargo fmt --check`, `cargo clippy --all-targets --locked -- -D warnings`, `cargo test --locked`, `cargo deny check` |
| `src/os/` | In that directory: `./dev check`, and for a Rust program there `cargo fmt --check`, `cargo clippy --all-targets --locked -- -D warnings` and `cargo test --locked` |
| `src/core/cluster/models/lease/` | `src/core/cluster/models/lease/check.sh fast` (needs Java) |
| A Markdown file | `node tools/ci/check-links.mjs` |

For broader coverage run `node tools/ci/check-coverage.mjs` locally. Use
`node tools/ci/check-coverage.mjs --job core/<suite>` where the map lists it.
This verifies the compiled inventory or runs the listed Node fixtures.
Run the suite's other commands too. For repeat runs use
`CANAVERAL_TEST_SEED=1729 bash tools/ci/repeat-tests.sh` (4099 on macOS).
Run `src/core/cluster/models/lease/check.sh soak` for the extended lease check.
Use disposable guests for privileged fixtures and installed-VM acceptance.
If a fixture requires a hosted runner, record the gap. Never spoof its guard.

These checks do not prove that a guest boots, native input works or owned resources are reclaimed.
Native experiments, signing, installation and deployment need explicit operator
authorization, and a passing fixture does not establish native acceptance; keep
acceptance gaps explicit in the pull request.

## Component boundaries

`npm run check:boundaries` fails when the daemon and the CLI stop being separate
programs. It checks their workspace dependencies, the daemon's HTTP clients and
subcommands, and that the daemon serves no static assets but the Console for a
browser, from `src/apps/daemon/src/console.rs`.

## Commits and pull requests

- **One change per pull request.** Leave out unrelated fixes, refactors and
  reformatting of code you did not change; open another pull request for them.
  Before pushing, read `git diff origin/main...HEAD --stat` and remove anything
  you did not mean to include: build output, logs, local state, debug code.
- **Every commit message is a [Conventional Commit](https://www.conventionalcommits.org/)**,
  not only the title: `<type>: <summary>` or `<type>(<scope>): <summary>`,
  lowercase type, summary up to 72 characters, a blank line before any body.
  The PR message check reads every commit, and the hook applies the same rules.
- **Title.** Pull requests are squash-merged, so the title becomes the commit
  subject, and GitHub appends ` (#123)`. The title check counts that suffix
  inside the 72 characters, which leaves 65 for the summary of a pull request
  with a three-digit number.
- **Never rewrite pushed history.** To update a branch, merge its base with a
  conventional message: `git merge origin/main -m "chore: merge main into <branch>"`.
  Git's default `Merge branch …` message fails the PR message check.
- **Push the verified stack once.** Open a single reviewable PR. Include the
  tested range, results and remaining checks. Use a draft to save unfinished
  work when necessary. Draft pushes run fast checks under `ci-draft`. Ready
  PRs add a CLI build when Foundation is affected. Each queue candidate
  needs its own build, integrity and security results. Ordinary tests run
  locally or in a shared test round. The source coverage check validates the map without running tests.
- Title, body and ordinary label edits skip builds. The draft gate
  reports `ci-unchanged`. The ready gate carries forward the existing result
  for the same head and base. A base change triggers fresh checks. Adding
  `ci:full` explicitly requests full validation. Read a failed job's log
  before pushing a fix or rerunning it. Report flaky tests. Do not use
  `[skip ci]` because the required check would never report.
- A push to `main` verifies the full queue result for the landed SHA. A
  missing or unverified result triggers full validation. A verified push
  stops after verification, even when a Cargo manifest or lockfile changed.
  If a cold cache slows builds, manually dispatch **Verify main validation**
  on `main` to rebuild the shared caches.
- **Description.** The required `pr-description` check enforces the template
  sections when a pull request is opened, edited, reopened, updated or marked
  ready.
  Drafts get the same check. Before creating or editing a pull request, run
  `node tools/ci/pr-description.mjs body.md`, then use
  `gh pr create --body-file body.md` or `gh pr edit --body-file body.md`.
- **No new documentation files.** Documentation lives in Linear. The repository
  keeps the usual files, install and use instructions, generated lists and the
  tables that checks read. `node tools/ci/check-links.mjs` refuses any other
  Markdown file. Explain a rule that the code needs in a comment beside it.
