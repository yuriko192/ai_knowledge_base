# Cowrite

A local-first knowledge and document management server built in **Rust** for both **humans** and **AI agents** to store, search, review, and update project documentation.

> **Project Status:** Phases 1 to 9 are implemented, and Phase 9 is not yet checked against a real Confluence site. More automated tests are planned. The full system design is documented in [`notes.md`](example/plan/notes.md), and Phase 1 is specified in [`plan/phase-1/spec.md`](example/plan/phase-1/spec.md).

## Key Features

- **Single Local-Network Server**: Runs as one Rust binary (`http://<LAN>:6900`) serving both a **Web UI** (`/`, `/api/*`, powered by `maud` + HTMX v2 + embedded TS/SCSS bundles with zero runtime Node/CDN dependencies) and a stateless **Streamable HTTP MCP Server** (`/mcp`) for concurrent AI agent connections.
- **Files First, Rebuildable Index**: Documents live as plain `.md` files on disk inside a single configurable data directory (`COWRITE_DIR`), backed by an isolated local-only per-project SQLite database (`knowledge.db`) whose document index can be rebuilt from disk without affecting other projects. Version history and unpublished drafts exist only in this database, so back it up and do not delete it by hand.
- **Confluence-Flavored Markdown (CFM)**: Standard GFM + YAML frontmatter + Confluence directives (`:::info`, `:::expand`, `:status`, `:jira`, `::toc`) + lossless HTML/XML escape hatches, with all comment text rendered visibly and script-content warnings for unsafe markup.
- **Direct Agent Edits with Full Auditability**: Supports both **Live** and **Draft** editing (with **Code Only**, **Side by Side**, and **Preview** editor modes), inline document renaming, a **Move File popup** (project selector + navigable directory picker) for moving documents within a project (preserving document ID) or across projects (add-then-delete), `_assets/` attachment management, two-layer concurrency control for live documents (`expected_hash` optimistic locking + non-blocking per-file locks), and a **BLAKE3 content-addressed Merkle DAG** with project history, side-by-side diffs, and one-click commit or file revert.
- **Shared Draft Editing**: The user and AI agents can edit the same draft at the same time. The CodeMirror 6 editor and the server exchange small versioned changes (operational transformation), so agent edits appear in the open editor without overwriting the user's text. Both can save a draft to live.
- **Text & Hybrid Search**: Exact text search in live documents for agents (`grep_documents`), plus ranked search that combines SQLite **FTS5** (BM25) full-text search and semantic vector search (**`sqlite-vec`** + local **Ollama** `embeddinggemma:300m`) ranked with Reciprocal Rank Fusion (RRF), with automatic offline backfill.
- **Confluence Cloud Bi-Directional Sync**: Manual single-page URL import, periodic encrypted non-destructive drift polling (Live & Draft), 3-way diffs, scoped single-agent revocable merge tokens for assisted merges, and human-triggered Draft/Live publishing.
- **Customizable Web UI Themes**: Built-in Light, Dark, and System themes plus user-defined CSS-token themes stored in `<data_dir>/themes/` with a live Web UI Theme Editor, YAML import/export, and zero-FOUC switching.
- **Security-First LAN Design**: Single-user password login with Argon2id + AEAD envelope encryption for Confluence credentials, cached remote snapshots, and merge tokens, plus split-key browser **Ed25519 request signing** protecting every `/api/*` call. `/mcp` has no authentication by design. By default only programs on the computer of the server can connect; with `mcp_access: network`, any client that can reach the server can use `/mcp` to read and change local documents. Through it, an agent cannot publish to Confluence. While the vault is unlocked, it can import any Confluence page that a saved profile can read. The changes of a linked page are shown only with a merge token from the Web UI.

## Architecture

```text
┌──────────────────────────────────────────────────────────┐
│          cowrite (Single HTTP Server :6900)              │
│                                                          │
│  ┌─────────────────────┐      ┌───────────────────────┐  │
│  │  Web UI + REST API  │      │  MCP Server (HTTP)    │  │
│  │  http://<LAN>:6900/ │      │  http://<LAN>:6900/   │  │
│  │  (Cookie + Ed25519) │      │  mcp                  │  │
│  └──────────┬──────────┘      └───────────┬───────────┘  │
│             └──────────────┬──────────────┘              │
│                            ▼                             │
│             ┌─────────────────────────────┐              │
│             │   Core Knowledge Engine     │              │
│             │  • Project & Subproject Reg │              │
│             │  • Doc CRUD & Merkle DAG    │              │
│             │  • Hybrid Search (FTS+Vec)  │              │
│             │  • File Watcher / Reindexer │              │
│             │  • Confluence Sync/Publish  │              │
│             └──────────────┬──────────────┘              │
└────────────────────────────┼─────────────────────────────┘
                             │
       ┌─────────────────────┼─────────────────────┐
       ▼                     ▼                     ▼
┌────────────────────┐ ┌───────────────────┐ ┌────────────────────┐
│ Single Data Dir    │ │ Local Ollama      │ │ Confluence Cloud   │
│ • config.yaml      │ │ • embeddinggemma  │ │ REST API v2        │
│ • proj/config.yaml │ │   :300m           │ │ (Pull / Publish)   │
│ • proj/knowledge.db│ └───────────────────┘ └────────────────────┘
│ • proj/(sub/)*.md  │
└────────────────────┘
```

