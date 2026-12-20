SHELL := /usr/bin/env bash
.PHONY: build check install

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

install: build
	install -Dm755 "$(BIN)" "$(DESTDIR)$(PREFIX)/bin/kinetty"
