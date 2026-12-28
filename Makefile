.PHONY: help install install-bin install-service-Linux install-service-Darwin build build-frontend build-release typecheck serve run dev init status clean mcp

MCP_NAME := cowrite
MCP_URL ?= http://127.0.0.1:6900/mcp

DATA_DIR ?= ./example
HOST ?=
PORT ?= 6901

PREFIX ?= $(HOME)/.local
OS := $(shell uname)
PLIST = $(DESTDIR)$(HOME)/Library/Application Support/cowrite/cowrite.plist
UNIT = $(DESTDIR)$(PREFIX)/share/systemd/user/cowrite.service

# An update must not move the server away from its documents.
ifeq ($(origin INSTALL_DATA_DIR),undefined)
ifeq ($(OS),Darwin)
INSTALL_DATA_DIR := $(shell d=$$(plutil -extract ProgramArguments.3 raw "$(PLIST)" 2>/dev/null) && printf %s "$$d")
else
INSTALL_DATA_DIR := $(shell sed -n 's|^ExecStart=.* --data-dir "\(.*\)"$$|\1|p' "$(UNIT)" 2>/dev/null)
endif
ifeq ($(INSTALL_DATA_DIR),)
INSTALL_DATA_DIR := $(HOME)/cowrite
endif
endif
DATA_PATH = $(if $(filter /%,$(INSTALL_DATA_DIR)),,$(CURDIR)/)$(INSTALL_DATA_DIR)
FRONTEND_DEPS := frontend/node_modules/.modules.yaml

SERVE_ARGS := --data-dir "$(DATA_DIR)"
ifneq ($(HOST),)
SERVE_ARGS += --host "$(HOST)"
endif
ifneq ($(PORT),)
SERVE_ARGS += --port "$(PORT)"
endif

.DEFAULT_GOAL := build

help: ## Show available targets
	@grep -E '^[a-zA-Z_-]+:.*?## ' $(MAKEFILE_LIST) | awk 'BEGIN {FS = ":.*?## "}; {printf "  %-16s %s\n", $$1, $$2}'

# The server starts only when it was already running.
install: install-service-$(OS) ## Install or update the cowrite command and its service (override PREFIX, INSTALL_DATA_DIR)

install-bin: build-release
	mkdir -p "$(DESTDIR)$(PREFIX)/bin"
	install -m 755 target/release/cowrite "$(DESTDIR)$(PREFIX)/bin/cowrite"

install-service-Linux: install-bin
	mkdir -p "$(DESTDIR)$(PREFIX)/share/systemd/user"
	sed -e 's|@APP@|$(PREFIX)/bin/cowrite|' -e 's|@DATA@|$(DATA_PATH)|' \
		scripts/cowrite.service > "$(UNIT)"
	systemctl --user daemon-reload
	if systemctl --user --quiet is-active cowrite; then "$(PREFIX)/bin/cowrite" restart; fi

install-service-Darwin: install-bin
	mkdir -p "$(DESTDIR)$(HOME)/Library/Application Support/cowrite" "$(DESTDIR)$(HOME)/Library/Logs"
	install -m 644 scripts/cowrite.plist "$(PLIST)"
	plutil -insert ProgramArguments.0 -string "$(PREFIX)/bin/cowrite" "$(PLIST)"
	plutil -insert ProgramArguments.3 -string "$(DATA_PATH)" "$(PLIST)"
	plutil -replace StandardOutPath -string "$(HOME)/Library/Logs/cowrite.log" "$(PLIST)"
	plutil -replace StandardErrorPath -string "$(HOME)/Library/Logs/cowrite.log" "$(PLIST)"
	if launchctl print "gui/$$(id -u)/cowrite" 2>/dev/null | grep -q 'pid = '; then "$(PREFIX)/bin/cowrite" restart; fi

mcp: ## Add the MCP server to Claude Code, or update its address (override MCP_URL)
	@command -v claude >/dev/null || { echo 'Claude Code is not installed.'; exit 1; }
	@claude mcp remove --scope user $(MCP_NAME) >/dev/null 2>&1 || true
	claude mcp add --transport http --scope user $(MCP_NAME) "$(MCP_URL)"

$(FRONTEND_DEPS): frontend/package.json frontend/pnpm-lock.yaml frontend/pnpm-workspace.yaml
	pnpm --dir frontend install
	@touch $@

typecheck: $(FRONTEND_DEPS) ## Typecheck frontend TypeScript
	pnpm --dir frontend typecheck

build-frontend: $(FRONTEND_DEPS) ## Build frontend JS and CSS bundles into static/dist/
	pnpm --dir frontend build

build: build-frontend ## Build frontend bundles and Rust binary (debug)
	cargo build

build-release: typecheck build-frontend ## Typecheck, build frontend, and build release Rust binary
	cargo build --release

serve: ## Run the server without rebuilding frontend (override DATA_DIR, HOST, PORT)
	cargo run -- serve $(SERVE_ARGS)

run: build-frontend serve ## Build frontend and run the server (override DATA_DIR, HOST, PORT)

dev: $(FRONTEND_DEPS) ## Watch frontend assets and restart the server on Rust changes
	@trap 'kill 0' EXIT INT TERM; \
	pnpm --dir frontend dev & \
	sh scripts/dev-serve.sh $(SERVE_ARGS)

init: ## Initialize DATA_DIR and default config.yaml
	cargo run -- init --data-dir "$(DATA_DIR)"

status: ## Show discovered projects and health diagnostics
	cargo run -- status --data-dir "$(DATA_DIR)"

clean: ## Remove build artifacts (target/ and static/dist/)
	cargo clean
	rm -rf static/dist
