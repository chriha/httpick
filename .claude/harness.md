# Harness config

Read by the `/harness:*` skills and briefs (see the plugin's CONVENTIONS.md). Owned by this project — edit freely.
To change a whole brief/adapter instead, copy it to `.claude/harness/<same path>` (it replaces the plugin file).

## Tracker
tracker: github    <!-- github | gitlab | linear -->
forge: github      <!-- github | gitlab (where the PRs/MRs live; Linear is a tracker only) -->

## Commands
test: cargo test --locked
static: cargo clippy --locked --all-targets -- -D warnings
format: cargo fmt --check
build: cargo build --locked
setup-worktree: ./scripts/fetch-opentui.sh
test-affected: 

## Scripts
<!-- Empty on purpose: the tests are `#[cfg(test)]` modules inside src/*.rs, so harness-red-check cannot separate them from the code. -->
test_file_glob: 
red_check_test_cmd: 
exclude_from_size: Cargo.lock docs/*.png docs/*.woff2

## Branch & commits
branch types: fix|feature|refactor|chore
commit types: feat|fix|docs|style|refactor|perf|test|chore|ci
max subject length: 72
ticket id in commit subject: no
Co-Authored-By: Claude <noreply@anthropic.com>

## Ticket titles
Ticket titles follow Conventional Commits too, like commit subjects and PR titles: `<type>: <what>` with one of the commit
types above, e.g. `fix: keep cookies after a redirect`. This applies to every new issue, including `triage` and
`agent-harness` ones. A bug is `fix:`, a feature `feat:`.

## Plan-first triggers
- A change to the format of `.http` files or `httpick.env.yaml`: people's existing files must keep working.
- An OpenTUI update, or any other dependency change.
- A change to the release (`.github/workflows/release.yml`, `scripts/`, `make release`).

## Self-check
- No real tokens, hostnames or customer data, not even in tests: use `example.com` and made-up values.
- A change people can see is reflected in `README.md`.

## Test conventions
- Tests sit in the `#[cfg(test)]` module of the file they cover. They start their own local server and need `curl` and `git`;
  never call an outside host.
- **No `harness-red-check` here** (it exits 4 by design, which is not an `env/setup` failure): for a behaviour change, write the
  test first and run it before and after the change. Paste both outputs, failing and passing, into `## Tests`, followed by this
  line in place of an exit code (`harness-check-pr` accepts it): `red-check: by hand, red without the fix, green with it`

## Review triggers
- Changes to how requests are sent or secrets are stored and shown (`src/send.rs`, `src/env.rs`).
- Changes to anything that runs a shell command (every `Command::new("sh")`, e.g. `src/pipe.rs` and `open_editor` in `src/ui.rs`).
- Changes to `.github/workflows/`, `scripts/` or `Makefile`.

## Never
- Change dependencies without approval.
- Run `make release`, push a tag or push to `main`.

## Models
implementer_model: sonnet    <!-- sonnet (default) | opus: run the whole implementer session on opus -->
