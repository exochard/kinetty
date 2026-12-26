SHELL := /usr/bin/env bash
.PHONY: build check bench install dist

PREFIX ?= $(HOME)/.local
CARGO ?= cargo
BIN = $(or $(CARGO_TARGET_DIR),target)/release/kinetty

build:
	$(CARGO) build --locked --release

check:
	$(CARGO) fmt --all -- --check
	$(CARGO) clippy --locked --all-targets -- -D warnings
	$(CARGO) test --locked --all-targets
	$(CARGO) build --locked --release

bench: build
	python3 scripts/bench.py "$(BIN)"

install: build
	install -Dm755 "$(BIN)" "$(DESTDIR)$(PREFIX)/bin/kinetty"
	install -Dm644 completions/kinetty.bash "$(DESTDIR)$(PREFIX)/share/bash-completion/completions/kinetty"
	install -Dm644 completions/_kinetty "$(DESTDIR)$(PREFIX)/share/zsh/site-functions/_kinetty"
	install -Dm644 completions/kinetty.fish "$(DESTDIR)$(PREFIX)/share/fish/vendor_completions.d/kinetty.fish"

dist:
	RUSTFLAGS="$${RUSTFLAGS:-} --remap-path-prefix=$$HOME=~ --remap-path-prefix=$$PWD=." $(CARGO) build --locked --release
	python3 scripts/package.py "$(BIN)" "$$(rustc -vV | sed -n 's/^host: //p')"
