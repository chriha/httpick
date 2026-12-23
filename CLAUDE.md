# httpick

A terminal interface for the `.http` files in a repository, written in Rust. Usage is in `README.md`, setup and the release in
`CONTRIBUTING.md`. The website is `docs/index.html`, served from `main`.

## Commands
```sh
./scripts/fetch-opentui.sh   # once, and after an OpenTUI update
cargo run -- examples
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked          # needs curl and git
cargo build --locked
```

## Layout
All code is in `src/`, one file per concern; `CONTRIBUTING.md` has the table. Tests are `#[cfg(test)]` modules in the same file.

## Conventions
- `rustfmt.toml` sets the line width to 120.
- No real tokens, hostnames or customer data, not even in tests: use `example.com` and made-up values.
- The `opentui` version in `Cargo.toml` must match `VERSION` in `scripts/fetch-opentui.sh`.

## Git
- Commit subjects, PR titles and issue titles all follow Conventional Commits: `<type>: <what>`, with
  `feat|fix|docs|style|refactor|perf|test|chore|ci`, at most 72 characters.
- Branches: `<type>/<id>-<slug>`; PRs closed with `Closes #<n>`. Agents open drafts and never merge or mark ready.

## Agent workflow
Ticket pipeline via the `harness` plugin: `/harness:ticket`, `/harness:work`, `/harness:review`, `/harness:work-on-comments`.
Project config: `.claude/harness.md`; overrides: `.claude/harness/`.
