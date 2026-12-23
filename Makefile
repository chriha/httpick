PREFIX ?= $(HOME)/.local
OPENTUI := vendor/opentui-native/libopentui.a

.PHONY: install build-dev uninstall release

install: $(OPENTUI)
	cargo install --locked --path . --root "$(PREFIX)" --no-track --force

# Next to an installed httpick, as httpick-dev. It is a link, so every later `cargo build` updates it too.
build-dev: $(OPENTUI)
	cargo build --locked
	mkdir -p "$(PREFIX)/bin"
	ln -sf "$(CURDIR)/target/debug/httpick" "$(PREFIX)/bin/httpick-dev"

uninstall:
	rm -f "$(PREFIX)/bin/httpick"

# make release VERSION=0.2.0
# Checks everything first, then commits the version, tags it, and pushes. The tag starts .github/workflows/release.yml,
# which builds the binaries, creates the release on GitHub, and updates the Homebrew formula.
release: $(OPENTUI)
	@echo "$(VERSION)" | grep -Eqx '[0-9]+\.[0-9]+\.[0-9]+' || { echo "Usage: make release VERSION=0.2.0" >&2; exit 1; }
	@test "$$(git branch --show-current)" = main || { echo "Switch to main first." >&2; exit 1; }
	@test -z "$$(git status --porcelain)" || { echo "Commit or stash your changes first." >&2; exit 1; }
	@gh auth status >/dev/null || exit 1
	@gh secret list | grep -q "^HOMEBREW_TAP_TOKEN" || { echo "The secret HOMEBREW_TAP_TOKEN is missing. See CONTRIBUTING.md." >&2; exit 1; }
	git fetch --tags origin main
	@git merge-base --is-ancestor origin/main HEAD || { echo "Pull first: origin/main has newer commits." >&2; exit 1; }
	@! git rev-parse -q --verify "refs/tags/v$(VERSION)" >/dev/null || { echo "v$(VERSION) already exists." >&2; exit 1; }
	cargo fmt --check
	cargo clippy --locked --all-targets -- -D warnings
	cargo test --locked
	perl -pi -e 's/^version = ".*"/version = "$(VERSION)"/' Cargo.toml
	cargo update --workspace --offline
	git diff --quiet || git commit -m "chore: release $(VERSION)" Cargo.toml Cargo.lock
	git tag -a "v$(VERSION)" -m "httpick $(VERSION)"
	git push --atomic origin main "v$(VERSION)"

# Runs again when the script changes, as it holds the OpenTUI version.
# touch: unzip keeps the old dates from the archive.
$(OPENTUI): scripts/fetch-opentui.sh
	./scripts/fetch-opentui.sh
	touch $@
