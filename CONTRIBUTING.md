# Contributing

Bug reports and pull requests are welcome. For a larger change, please open an issue first.

```sh
./scripts/fetch-opentui.sh   # once, and after an OpenTUI update
cargo run -- examples
```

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
| `src/send.rs` | Fills in variables, sends through curl |
| `src/pipe.rs` | Runs responses through shell commands |
| `src/run.rs` | `httpick run` |
| `src/viewer.rs` | Text with a cursor, search, and selection |
| `src/ui.rs` | Everything else on screen |

## Release

`make release VERSION=0.2.0` on a clean `main` runs the checks, sets the version, tags it, pushes, and creates the
release on GitHub. It needs [`gh`](https://cli.github.com).

The website is `docs/index.html`. GitHub Pages serves it from `main`.
