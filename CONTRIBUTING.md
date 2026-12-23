# Contributing

Bug reports and pull requests are welcome. For a larger change, please open an issue first.

```sh
./scripts/fetch-opentui.sh   # once, and after an OpenTUI update
cargo run -- examples
```

`make build-dev` puts your build into `~/.local/bin` as `httpick-dev`, to try it in other projects.

Commit messages, pull request titles and issue titles follow
[Conventional Commits](https://www.conventionalcommits.org), such as `fix: keep cookies after a redirect`.

Before you open a pull request:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

The tests start their own local server and need `curl` and `git`.

Never commit real tokens, hostnames, or customer data, not even in tests. Use `example.com` and made-up values.

| File | What it does |
| --- | --- |
| `src/http.rs` | Reads `.http` files |
| `src/curl.rs` | Turns pasted curl commands into requests |
| `src/json.rs` | Picks values out of JSON responses |
| `src/env.rs` | Reads `httpick.env.yaml`, stores changed values, `httpick init` |
| `src/watch.rs` | Finds files and notices changes |
| `src/secret.rs` | Knows secrets by name, puts dots in their place |
| `src/send.rs` | Fills in variables, sends through curl |
| `src/pipe.rs` | Runs responses through shell commands |
| `src/run.rs` | `httpick run` |
| `src/viewer.rs` | Text with a cursor, search, and selection |
| `src/ui.rs` | Everything else on screen |

## Release

`make release VERSION=0.2.0` on a clean `main` runs the checks, sets the version, tags it, and pushes. It needs
[`gh`](https://cli.github.com).

The tag starts the release workflow. It builds httpick for macOS and Linux, creates the release on GitHub, and pushes
the formula to the tap [chriha/homebrew-httpick](https://github.com/chriha/homebrew-httpick). If it fails halfway, run
the failed jobs again.

The push to the tap needs the secret `HOMEBREW_TAP_TOKEN` in this repository: a fine-grained personal access token with
*Contents: read and write* on the tap only. Set it with `gh secret set HOMEBREW_TAP_TOKEN`.

The website is `docs/index.html`. GitHub Pages serves it from `main`.
