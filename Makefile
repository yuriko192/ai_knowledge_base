.PHONY: help install build build-frontend build-release typecheck serve run dev init status clean

DATA_DIR ?= ./example
HOST ?=
PORT ?= 6901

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

install: ## Install frontend dependencies with pnpm
	pnpm --dir frontend install

typecheck: ## Typecheck frontend TypeScript
	pnpm --dir frontend typecheck

build-frontend: ## Build frontend JS and CSS bundles into static/dist/
	pnpm --dir frontend build

build: build-frontend ## Build frontend bundles and Rust binary (debug)
	cargo build

build-release: typecheck build-frontend ## Typecheck, build frontend, and build release Rust binary
	cargo build --release

serve: ## Run the server without rebuilding frontend (override DATA_DIR, HOST, PORT)
	cargo run -- serve $(SERVE_ARGS)

run: build-frontend serve ## Build frontend and run the server (override DATA_DIR, HOST, PORT)

dev: ## Watch frontend assets and restart the server on Rust changes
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