## Install

You need Rust and pnpm.

```sh
make install
cowrite start
```

`make install` installs the frontend dependencies, builds the release binary, copies it to `~/.local/bin`, and installs a launchd agent on macOS or a systemd user service on Linux. Run it again to update. It restarts the server only when the server was already running. `~/.local/bin` has to be in your `PATH`.

```sh
cowrite start      # start the server in the background, and at every login
cowrite stop       # stop it, and no longer start it at login
cowrite restart    # stop it and start it again
cowrite logs       # show its last messages. Add -f to follow them
```

These commands control only the installed server, not one from `make run`. They work on macOS and Linux.

The installed server keeps its documents in `~/cowrite` and listens where `config.yaml` there says, `0.0.0.0:6900` by default. Open `http://127.0.0.1:6900` and choose a password right after the first start, because others on your network can reach the page too.

Use `make install INSTALL_DATA_DIR=/some/path` for another data directory. Later updates keep it. Use `PREFIX=/some/path` to install elsewhere, and pass it again when you update. For `cowrite status` on the installed data, set `COWRITE_DIR` to the same directory.

To work on the code, `make run` builds and runs the server in the terminal, with the data in [`example/`](example/), on port 6901.

## Connecting an Agent

The server offers its tools at `/mcp`. To add it to Claude Code, for all your projects:

```sh
make mcp
```

Run it again to update the address. Use `make mcp MCP_URL=http://127.0.0.1:6901/mcp` for another one, such as the server of `make run`.

Settings in the root `config.yaml`:

| Setting | Default | Meaning |
| --- | --- | --- |
| `server.mcp_path` | `/mcp` | Where the endpoint is. A change needs a restart. |
| `server.mcp_access` | `local` | `local`: only programs on the computer of the server. `network`: any client that can reach the server, without a password. |

In Docker, connections come from the address of the bridge, so `network` is needed there. The page **Settings** shows the address and who can connect.

## Data Directory Layout

All global settings and project knowledge live under a single root directory (`--data-dir` / `COWRITE_DIR`, defaulting to `./data`). In this repository, `make` uses [`example/`](example/), which holds the project's own plans:

```text
<data_dir>/
├── config.yaml                 # Global settings (server, UI theme, auth vault, Ollama, Confluence profiles)
├── global.db                   # Local-only project folder to UUID mapping
├── themes/                     # Optional custom Web UI theme definitions (*.yaml)
├── _index.md                   # Optional order of the projects
├── big-project/
│   ├── config.yaml             # Project marker + durable project/subproject configuration
│   ├── knowledge.db            # Local-only SQLite DB (WAL mode; holds history and drafts)
│   ├── _index.md               # Optional order of the sidebar and project pages
│   ├── _assets/                # Active images & attachments referenced by live/draft docs
│   ├── architecture.md         # Root-level document
│   ├── billing-service/        # Subproject (every non-hidden, non-_assets subfolder)
│   │   ├── overview.md
│   │   └── invoicing.md
│   └── auth-service/
│       └── tokens.md
└── side-project/
    ├── config.yaml
    ├── knowledge.db
    └── notes.md
```

The root `config.yaml` is not tracked by Git, because it will hold encrypted credentials. The app creates it with defaults on first run, or you can copy [`example/config.yaml.template`](example/config.yaml.template).

## Planned Tech Stack

