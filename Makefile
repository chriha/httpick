PREFIX ?= $(HOME)/.local
OPENTUI := vendor/opentui-native/libopentui.a

.PHONY: install uninstall

install: $(OPENTUI)
	cargo install --locked --path . --root "$(PREFIX)" --no-track --force

uninstall:
	rm -f "$(PREFIX)/bin/httpick"

# Runs again when the script changes, as it holds the OpenTUI version.
# touch: unzip keeps the old dates from the archive.
$(OPENTUI): scripts/fetch-opentui.sh
	./scripts/fetch-opentui.sh
	touch $@