| Layer | Technology |
| --- | --- |
| HTTP Server & Runtime | `axum`, `tokio` |
| Web UI | `maud` (compile-time HTML-in-Rust), **HTMX v2** (`htmx.org`), TypeScript + SCSS (`pnpm`, `esbuild`, Dart `sass`) embedded via `rust-embed`; CodeMirror 6 with `@codemirror/collab` for the draft editor |
| Config & Core Utilities | `serde`, `serde-saphyr` (pure-Rust YAML), `jiff` (UTC timestamps) |
| Database & Search | `rusqlite` (bundled SQLite + FTS5), `regex` (exact text search), `sqlite-vec`, local Ollama (`embeddinggemma:300m`) |
| MCP Server | `rmcp` 3.x (stateless Streamable HTTP transport at `/mcp`, MCP 2026-07-28) |
| Markdown & Confluence | `pulldown-cmark`, `quick-xml` |
| Versioning & Watcher | `blake3`, `zstd`, `diffy` / `similar`, `notify` |
| Security & Crypto | `argon2`, `chacha20poly1305` / `aes-gcm`, `ed25519-dalek`, `sha2`, `zeroize`; `@noble/*` in browser |

## Implementation Roadmap

Development is organized into 13 incremental phases so the base Web UI ships in Phase 1 and serves as the review harness for every subsequent phase:

| Phase | Focus | Spec / Status |
| --- | --- | --- |
| **Phase 1** | Core Storage, Discovery & Base Web UI | [`plan/phase-1/spec.md`](example/plan/phase-1/spec.md) — Implemented |
| **Phase 2** | Automated Project Health Recovery | [`plan/phase-2/spec.md`](example/plan/phase-2/spec.md) — Implemented |
| **Phase 3** | Merkle DAG History, Concurrency, Drafts & Attachments | [`plan/phase-3/spec.md`](example/plan/phase-3/spec.md) — Implemented |
| **Phase 4** | Live File Watcher (`external_fs` commits & rename detection) | [`plan/phase-4/spec.md`](example/plan/phase-4/spec.md) — Implemented |
| **Phase 5** | Auth, Request Signing & Vault Encryption | [`plan/phase-5/spec.md`](example/plan/phase-5/spec.md) — Implemented |
| **Phase 6** | Text & Hybrid Search (FTS5 + Ollama `sqlite-vec` + RRF) | [`plan/phase-6/spec.md`](example/plan/phase-6/spec.md) — Implemented |
| **Phase 7** | MCP Server (Streamable HTTP `/mcp`) | [`plan/phase-7/spec.md`](example/plan/phase-7/spec.md) — Implemented |
| **Phase 8** | Confluence-Flavored Markdown (CFM) Renderer | [`plan/phase-8/spec.md`](example/plan/phase-8/spec.md) — Implemented, not yet compared with real pages |
| **Phase 8.5** | Mermaid Diagram Rendering | [`plan/phase-8/spec.md`](example/plan/phase-8/spec.md), section 7 — Implemented |
| **Phase 9** | Confluence Cloud Sync, Drift & Publishing | [`plan/phase-9/spec.md`](example/plan/phase-9/spec.md) — Implemented, not yet checked against a real site |
| **Phase 10** | Performance: Partial Page Rendering & Sidebar Refresh | Planned |
| **Phase 11** | Custom Web UI Themes | Planned |
| **Phase 12** | Zero-Downtime Embedding Model Switching | Planned |
| **Phase 13** | Symlink Handling | Planned |

## Documentation

- [`notes.md`](example/plan/notes.md) — Complete system design, security model, Confluence sync workflow, SQLite schema, MCP tool surface, and 13-phase roadmap.
- [`plan/phase-1/spec.md`](example/plan/phase-1/spec.md) — Detailed Phase 1 specification (crate layout, CLI, YAML schemas, SQLite migrations, GFM renderer, HTTP routes, and acceptance criteria).
- [`plan/phase-2/spec.md`](example/plan/phase-2/spec.md) — Phase 2 specification (one-click recovery for broken projects).
- [`plan/phase-3/spec.md`](example/plan/phase-3/spec.md) — Phase 3 specification (version history, conflict checks, shared drafts, and attachments).
- [`plan/phase-4/spec.md`](example/plan/phase-4/spec.md) — Phase 4 specification (file watcher and live pages).
- [`plan/phase-5/spec.md`](example/plan/phase-5/spec.md) — Phase 5 specification (password, signed requests, and vault encryption).
- [`plan/phase-6/spec.md`](example/plan/phase-6/spec.md) — Phase 6 specification (keyword, semantic, and exact text search).
- [`plan/phase-7/spec.md`](example/plan/phase-7/spec.md) — Phase 7 specification (MCP server for agents, installation, and background service).
- [`plan/phase-9/spec.md`](example/plan/phase-9/spec.md) — Phase 9 specification (import, drift, merging, and publishing with Confluence Cloud).

## License

This project is licensed under the [Elastic License 2.0](LICENSE).
