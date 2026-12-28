# Phase 1 Specification — Core Storage, Discovery & Base Web UI

> **Source design**: [`notes.md`](../notes.md) (Section 10 — *Phase 1: Core Storage, Discovery & Base Web UI*)
> **Status**: Implemented. More automated tests are still planned.

---

## 1. Objective & Scope

Phase 1 delivers the foundational Rust codebase and **working base Web UI** for `ai_knowledge`: a single Axum HTTP binary with `<data_dir>` configuration and discovery, clear file-level diagnostics for manual troubleshooting, per-project SQLite initialization (`project_parameters`, `subprojects`, `documents`), live Markdown (`.md`) CRUD with frontmatter parsing, standard GFM rendering (with visible comment text), and a Maud + HTMX Web UI for managing projects, subprojects, and live documents directly in the browser.

Shipping the base Web UI in Phase 1 establishes the visual shell used to review and test every subsequent phase (Phases 2–13) directly through the browser.

### 1.1 In Scope (Phase 1)
- **Rust project scaffold**: Single Cargo package (`ai_knowledge`) exposing a reusable core library crate (`src/lib.rs`) and CLI/server binary (`src/main.rs`).
- **Global & per-project YAML configuration**: Parsing, validation, defaults, and atomic write-and-rename persistence for `<data_dir>/config.yaml` and `<data_dir>/<project>/config.yaml` (preserving optional future `auth`, `embeddings`, and `confluence` blocks).
- **Project & subproject discovery + manual-recovery diagnostics**: Scanning `<data_dir>/`, recursively syncing all non-hidden, non-`_assets/` subdirectories into `subprojects`, and detecting broken states (missing/invalid `config.yaml`, unknown Confluence profile ref, missing configured subproject folder, corrupted or unavailable `knowledge.db`) with exact **affected file/directory paths** and **error messages** so the user can fix them manually on disk (plus a manual rescan trigger).
- **Per-project SQLite (`<project>/knowledge.db`)**: WAL-mode connection setup and an incremental versioned migration runner creating **Phase 1 tables only** (`schema_version = 2`: `project_parameters`, `subprojects`, `documents`).
- **Global SQLite (`<data_dir>/global.db`)**: Maps each project folder to the stable UUID used in URLs and the API (section 5.4).
- **Startup & rescan disk reconciliation**: Aligning `subprojects` and `documents` in `knowledge.db` with `.md` files on disk (including rename detection by frontmatter `id`, then by BLAKE3 `blob_hash`, to preserve `documents.id`).
- **Live `.md` document CRUD & frontmatter**: Creating, reading, updating, moving/renaming within a project (preserving `documents.id`), moving documents across projects (via add-then-delete), and deleting live `.md` files on disk; parsing YAML frontmatter (`id`, `title`, `tags`, `created_at`) with filename title fallback and no hidden comments. A save changes only the related frontmatter lines.
- **Manual ordering**: `<project>/_index.md` stores the order of the sidebar and project pages (section 3.5).
- **Standard GFM renderer (`pulldown-cmark`)**: Shared Rust Markdown-to-HTML renderer supporting standard GitHub Flavored Markdown with **all comment syntax HTML-escaped and rendered visibly** (no hidden comments) and XSS-safe link/HTML handling.
- **Foundational Web UI (Maud + HTMX + TS/SCSS)**: Single Axum HTTP server rendering compile-time type-checked HTML in Rust via `maud` (`axum` feature) alongside `esbuild` + `sass`-compiled frontend bundles (`pnpm` toolchain, embedded into the Rust binary via `rust-embed` for zero runtime Node/CDN dependencies):
  - Project & nested subproject tree sidebar, plus UI-driven project/subproject creation and `<project>/config.yaml` editing.
  - **Project Health & Error Banner** displaying affected file/folder paths, exact validation/DB errors, manual fix hints, and a **Rescan** button.
  - **Local Live View** (standard GFM rendered HTML, breadcrumbs, metadata/tags, inline title rename, **Move** popup with project selector and navigable directory list for same-project and cross-project moves, delete).
  - **Basic Direct Live Markdown Editor** with 3 switchable view modes (**Code Only**, **Side by Side**, **Preview**) powered by server-rendered HTMX live preview (`POST /api/preview`), saving directly to the live `.md` file on disk.
- **CLI bootstrap**: Subcommands `serve` (default), `init`, and `status`.

### 1.2 Out of Scope (Deferred to Later Phases)
| Deferred Capability | Target Phase | Phase 1 Forward-Compatibility Hook |
| --- | --- | --- |
| Automated one-click recovery (`init_project_config`, `rebuild_project_db`, missing subproject recreate/remove) | Phase 2 | Discovery already reports structured `HealthIssueCode`s, affected paths, and exact diagnostics in the Project Health banner; Phase 2 attaches one-click recovery actions to those exact issue codes. |
| Confluence-Flavored Markdown (CFM) extensions (`:::info`, `:::expand`, `:status`, `:jira`, `::toc`, raw HTML complex tables, `confluence-xml` blocks) | Phase 8 | Local Live View and `POST /api/preview` share a single `markdown::render_html` pipeline; Phase 8 upgrades this renderer in place. |
| BLAKE3 Merkle DAG (`blobs`, `trees`, `commits`, `refs`, `commit_changes`), `expected_hash` + `try_lock` concurrency, `batch_update_documents`, Draft Mode (`document_drafts`), Attachments (`attachments` + `_assets/` uploads), History/Diff/Revert UI | Phase 3 | `documents` already stores `blob_hash = BLAKE3(content)` with `idx_documents_blob_hash` and preserves `documents.id` across renames; discovery reserves and skips `_assets/`; migration runner (`schema_version = 2`) reserves later versions for DAG/draft/attachment tables. |
| Password login, Argon2id KDF, AEAD vault encryption, encrypted Confluence credentials, split-key browser Ed25519 request signing on `/api/*` | Phase 5 | Root `config.yaml` accepts and round-trips optional `auth` and encrypted `confluence` fields; Axum router separates `/health` and `/static/*` from `/api/*`; `frontend/` TypeScript + `esbuild` pipeline (`pnpm`) is ready to bundle `@noble/*` and hook `htmx:configRequest` cleanly. |
| Live debounced `notify` file watcher & `external_fs` commits | Phase 4 | Startup/rescan reconciliation establishes disk-vs-DB sync and rename matching (by frontmatter `id`, then `blob_hash`) that the live watcher reuses. |
| Text and hybrid search (`chunks`, `chunks_fts`, `chunks_vec`, `grep_documents`), Ollama embeddings, RRF ranking, Web UI Search Bar | Phase 6 | Root and per-project `config.yaml` parse and preserve `embeddings` config; top navigation layout leaves space for the Search Bar. |
| Streamable HTTP MCP server (`/mcp` via `rmcp`, including `create_project` / `create_subproject` tools) | Phase 7 | `server.mcp_path` is parsed and validated in root `config.yaml`; core `KnowledgeEngine` APIs (`create_project`, `create_subproject`, document CRUD) are decoupled from HTML views so MCP tools invoke the engine directly. |
| Confluence Cloud sync, drift polling, encrypted remote cache, Confluence Mode (Live/Draft), 3-way diff, merge tokens, Draft/Live publishing | Phase 9 | `confluence.profiles` and per-project `default_confluence_profile` are parsed and cross-validated in Phase 1; frontmatter parser preserves unknown `confluence_*` keys verbatim; document page header leaves room for the Local <-> Confluence mode switcher. |
| Embedding model switching & zero-downtime background re-embedding *(Low Priority)* | Phase 12 | `project_parameters` table exists in Phase 1 to store `embedding_model` and `embedding_dim` later. |
| Symlink diagnostics and clear symlink errors *(Last / Low Priority)* | Phase 13 | Scans skip symlinks, and paths that leave the project through a symlink are rejected (section 3.2). |

---

## 2. Crate Structure, Dependencies & CLI Entrypoint

### 2.1 Recommended Module Layout

> Phase 8 adds `markdown/cfm.rs` and `markdown/table.rs`, and Phase 8.5 adds `frontend/src/rendered.ts` and `frontend/src/mermaid.ts`. See [Phase 8](../phase-8/spec.md).
>
> Phase 3 adds `history/`, `draft/`, `attachment/` and more. See [Phase 3, section 12](../phase-3/spec.md).
```text
ai_knowledge/
├── Cargo.toml
├── frontend/
│   ├── package.json            # pnpm scripts: build, dev (parallel watch), typecheck
│   ├── pnpm-lock.yaml
│   ├── tsconfig.json           # Strict TypeScript config (checked via tsc --noEmit)
│   ├── src/
│   │   ├── app.ts              # Loaded on every page: htmx.org v2, sidebar, modals, menus, reordering, inline rename, error messages
│   │   ├── types.d.ts          # Global type declarations
│   │   └── pages/
│   │       ├── document.ts     # Move File popup
│   │       └── editor.ts       # Editor view modes, live preview, save shortcut
│   └── styles/
│       ├── app.scss            # Entry stylesheet importing modular partials
│       ├── _tokens.scss        # Colors, spacing, typography custom properties
│       ├── _layout.scss        # Shell, top bar, sidebar tree, breadcrumbs
│       ├── _components.scss    # Shared components (buttons, cards, modals, banners, error boxes)
│       ├── _gfm.scss           # Standard GFM typography & visible comment styling (used by document and editor)
│       └── pages/              # One stylesheet per page: dashboard, document, editor, project, settings
├── static/
│   └── dist/                   # Build output embedded by rust-embed (app.js, app.css, pages/*)
└── src/
    ├── main.rs                 # CLI entrypoint (clap), tracing init, Tokio runtime
    ├── lib.rs                  # Public core engine exports
    ├── error.rs                # Unified EngineError enum & HTTP/exit-code mapping
    ├── ordering.rs             # Reads and writes _index.md; orders sidebar and project page entries
    ├── trash.rs                # Deleted folders: move to .trash, erase after 30 days (Phase 2)
    ├── path.rs                 # Normalized relative paths, traversal guards, reserved-name rules
    ├── config/
    │   ├── mod.rs              # Module header: declarations & pub use re-exports only
    │   ├── config.rs           # Root <data_dir>/config.yaml schema & defaults (main package file)
    │   ├── project.rs          # Per-project <project>/config.yaml schema & validation
    │   └── io.rs               # Atomic temp-file + fsync + rename YAML writer
    ├── db/
    │   ├── mod.rs              # Module header: declarations & pub use re-exports only
    │   ├── database.rs         # SQLite connection open, PRAGMAs, quick_check (main package file)
    │   ├── global.rs           # <data_dir>/global.db: project slug to UUID mapping
    │   └── migrations.rs       # Incremental versioned migration runner (v1 and v2 in Phase 1)
    ├── discovery/
    │   ├── mod.rs              # Module header: declarations & pub use re-exports only
    │   ├── discovery.rs        # Project/subproject directory scanner & diagnostics builder (main package file)
    │   ├── health.rs           # ProjectHealth, IssueSeverity, HealthIssueCode, HealthIssue types
    │   ├── recovery.rs         # File operations of the repairs (Phase 2)
    │   └── reconcile.rs        # Startup/rescan working-tree sync & rename detection (frontmatter id, then blob_hash)
    ├── document/
    │   ├── mod.rs              # Module header: declarations & pub use re-exports only
    │   ├── document.rs         # Live .md document CRUD: create, read, update, move, delete (main package file)
    │   └── frontmatter.rs      # YAML frontmatter parsing & single-field edits (other lines stay unchanged)
    ├── markdown/
    │   ├── mod.rs              # Module header: declarations & pub use re-exports only
    │   ├── links.rs            # Resolves relative links to project files
    │   └── markdown.rs         # Standard GFM renderer: pulldown-cmark, visible comments, XSS safety (main package file)
    ├── engine.rs               # KnowledgeEngine facade & live ProjectRegistry
    └── server/
        ├── mod.rs              # Module header: declarations & pub use re-exports only
        ├── server.rs           # AppState, Axum router/server bootstrap, graceful shutdown (main package file)
        ├── assets.rs           # Embedded static file handler (/static/*)
        ├── pages.rs            # Maud HTML page handlers (/, /projects/*, /doc/*)
        ├── links.rs            # Renders a document with local links rewritten to app URLs
        ├── api.rs              # REST & HTMX endpoints (/health, /api/preview, /api/system/*, /api/projects/*)
        └── views/              # Composable Maud HTML-in-Rust components & pages
            ├── mod.rs          # Module header: declarations & pub use re-exports only
            ├── icons.rs        # Inline SVG icons
            ├── layout.rs       # App shell (top bar, sidebar, breadcrumbs, toast container, health banner slot, main content)
            ├── components.rs   # Reusable partials (health banner, recursive sidebar tree, preview)
            ├── dashboard.rs    # Home / projects overview
            ├── project.rs      # Project overview & config.yaml settings form
            ├── document.rs     # Local Live View, direct live editor, new document page
            └── error.rs        # Styled HTTP 404/400/500 error views
```

> **Module convention (`mod.rs` as header + package main file)**: Every `mod.rs` acts strictly like a C/C++ header file—containing only `mod` declarations and `pub use` re-exports that define the package's public surface. Never place struct/enum definitions or implementation logic in `mod.rs`; place each package's primary entrypoint logic in its matching package file (e.g., `config/config.rs`, `db/database.rs`, `discovery/discovery.rs`, `document/document.rs`, `markdown/markdown.rs`, `server/server.rs`) and split supporting types/helpers into sibling files.

### 2.2 Phase 1 Dependencies

**Rust crates (`Cargo.toml`):**
| Concern | Crate | Notes |
| --- | --- | --- |
| Async runtime & HTTP | `tokio` (`rt-multi-thread`, `macros`, `signal`, `sync`), `axum` | Single LAN HTTP listener |
| Web UI HTML & assets | `maud` (`axum`), `rust-embed` | Compile-time HTML-in-Rust macros (`IntoResponse`) + embedded `static/dist/` bundles |
| Markdown rendering | `pulldown-cmark` | Standard GFM rendering (extended to CFM in Phase 8) |
| CLI & logging | `clap` (`derive`, `env`), `tracing`, `tracing-subscriber` | Structured logs + CLI flags |
| Serialization & YAML | `serde` (`derive`), `serde_json`, `serde-saphyr` | Pure-Rust YAML with rich error diagnostics + JSON API payloads |
| SQLite | `rusqlite` (`bundled`) | WAL mode, zero system SQLite dependency |
| Content hashing | `blake3` | `documents.blob_hash` & rename detection |
| IDs & timestamps | `uuid` (`v4`), `jiff` (`serde`) | Stable UUIDs & ISO-8601 / RFC 3339 UTC timestamps |
| Errors & atomic I/O | `thiserror`, `tempfile` | Typed errors & same-dir atomic writes |

**Frontend build dependencies (`frontend/package.json`, managed with `pnpm` only):**
| Concern | Package | Notes |
| --- | --- | --- |
| Partial HTML swaps | `htmx.org` (`^2`) | HTMX v2 bundled into `static/dist/app.js` (no external CDN) |
| TypeScript bundler | `esbuild` | Fast TS bundling, minification (`--minify`), and `--watch` mode |
| SCSS compiler | `sass` | Dart Sass CLI (`--style=compressed`, `--watch`) compiling `frontend/styles/app.scss` directly into `static/dist/app.css` |
| Type checking | `typescript` | Static type checking via `pnpm typecheck` (`tsc --noEmit`) |

### 2.3 CLI Interface & Configuration Precedence
Data directory resolution precedence:
1. `--data-dir <PATH>` CLI flag
2. `AI_KNOWLEDGE_DIR` environment variable
3. Default: `./data` (resolved to an absolute path at startup)

Server bind address precedence:
1. `--host <HOST>` / `--port <PORT>` CLI flags (if passed)
2. `server.host` / `server.port` from `<data_dir>/config.yaml`
3. Defaults: `0.0.0.0` and `6900`

Subcommands:
- `ai_knowledge serve [--data-dir <PATH>] [--host <HOST>] [--port <PORT>]` *(default if no subcommand is given)*:
  - Ensures `<data_dir>` and root `config.yaml` exist (creating defaults on first run).
  - Runs project discovery and startup reconciliation for all healthy projects.
  - Starts the Axum HTTP server serving the Web UI and `/api/*`, logging the bound URL, and handles graceful shutdown on `SIGINT`/`SIGTERM`.
- `ai_knowledge init [--data-dir <PATH>]`:
  - Creates `<data_dir>` and writes a default root `config.yaml` if absent (idempotent; fails cleanly if `config.yaml` already exists and is invalid, succeeds without overwriting if valid).
- `ai_knowledge status [--data-dir <PATH>] [--json]`:
  - Runs discovery and prints discovered projects, subprojects, document counts, and any health issues with exact affected file/directory paths and error messages.
- `ai_knowledge start`, `stop`, `restart` and `logs [-f]` *(Phase 7)*:
  - Control the installed background service ([Phase 7 spec](../phase-7/spec.md), section 12). They ignore `--data-dir`.

---

## 3. Data Directory Layout, Path Rules & Configuration

### 3.1 Directory Layout Contract
```text
<data_dir>/
├── config.yaml                 # Global app settings only (never committed)
├── global.db                   # Local-only project folder to UUID mapping (WAL mode)
├── .trash/                     # Deleted projects and subprojects, kept for 30 days (Phase 2)
├── <project-slug>/
│   ├── config.yaml             # Project marker + durable project/subproject config
│   ├── knowledge.db            # Local-only SQLite DB (WAL mode; rebuildable from disk)
│   ├── _index.md               # Optional sidebar/project page order (not a document)
│   ├── _assets/                # Reserved directory (ignored by Phase 1 subproject discovery)
│   ├── <doc>.md                # Root-level live Markdown document
│   └── <subproject>/           # Any non-hidden, non-_assets subdirectory is a subproject
│       ├── <doc>.md
│       └── <nested-sub>/       # Nested subprojects are supported
│           └── <doc>.md
```

### 3.2 Path Normalization & Validation Rules
All stored relative paths (`subprojects.relative_path`, `documents.rel_path`) MUST pass `RelPath` validation:
1. Forward slashes (`/`) only; no leading `/` and no trailing `/`.
2. Non-empty; no empty segments (`//`), no `.` or `..` segments, and no null bytes.
3. No path segment may start with `.` (blocks `.git`, `.jj`, `.DS_Store`, hidden files/dirs).
4. First path segment MUST NOT be `_assets` (reserved for Phase 3 attachments).
5. **Project slugs**: Immediate directory names under `<data_dir>/`. Must be a single non-hidden directory segment containing no path separators (`/` or `\`) and not equal to `.` or `..`.
6. **Document paths**: Must end with `.md` (lowercase `.md` enforced for app-created documents; discovery recognizes `.md` files). Cannot equal `config.yaml`, `knowledge.db*`, or the project-root `_index.md`.
7. **Symlink & traversal safety**: Before disk reads/writes, resolved parent paths are checked to remain strictly within `<project_root>`. Symlinks escaping `<project_root>` are rejected.

### 3.3 Root `<data_dir>/config.yaml` Schema
```yaml
server:
  host: 0.0.0.0
  port: 6900
  mcp_path: /mcp

# Optional in Phase 1 (populated during Phase 5 first-run password setup; preserved if present)
auth: null

embeddings:
  provider: ollama
  base_url: http://127.0.0.1:11434
  model: embeddinggemma:300m

confluence:
  poll_interval_seconds: 1800 # 30 minutes
  profiles: {}
```

Validation rules:
- `server.port`: `1..=65535` (default `6900`).
- `server.mcp_path`: one or more parts of letters, digits, `-` and `_`, each after a `/`, without `/` at the end (default `"/mcp"`). The first part is not `api`, `static`, `health`, `setup`, `login`, `settings` or `projects`.
- `auth`: optional `Option<AuthConfig>` matching `notes.md` §2.3 (`kdf`, `kdf_salt_b64`, `kdf_params`, `vault_key_enc`) so Phase 1 preserves Phase 5 credentials without failing validation.
- `embeddings`: defaults to `provider: "ollama"`, `base_url: "http://127.0.0.1:11434"`, `model: "embeddinggemma:300m"`.
- `confluence`: defaults to `poll_interval_seconds: 1800` (30 minutes; must be `>= 1`), `profiles: {}`. Each profile stores `base_url` plus optional `email_enc` and `api_token_enc` strings (never decrypted in Phase 1).
- **First-run auto-creation**: If `<data_dir>/config.yaml` does not exist when running `serve` or `init`, create `<data_dir>` and atomically write the default config (omitting `auth` when `None`).
- **Never committed**: Phase 5 stores the wrapped vault key and encrypted Confluence credentials in this file. This repository ignores `example/config.yaml` and tracks `example/config.yaml.template` instead.
- **Parse failure**: If `<data_dir>/config.yaml` exists but fails YAML parsing or validation, startup fails immediately with a clear error indicating the exact file path and validation/parse message.

### 3.4 Per-Project `<data_dir>/<project>/config.yaml` Schema
```yaml
id: f1e08cd1-fb2a-47c3-95d1-c4f517c1cbc6 # added by the app
name: Big Project
default_confluence_profile: work # optional

# Optional per-project embedding override (omitted -> inherits root config.yaml)
# embeddings:
#   provider: ollama
#   base_url: http://127.0.0.1:11434
#   model: embeddinggemma:300m

subprojects:
  billing-service:
    name: Billing Service
  auth-service:
    name: Auth Service
```

Validation rules:
- `id`: the project UUID. The app adds it at the first scan if it is missing (section 5.4). Any other text than a UUID is invalid.
- `name`: required, non-empty after trimming.
- `default_confluence_profile`: optional string. If `Some(profile)`, cross-checked against root `config.yaml`'s `confluence.profiles` map (mismatch produces an `UnknownConfluenceProfile` warning).
- `embeddings`: optional override with the same schema as root `embeddings` (preserved verbatim when editing other fields via the Web UI).
- `subprojects`: optional `BTreeMap<String, SubprojectConfig>` (defaults to empty map). Every key MUST pass `RelPath` validation (non-hidden, not `_assets`, no traversal). `SubprojectConfig.name` must be non-empty after trimming.

### 3.5 Per-Project `<data_dir>/<project>/_index.md`
Optional Markdown file that sets the order of items in the sidebar and on project pages. The Web UI creates it on the first reorder.
```markdown
# Index

- overview.md
- billing-service/
- billing-service/invoicing.md
```

- A bullet counts as an entry only if it ends with `.md` (document) or `/` (subproject). Paths are relative to the project root. All other content is preserved, except that CRLF becomes LF (section 3.6).
- Order applies among items in the same folder. Unlisted items come last, sorted by file name. Entries that no longer exist are ignored.
- Renaming a document in the same folder keeps its position. Moving it to another folder or deleting it removes its entry.
- The file is not indexed as a document. Only the one at the project root is special.

### 3.6 Atomic File Persistence
All config writes and live `.md` document writes MUST use atomic write-and-rename:
1. Create a temporary file in the **same directory** as the target file (`tempfile::NamedTempFile::new_in(parent_dir)` so rename stays on the same filesystem).
2. Write full content and call `file.as_file().sync_all()`.
3. Atomically `persist(target_path)` (`rename(2)`).
4. On any failure prior to persist, the temporary file is automatically unlinked on drop.

**Line endings**: every file the app writes uses LF. CRLF from a browser, an API client or an existing file is converted when a document is created, updated, renamed or moved, and when `_index.md` is reordered. Files with CRLF can still be read, and reconciliation never rewrites them (section 4.4).

---

## 4. Project & Subproject Discovery, Manual-Recovery Diagnostics & Reconciliation

### 4.1 Discovery & Diagnostic State Model
Each immediate non-hidden subdirectory `<slug>` of `<data_dir>/` is represented in the runtime `ProjectRegistry` as a `DiscoveredProject`:

```rust
pub enum ProjectHealth {
    Healthy,
    Warning, // Loaded and usable; non-fatal config/subproject warnings exist
    Error,   // Isolated to this project only: locked from loading until fixed
}

pub enum IssueSeverity {
    Warning,
    Error,
}

pub enum HealthIssueCode {
    MissingProjectConfig,      // Error: <project>/config.yaml absent
    InvalidProjectConfig,      // Error: YAML parse or schema validation failed
    CorruptedDatabase,         // Error: knowledge.db is damaged
    DatabaseUnavailable,       // Error: knowledge.db may be healthy but cannot be used (locked, no permission, read-only, disk full, newer schema version)
    UnknownConfluenceProfile,  // Warning: default_confluence_profile not in root config.yaml
    MissingSubprojectPath,     // Warning: subproject configured in config.yaml missing on disk
}

pub struct HealthIssue {
    pub code: HealthIssueCode,
    pub severity: IssueSeverity,
    pub target_path: String,   // Exact path relative to <data_dir>, e.g. "big-project/config.yaml"
    pub message: String,       // Exact parser, validation, or SQLite error message
    pub hint: Option<String>,  // Only for DatabaseUnavailable
    pub actions: Vec<RecoveryAction>, // Repairs the app can run (Phase 2); empty otherwise
}
```

> **Per-project failure isolation**: A database error (`CorruptedDatabase`, `DatabaseUnavailable`) or fatal config error (`MissingProjectConfig`, `InvalidProjectConfig`) **only locks that individual project from being loaded** (`ProjectHealth::Error` -> `503 PROJECT_UNHEALTHY` on project-scoped API routes and a diagnostic view on `GET /projects/{project_id}`). It MUST NEVER abort server startup, halt discovery, or affect any other project in `<data_dir>`.
>
> **Global database failure**: `<data_dir>/global.db` maps project slugs to the UUIDs used in URLs, so it is shared by all projects. If it is corrupt or unreadable, the application MUST NOT start: it stops with an error that names the file (exit code 6). The error separates a corrupted file from an unavailable one, with the same rules as for `knowledge.db` (section 4.2). Only failures in a project's own `knowledge.db` are isolated to that project.
>
> **Recovery**: Phase 1 only reported broken states. [Phase 2](../phase-2/spec.md) adds one-click recovery buttons to the issues it can fix. The others report the exact `target_path` and `message`, and the user clicks **Rescan** after fixing them on disk.

### 4.2 Discovery Algorithm (`Registry::discover_all` / `discover_project`)
For each immediate child entry of `<data_dir>/`:
1. Skip regular files (e.g., root `config.yaml`) and hidden entries starting with `.`.
2. **Project config check**:
   - If `<slug>/config.yaml` does not exist -> record `MissingProjectConfig` (`Error`, `target_path = "<slug>/config.yaml"`), lock only this project from loading, and continue scanning remaining projects.
   - Parse and validate `<slug>/config.yaml` -> on failure, record `InvalidProjectConfig` (`Error`, `target_path = "<slug>/config.yaml"`, `message = <exact YAML/validation error>`), lock only this project from loading, and continue scanning remaining projects.
3. **Confluence profile reference check**:
   - If `project_config.default_confluence_profile` is `Some(p)` and `!root_config.confluence.profiles.contains_key(&p)` -> record `UnknownConfluenceProfile` (`Warning`, `target_path = "<slug>/config.yaml"`, non-fatal so local Markdown docs remain accessible).
4. **Database open & integrity check**:
   - Open `<slug>/knowledge.db` (creating it if absent), configure WAL/PRAGMAs, run `PRAGMA quick_check(1)`, and run incremental migrations.
   - Errors are sorted into `DatabaseUnavailable` and `CorruptedDatabase` as described in the [Phase 2 spec](../phase-2/spec.md), section 2.1. Errors in steps 5 and 6 are sorted the same way.
   - Both are `Error` with `target_path = "<slug>/knowledge.db"` and `message = <exact SQLite/version error>`. Lock **only this project** from loading (never blocking server startup or other projects), and continue scanning remaining projects.
5. **Recursive subproject discovery**:
   - Recursively walk `<slug>/`:
     - Skip hidden entries (leading `.`) and the top-level `_assets` directory.
     - Every other directory at normalized relative path `rel` is a subproject:
       - `relative_path = rel` (e.g., `"billing-service"` or `"billing-service/payments"`)
       - `id` = UUIDv4, assigned when the row is first added and kept while the path exists. It is stored only in `knowledge.db`, so a rebuilt database or a folder renamed on disk gets a new `id`, and old subproject URLs return `404`
       - `parent_id` = `id` of `parent_dir(rel)` (`None` for top-level subprojects)
       - `name = project_config.subprojects.get(&rel).map(|s| s.name.clone()).unwrap_or_else(|| folder_basename(&rel))`
   - Synchronize discovered subprojects into the `subprojects` table inside a transaction (insert new, update `name`/`parent_id`/`updated_at` if changed, delete rows whose directories no longer exist on disk).
   - For each key `cfg_path` in `project_config.subprojects` not found on disk -> record `MissingSubprojectPath` (`Warning`, `target_path = "<slug>/<cfg_path>"`).
6. **Disk-to-DB document reconciliation** (Section 4.4).
7. Assign the project UUID from `global.db` (section 5.4), including for projects in `Error` state.
8. Register the live `ProjectHandle` (SQLite connection mutex, per-project write mutex, parsed config) in `ProjectRegistry`.

### 4.3 Project & Subproject Management Operations (Web UI & Engine)
- `create_project(slug, name, default_confluence_profile)`:
  - Validates `slug` and `name`; fails with `AlreadyExists` if `<data_dir>/<slug>` already exists on disk (cannot be used to silently overwrite an existing uninitialized directory—Phase 2 handles recovery of existing broken directories).
  - Creates directory, atomically writes `<slug>/config.yaml`, opens/migrates `knowledge.db`, and registers the project.
- `create_subproject(project_slug, relative_path, display_name: Option<String>)`:
  - Validates `relative_path` via `RelPath`; fails with `AlreadyExists` if that directory already exists.
  - Creates directory (and any missing intermediate parent directories) on disk.
  - Registers all newly created subproject levels in `subprojects`.
  - If `display_name` is provided (and differs from folder name or explicitly set), updates `<project>/config.yaml`'s `subprojects` map atomically.
- `update_project_config(project_slug, updated_config)`:
  - Validates `updated_config`, preserves optional `embeddings` block if unchanged, writes `<project>/config.yaml` atomically, re-syncs subproject display names in `subprojects`, updates the project name in `global.db`, and refreshes health warnings.
- `rename_project(project_slug, new_name)` and `rename_subproject(project_slug, subproject_id, new_name)`:
  - Change only the display name in `<project>/config.yaml` and the database. The folder, paths, IDs, and URLs stay the same.
- `reorder_entries(project_slug, parent, paths)`:
  - Writes the order of one folder to `<project>/_index.md` (section 3.5) and leaves the rest of the file unchanged.

### 4.4 Startup & Manual-Rescan Working-Tree Reconciliation
Runs for every healthy project during startup discovery and whenever the user triggers a manual **Rescan** (`POST /api/system/projects/refresh`), keeping `knowledge.db` aligned with `.md` files on disk:
1. Recursively collect all valid `.md` files under `<project>/` (skipping hidden entries and `_assets/`), reading `content`, computing `blob_hash = hex(blake3(content))`, and extracting frontmatter (`id`, `title`, `tags`, `created_at`).
2. Compare disk `.md` files against current `documents` rows inside a `BEGIN IMMEDIATE` transaction:
   - **Unchanged** (`rel_path` in both and `disk_blob_hash == db.blob_hash`): keep existing row (refreshing `subproject_id`, `title`, `tags_json`, and `created_at` if they differ).
   - **Modified** (`rel_path` in both and `disk_blob_hash != db.blob_hash`): update `blob_hash`, `title`, `tags_json`, `created_at` and `updated_at` (the time of the scan).
   - **Changed `id`**: if the file holds a different UUID that no other document uses, `documents.id` follows it.
   - **Added** (`rel_path` on disk, absent in DB) and **Deleted** (`rel_path` in DB, absent on disk):
     - **Rename detection**: Pair deleted rows with added files that have the same frontmatter `id`, then with files sharing an identical `blob_hash` (1-to-1 greedy match sorted by path). For each matched pair, update `documents.rel_path`, `subproject_id`, `title`, `tags_json`, `updated_at` in place—**preserving `documents.id`**.
     - Insert remaining added files as new `documents` rows, using the frontmatter `id` if it is an unused UUID and a fresh UUIDv4 otherwise. This is also how a rebuilt `knowledge.db` keeps document IDs.
     - Remove remaining deleted rows from `documents`.
   - Reconciliation never writes to `.md` files.
3. Commit transaction. *(Phase 3 extends this step to also record an `external_fs` commit in the Merkle DAG; Phase 4 triggers it automatically from the `notify` file watcher.)*

---

## 5. SQLite Schemas & Incremental Migrations

### 5.1 Connection Configuration
Every opened `<project>/knowledge.db` MUST execute these pragmas on open:
```sql
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA busy_timeout = 5000;
PRAGMA foreign_keys = OFF;
PRAGMA temp_store = MEMORY;
```
> Consistent with `notes.md` §8, SQLite `FOREIGN KEY` constraints are intentionally disabled; logical references are maintained transactionally in application code. Every regular table includes ISO-8601 UTC `created_at` and `updated_at` timestamps (RFC 3339 with millisecond precision, e.g., `2026-12-26T06:13:25.123Z`).

### 5.2 Incremental Migration Runner
- Bootstrap table creation: `CREATE TABLE IF NOT EXISTS project_parameters (...)`.
- Read `SELECT value FROM project_parameters WHERE key = 'schema_version'`.
  - Missing row -> version `0` (fresh DB).
  - Parsed integer `v > CURRENT_SCHEMA_VERSION` -> return `EngineError::UnsupportedSchemaVersion { found: v, supported: CURRENT_SCHEMA_VERSION }` (mapped to `DatabaseUnavailable` health issue so newer DBs are never silently downgraded or offered for removal).
- For each migration step `m` in `(v + 1)..=CURRENT_SCHEMA_VERSION`:
  - Open an `IMMEDIATE` transaction.
  - Apply DDL for version `m`.
  - Upsert `project_parameters(key='schema_version', value=m.to_string())`.
  - Commit transaction.
- **Phase 1 sets `CURRENT_SCHEMA_VERSION = 2`**. Version 1 creates only `project_parameters`, `subprojects`, and `documents`. Version 2 replaces the path-based `subprojects.id` values with UUIDs and updates `parent_id` and `documents.subproject_id` to match. Later phases append migrations for Merkle DAG, drafts, and attachments (Phase 3), hybrid search (Phase 6), and Confluence sync (Phase 9). Phase 3 sets it to `3`, and the table check only expects the tables of the stored version ([Phase 3, section 2](../phase-3/spec.md)).

### 5.3 Migration v1 DDL (Phase 1 Tables & Indexes Only)
```sql
-- 1. Project-level runtime metadata
CREATE TABLE IF NOT EXISTS project_parameters (
    key        TEXT PRIMARY KEY,
    value      TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

-- 2. Subprojects (every non-hidden, non-_assets subfolder under <project>/)
CREATE TABLE IF NOT EXISTS subprojects (
    id            TEXT PRIMARY KEY,
    parent_id     TEXT NULL,
    name          TEXT NOT NULL,
    relative_path TEXT NOT NULL UNIQUE,
    created_at    TEXT NOT NULL,
    updated_at    TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_subprojects_parent_id
    ON subprojects (parent_id);

-- 3. Live documents currently on disk
CREATE TABLE IF NOT EXISTS documents (
    id            TEXT PRIMARY KEY,
    subproject_id TEXT NULL,
    rel_path      TEXT NOT NULL UNIQUE,
    title         TEXT NOT NULL,
    blob_hash     TEXT NOT NULL,
    tags_json     TEXT NOT NULL,
    created_at    TEXT NOT NULL,
    updated_at    TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_documents_subproject_path
    ON documents (subproject_id, rel_path);
CREATE INDEX IF NOT EXISTS idx_documents_blob_hash
    ON documents (blob_hash);
CREATE INDEX IF NOT EXISTS idx_documents_updated_at
    ON documents (updated_at DESC);
```

### 5.4 Global Database (`<data_dir>/global.db`)
```sql
CREATE TABLE IF NOT EXISTS projects (
    id         TEXT PRIMARY KEY,
    slug       TEXT NOT NULL UNIQUE,
    name       TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
```
- Opened before project discovery with WAL mode and `PRAGMA quick_check(1)`. A failure stops the application (section 4.1).
- It is not a list of projects to maintain. Discovery still finds projects by scanning `<data_dir>/`, and adds a row with a new UUIDv4 for each folder it has not seen before.
- `slug` is the folder name. Changing the display name keeps the ID. The ID is also stored as `id` in `<project>/config.yaml`, which wins over `global.db`, so renaming the folder on disk or deleting `global.db` keeps it. A project without it gets it added at the next scan. A new project always gets a new ID, and so does a copy of a project folder.

---

## 6. Live Document CRUD & Frontmatter Parsing

### 6.1 Frontmatter & Metadata Extraction
When creating, updating, moving, or reconciling a live `.md` file:
- If the file begins with `---\n` (or `---\r\n`) followed by a closing `\n---` (or `\r\n---`) fence:
  - Parse the YAML block via `serde-saphyr` into a lenient map/frontmatter model (ignoring unknown keys).
  - Extract `title` if it is a non-empty string.
  - Extract `tags` if present (YAML sequence of strings, trimmed and deduplicated preserving order; ignores non-string entries gracefully without failing document save).
  - **Unknown fields** (such as `confluence_url`, `confluence_page_id`, `confluence_profile`, `space_key`) are preserved verbatim.
  - **App-written fields**: the app edits single frontmatter lines and leaves all others unchanged (comments, key order, number formatting), except that CRLF becomes LF (section 3.6). It writes `title` only when the user renames the document. If the file has no frontmatter, create and update add a block.
    - Create: adds `id` if missing. An `id` that is a UUID is replaced, because it was copied from another document; any other `id` is the user's own key and is kept.
    - Update: changes no frontmatter line. `updated_at` is stored in the database only, and a line in a file is ignored.
    - Rename: sets `title` if the file already has one, or if the filename cannot hold the new title exactly. Otherwise only the filename changes.
    - Move: never changes `title`.
    - If the YAML is malformed or the line cannot be edited safely, the frontmatter is left unchanged.
  - **Stored fields**: `documents` keeps `id`, `title`, `tags`, `created_at` and `updated_at`. Changes made outside the app are synced from the file on startup and rescan, and when the document is opened (except `id`). Syncing never writes to the file.
  - Malformed YAML frontmatter does **not** block saving a document: fall back gracefully to the filename title and empty tags (`[]`).
- **Title resolution**:
  1. Frontmatter `title` (if non-empty). This is the usual case for Confluence documents. Moving or renaming the file on disk does not change it.
  2. Filename stem (e.g., `billing-service/invoicing.md` -> `"invoicing"`)
- **No hidden comments in Markdown**: There is no concept of hidden/invisible "code comments" in `.md` files (e.g., HTML `<!-- ... -->` comments). Comment syntax in Markdown body text is treated as ordinary visible document content—never stripped or skipped during scanning or rendering.

### 6.2 Core Document Engine API
Each `ProjectHandle` serializes mutations via a per-project async write mutex paired with SQLite `BEGIN IMMEDIATE` transactions and atomic disk temp-file renames, ensuring disk and `knowledge.db` remain consistent under concurrent HTTP requests. *(Full optimistic locking with `expected_hash` and per-file non-blocking `try_lock` are added in Phase 3 alongside the Merkle DAG. Until then, saving in the editor replaces any change made to the file on disk since the editor was opened, without a warning.)*

| Operation | Preconditions | Behavior & Output |
| --- | --- | --- |
| `list_documents(project, subproject_id, recursive)` | Project healthy | Lists live `documents` rows ordered by `rel_path` (supports root-only `subproject_id = None`, exact subproject, or a subproject with all its nested subprojects, matched by ID). |
| `read_document(project, doc_ref)` | `doc_ref` by `document_id` or `rel_path` | Reads live `.md` from disk alongside `documents` metadata, returning `{ id, subproject_id, rel_path, title, tags, content, hash (blob_hash), created_at, updated_at }`. |
| `create_document(project, rel_path, content)` | Valid `RelPath` ending in `.md`; path does not already exist | Auto-creates missing parent subproject dirs (and registers them in `subprojects`), writes `.md` atomically, parses frontmatter, computes `blob_hash = hex(blake3(content))`, inserts `documents` with new UUIDv4, returns `{ id, subproject_id, rel_path, title, tags, hash }`. |
| `update_document(project, doc_ref, content)` | Document exists | Computes `new_hash = hex(blake3(content))`. If unchanged (`new_hash == current.blob_hash`), returns `{ ..., changed: false }`. Otherwise writes `.md` atomically, updates `documents` (`blob_hash`, `title`, `tags_json`, `created_at`, `updated_at`), returns `{ id, rel_path, title, tags, hash, changed: true }`. |
| `rename_document(project, doc_ref, new_title)` | Document exists; the new filename is free in the same folder | Sets the title (section 6.1) and renames the file to `<title>.md` in one step, **preserving `documents.id`** and the position in `_index.md`. A trailing `.md` in the input is ignored. In the filename, `/`, `\` and control characters become `-`, leading dots are removed, and long names are cut to 255 bytes. If the filename is taken or the frontmatter `title` cannot be edited safely, it fails and changes nothing. |
| `move_document(project, doc_ref, new_rel_path)` | Source exists; destination valid `.md` `RelPath` and does not already exist (case-only renames handled via intermediate temp path) | Auto-creates destination subproject dirs (registering in `subprojects`), moves `.md` on disk, re-resolves title (a frontmatter `title` wins; otherwise the new filename stem is used), updates `documents.rel_path`, `subproject_id`, `title`, `updated_at` **preserving `documents.id`**, returns updated metadata. |
| `move_document_across_projects(src_project, doc_ref, dst_project, new_rel_path)` | Source and destination projects healthy; source exists; destination valid `.md` `RelPath` and does not already exist in destination project (delegates to `move_document` when `src_project == dst_project`) | Acquires both projects' write locks in deterministic slug order, reads source `.md`, creates the copy in destination project (`create_document`, auto-creating target subprojects and assigning a new UUIDv4 `documents.id`), then deletes the original from source project (`delete_document`, rolling back destination on delete failure), returning the new destination metadata. |
| `delete_document(project, doc_ref)` | Document exists | Removes `.md` file from disk and deletes row from `documents`. |

### 6.3 Disk + SQLite Write Ordering
For single-document mutations:
1. Acquire per-project write mutex.
2. Stage new file contents to a same-directory temp file (`write_all` + `sync_all`).
3. Start SQLite `BEGIN IMMEDIATE`, validate preconditions, apply `subprojects`/`documents` SQL changes.
4. Atomically persist staged temp file onto target `.md` path (or move/unlink for move/delete).
5. Execute SQLite `COMMIT` and release mutex.

> If step 3 fails, SQLite rolls back and the staged temp file is unlinked with zero disk changes. If the process crashes between steps 4 and 5, the next startup or manual rescan reconciliation (Section 4.4) automatically aligns `knowledge.db` with disk.

---

## 7. Standard GFM Renderer (Phase 1)

Phase 1 provides a clean, shared `markdown::render_html(raw_markdown: &str) -> RenderedMarkdown` module built on `pulldown-cmark`, returning `{ html: String, warnings: Vec<RenderWarning> }`:

1. **Frontmatter stripping**: Strip any valid leading YAML frontmatter block (`---\n...\n---`) before feeding the Markdown body to `pulldown-cmark` (parsed `title` and `tags` are displayed separately in the Web UI document header).
2. **Standard GFM options**: Enable `ENABLE_TABLES`, `ENABLE_STRIKETHROUGH`, `ENABLE_TASKLISTS`, and `ENABLE_FOOTNOTES`.
3. **No hidden comments, XSS-safe HTML handling & script warnings**:
   - Intercept all `Event::Html(raw)` and `Event::InlineHtml(raw)` events emitted by `pulldown-cmark`.
   - **Never strip or hide HTML comments (`<!-- ... -->`)** and never emit raw unescaped HTML into the page.
   - Convert `Event::InlineHtml(raw)` to `Event::Text(raw)` (so `pulldown_cmark::html::push_html` HTML-escapes it visibly inline).
   - Wrap block-level `Event::Html(raw)` in a visible HTML-escaped block (e.g., `<p class="visible-raw-html">...</p>` with `&`, `<`, `>`, `"`, `'` escaped) so standalone comments like `<!-- note -->` render visibly rather than disappearing into the DOM.
   - Sanitize link and image destinations (`Tag::Link`, `Tag::Image`): permit only safe schemes (`http://`, `https://`, `mailto:`, relative paths, `#anchors`) and neutralize unsafe schemes (`javascript:`, `vbscript:`, `data:`).
   - **Script content warning**: Whenever raw HTML/inline HTML outside code blocks/inline code contains `<script` tags or inline event handler attributes (e.g., `onerror=`, `onload=`, `onclick=`), or any link/image uses `javascript:` / `vbscript:`, neutralize/escape it as above **and** emit a `RenderWarning` (e.g., `ScriptContentDetected` with a concise message) in `RenderedMarkdown.warnings`. Code examples inside fenced/indented code blocks or inline `` `code` `` spans do **not** trigger false-positive script warnings.
4. **Local links**: `render_html_with` also rewrites links, through `RenderContext::rewrite_link`. A relative link to a `.md` document or subproject folder in the same project becomes its app URL (`/projects/{project_id}/doc/{id}` or `/projects/{project_id}/subprojects/{subproject_id}`), keeping any `?query` or `#fragment`. Other links and all images keep their destination.
5. **Shared rendering path**: Both **Local Live View** (`GET /projects/{project_id}/doc/{id}`) and **HTMX live preview** (`POST /api/preview`) use this renderer, guaranteeing identical HTML output and warning banners. The preview rewrites local links only when it gets `project_id` and `doc_id`, so links on the New Document page are not rewritten. *(Phase 8 upgrades this exact function to render Confluence-Flavored Markdown macros, panels, complex HTML tables, and `confluence-xml` blocks.)*
6. **Later phases**: [Phase 8](../phase-8/spec.md) adds Confluence-Flavored Markdown (`markdown/cfm.rs`, `markdown/table.rs`), and Phase 8.5 draws `mermaid` blocks in the browser (`rendered.ts`, `mermaid.ts`).

---

## 8. Foundational Web UI (Maud + HTMX) & HTTP Surface

### 8.1 Frontend Build Pipeline (`pnpm` + `esbuild` + Dart `sass`) & Embedded Assets
- **Server-rendered HTML (`maud`)**: Pages and HTMX partial fragments are authored directly in Rust (`src/server/views/`) via `maud::html!` (`axum` feature, returning `Markup` directly as `IntoResponse`). Dynamic values are HTML-escaped automatically; sanitized GFM HTML from `markdown::render_html` is inserted explicitly via `maud::PreEscaped`. All HTML rendering stays server-side (not an SPA).
- **Package manager**: Use **`pnpm`** exclusively inside `frontend/` (do not use `npm` or commit `package-lock.json`).
- **Build scripts (`frontend/package.json`)**:
  - `pnpm build`: Runs `esbuild` (`--bundle --minify`) on `frontend/src/app.ts` (bundling `htmx.org` v2) and each `frontend/src/pages/*.ts` and Dart `sass` CLI (`--style=compressed --no-source-map`) on `frontend/styles/app.scss` and each `frontend/styles/pages/*.scss`, emitting deterministic `static/dist/app.js`, `static/dist/app.css`, and `static/dist/pages/*`. Every page loads `app.js` and `app.css`, plus only its own page files.
  - `pnpm dev`: Runs `esbuild --watch --sourcemap` and `sass --watch` in parallel (via `pnpm run --parallel "/^dev:/"`) for instant incremental rebuilds into `static/dist/`. Because `rust-embed` reads from disk automatically in debug builds, running `pnpm dev` alongside `cargo run` reflects TS/SCSS edits on browser refresh without recompiling Rust.
  - `pnpm typecheck`: Runs `tsc --noEmit` to validate TypeScript types (since `esbuild` strips types without type-checking).
- **Single-binary runtime**: Release builds bake `static/dist/*` directly into the Rust binary via `rust-embed` and serve them from `/static/*` with appropriate `Content-Type` and cache headers — **zero Node/pnpm runtime dependency and zero external CDN requests** on LAN.

### 8.2 Application State
```rust
#[derive(Clone)]
pub struct AppState {
    pub engine: Arc<KnowledgeEngine>,
}
```

### 8.3 Web UI Views & User Flows
`{project_id}` and `{subproject_id}` in URLs are UUIDs (sections 4.2 and 5.4). A project slug or folder path in their place returns `404`.

1. **Shared App Shell (`views/layout.rs`)**:
   - **Top Bar**: Sidebar toggle, app branding (`AI Knowledge`), health badge (showing total error/warning counts when non-zero), and a **"Rescan"** button (`POST /api/system/projects/refresh`).
   - **Breadcrumbs**: Shown above the page title, not in the top bar. They link to the project, then to every parent subproject by display name, and end with the current page (`Project / Subproject / ... / file.md / Edit`). The New Document page shows the subproject it was opened from.
   - **Request errors**: An error from a form is shown inside that form. Any other error (such as a failed **Delete** or **Rescan**) is shown as a toast (Phase 2 spec, section 4.5). An unreachable server shows "Could not reach the server."
   - **Project Health & Error Banner**: Automatically rendered whenever any project has `Error` or `Warning` diagnostics. Lists every issue with:
     - Project slug & severity badge (`Error` / `Warning`)
     - Exact **file/directory path** (`target_path`)
     - Exact **error message** (`message`)
     - Recovery buttons for the issue (Phase 2), and a `hint` for an unavailable database
     - **"Rescan"** trigger
   - **Left Sidebar**:
     - List of all discovered projects (broken projects shown with error badges; healthy projects expandable). Each healthy project shows one tree that mixes documents and recursively nested subprojects in the order from `_index.md` (section 3.5). Items can be dragged to reorder them within their folder.
     - **"+ New"** button that opens the New Project modal (`slug`, `name`, optional `default_confluence_profile`).
     - For the active project: a **"Settings"** link and an **"Add..."** menu with **"New Document"** and **"New Subproject"** (opens a modal).
2. **Dashboard (`GET /`)**:
   - Grid of discovered projects showing name, slug, health status, subproject count, and document count, plus an onboarding prompt to create a project when `<data_dir>` is empty.
3. **Project Overview (`GET /projects/{project_id}`)**:
   - Project name with an inline rename pencil trigger, project path, a **"Settings"** link, a **"+ New"** menu (New Document, New Subproject), and a single table of root documents and subprojects in the same order as the sidebar, also reorderable by dragging. Subproject pages (`GET /projects/{project_id}/subprojects/{subproject_id}`) have the same rename trigger and table, plus a **"+ New Document"** button that preselects the subproject.
4. **Project Settings (`GET /projects/{project_id}/settings`)**:
   - Form editing `<project>/config.yaml`: project `name`, optional `default_confluence_profile` (selecting from profiles defined in root `config.yaml` or clearing it), and display-name overrides for discovered/configured subprojects.
   - Submits via HTMX (`PUT /api/projects/{project_id}/config`) and writes `<project>/config.yaml` atomically.
5. **Document Local Live View (`GET /projects/{project_id}/doc/{id}`)**:
   - Title (with an inline rename pencil trigger that changes the title and the filename together), filename, tag badges, last-updated timestamp.
   - Action controls: **"Edit"** (links to `/projects/{project_id}/doc/{id}/edit`), **"Move"** (opens a **Move File** modal popup with a Project selector at the top, a navigable file-picker directory list with clickable breadcrumbs and subdirectory drill-down below, a live destination preview, and **Move File** / **Cancel** footer actions supporting both same-project moves preserving `id` and cross-project add-then-delete moves), and **"Delete"** (with confirmation).
   - **Script Warning Banner** (when `RenderedMarkdown.warnings` is non-empty): Prominent warning above the document body alerting the user that the Markdown contains script/unsafe markup (`<script>`, inline event handlers, or `javascript:` links) that has been escaped/neutralized and not executed.
   - Main body: standard GFM rendered HTML with local links rewritten (section 7).
> **Replaced in Phase 3**: the editor is a CodeMirror editor that saves to a draft, and **Save to Live** writes the file. The three view modes stay. See [Phase 3, sections 6, 7 and 9](../phase-3/spec.md).

6. **Basic Direct Live Markdown Editor (`GET /projects/{project_id}/doc/{id}/edit`)**:
   - **3-mode editor view switcher** (toolbar segmented control, handled client-side in `frontend/src/pages/editor.ts` + `styles/pages/editor.scss` and saved in `localStorage`):
     - **Code Only**: Full-width Markdown `<textarea name="content">` (hides `#preview-pane` and pauses live preview requests while hidden).
     - **Side by Side** *(default on desktop)*: Split-pane layout with Markdown `<textarea name="content">` on the left and live `#preview-pane` on the right (`hx-post="/api/preview?project_id=...&doc_id=..."`, `hx-trigger="input changed delay:300ms, refresh-preview"`). `editor.ts` sends the custom `refresh-preview` event on page load and when a mode with a visible preview is selected.
     - **Preview**: Full-width `#preview-pane` (triggers an immediate `POST /api/preview` refresh when switching into **Preview** or **Side by Side** so the rendered output—including any Script Warning Banner—is always current).
   - **"Save"** (`PUT /api/projects/{project_id}/documents/{id}`): writes directly to live `.md` on disk, updates `knowledge.db`, and redirects (`HX-Redirect`) back to Local Live View.
   - **"Cancel"**: returns to Local Live View without modifying disk.
   - *(No draft auto-save or image upload in Phase 1; upgraded to Draft / Editor Mode in Phase 3.)*
7. **New Document Page (`GET /projects/{project_id}/new`)**:
   - Optional `?subproject=<id>` pre-selection, target subproject dropdown (root or any subproject), filename input (`.md` suffix appended automatically if omitted), the same 3-mode Markdown editor (**Code Only** / **Side by Side** / **Preview**) with HTMX live preview (`POST /api/preview`), and **"Create Document"** (`POST /api/projects/{project_id}/documents`).

### 8.4 HTTP Route Table

> **Changed in Phase 3**: updating, renaming, moving and deleting a document need `expected_hash`, their responses add `commit_hash`, and `POST /api/preview` accepts `draft_id`. The new pages and routes for history, drafts and attachments are listed in [Phase 3, section 11](../phase-3/spec.md).

#### Public & Static Routes
| Method & Path | Purpose | Response |
| --- | --- | --- |
| `GET /health` | Liveness & server metadata | `200 OK` JSON `{ "status": "ok", "version": "<crate_version>", "data_dir": "<abs_path>" }` |
| `GET /static/{*path}` | Embedded compiled assets from `static/dist/` (`app.js`, `app.css`, `pages/*`) | `200 OK` asset bytes (`404` if missing) |

#### Server-Rendered HTML Pages (`maud`)
| Method & Path | Purpose |
| --- | --- |
| `GET /` | Dashboard & discovered projects overview |
| `GET /projects/{project_id}` | Project overview (or diagnostic detail view if project is in `Error` state) |
| `GET /projects/{project_id}/subprojects/{subproject_id}` | Subproject overview |
| `GET /projects/{project_id}/settings` | Project `config.yaml` editor |
| `GET /projects/{project_id}/new` | Create new live `.md` document (supports `?subproject=<id>`) |
| `GET /projects/{project_id}/doc/{id}` | Document Local Live View (GFM rendered) |
| `GET /projects/{project_id}/doc/{id}/edit` | Direct Live Markdown Editor + HTMX live preview |

#### API & HTMX Endpoints (`/api/*`)
*(Note: Phase 5 will wrap `/api/*` with Cookie + browser Ed25519 request-signing middleware. Endpoints check the `HX-Request: true` header to return HTMX-friendly fragments/`HX-Redirect`/`HX-Refresh` responses for the Web UI while returning clean JSON for direct API callers.)*

| Method & Path | Purpose | Response |
| --- | --- | --- |
| `GET /api/system/projects` | List all discovered projects, subprojects, doc counts, and health issues | `200 OK` JSON `{ "projects": [ { "id", "slug", "name", "health", "document_count", "subprojects": [...], "order": [...], "issues": [...] } ] }` |
| `POST /api/system/projects/refresh` | Re-scan `<data_dir>` and reconcile healthy projects | JSON discovery payload (or `HX-Refresh: true` when triggered by HTMX) |
| `POST /api/preview` | Render raw Markdown (`content`) using the shared standard GFM renderer (optional `?project_id=<id>&doc_id=<id>` rewrites local links as if the text were in that document) | `200 OK` HTML fragment (`text/html`) |
| `POST /api/projects` | Create new project (`slug`, `name`, optional `default_confluence_profile`) | `201 Created` JSON or `HX-Redirect: /projects/{project_id}` |
| `PUT /api/projects/{project_id}/config` | Validate & atomically write `<project>/config.yaml` | `200 OK` JSON or `HX-Redirect: /projects/{project_id}/settings` |
| `POST /api/projects/{project_id}/subprojects` | Create subproject folder + optional display name in `config.yaml` | `201 Created` JSON or `HX-Redirect: /projects/{project_id}` |
| `POST /api/projects/{project_id}/rename` | Change the project display name (`name`) | `200 OK` JSON or `HX-Redirect: /projects/{project_id}` |
| `POST /api/projects/{project_id}/subprojects/rename` | Change a subproject display name (`subproject_id`, `name`) | `200 OK` JSON or `HX-Redirect: /projects/{project_id}/subprojects/{subproject_id}` |
| `PUT /api/projects/{project_id}/order` | Save the order of one folder in `_index.md` (`parent` subproject ID or empty for the root, `paths`) | `200 OK` JSON `{ "paths": [...] }` |
| `GET /api/projects/{project_id}/documents` | List live documents (optional `?subproject=<id>&recursive=true\|false`; `recursive` defaults to `true`) | `200 OK` JSON `{ "documents": [...] }` |
| `POST /api/projects/{project_id}/documents` | Create new live `.md` document (`content`, plus `rel_path` or `subproject_id` + `filename`) | `201 Created` JSON or `HX-Redirect: /projects/{project_id}/doc/{id}` |
| `GET /api/projects/{project_id}/documents/{id}` | Read live `.md` document content & metadata | `200 OK` JSON `{ "id", "subproject_id", "rel_path", "title", "tags", "content", "hash", "created_at", "updated_at" }` |
| `PUT /api/projects/{project_id}/documents/{id}` | Update live `.md` document directly (`content`) | `200 OK` JSON or `HX-Redirect: /projects/{project_id}/doc/{id}` |
| `POST /api/projects/{project_id}/documents/{id}/rename` | Change the document title (`name`) and rename the file to match | `200 OK` JSON or `HX-Redirect: /projects/{project_id}/doc/{id}` |
| `POST /api/projects/{project_id}/documents/{id}/move` | Move/rename live `.md` document (accepts `new_rel_path` or `subproject_id` + `filename`, plus optional `target_project_id` for cross-project add-then-delete moves) | `200 OK` JSON or `HX-Redirect: /projects/{target_project_id}/doc/{id}` (preserves `id` within the same project; assigns a new `id` across projects) |
| `DELETE /api/projects/{project_id}/documents/{id}` | Delete live `.md` document from disk & DB | `200 OK` JSON or `HX-Redirect: /projects/{project_id}` |
| `POST /api/projects/{project_id}/recover` | Run a recovery action (Phase 2) | `200 OK` JSON, `HX-Refresh: true` or `HX-Redirect` |
| `DELETE /api/projects/{project_id}` | Move the project to the trash (Phase 2) | `200 OK` JSON `{ "trash_path" }` or `HX-Redirect: /` |
| `DELETE /api/projects/{project_id}/subprojects/{subproject_id}` | Move the subproject to the trash (Phase 2) | `200 OK` JSON `{ "trash_path" }` or `HX-Redirect` |

---

## 9. Error Taxonomy

`EngineError` defines machine-readable error codes shared across the core library, CLI, JSON API, and Web UI error alerts:

| Variant | Code | HTTP Status | When Returned |
| --- | --- | --- | --- |
| `InvalidPath` / `InvalidConfig` / `InvalidFrontmatter` | `INVALID_INPUT` | `400` | Path traversal, reserved `_assets`/hidden path, non-`.md` doc path, invalid YAML/name, frontmatter field that cannot be edited |
| `UnsupportedContentType` | `UNSUPPORTED_MEDIA_TYPE` | `415` | Request body is not `application/json` or `application/x-www-form-urlencoded` |
| `ProjectNotFound` / `SubprojectNotFound` / `DocumentNotFound` | `NOT_FOUND` | `404` | Unknown project ID, subproject ID, or document ID/path |
| `ProjectUnhealthy` | `PROJECT_UNHEALTHY` | `503` | Operation attempted on a project in `Error` health state |
| `AlreadyExists` | `ALREADY_EXISTS` | `409` | Creating a project, subproject, or document at an existing path |
| `UnsupportedSchemaVersion` / `DatabaseCorruption` | `STORAGE_CORRUPTION` | `500` | Corrupted `knowledge.db` or unsupported DB schema version |
| `DatabaseUnavailable` | `STORAGE_UNAVAILABLE` | `503` | `knowledge.db` or `global.db` is locked or cannot be opened, `knowledge.db` is read-only, or `global.db` is read-only and has to be changed (CLI exit code 6) |
| `RollbackFailed` | `ROLLBACK_FAILED` | `500` | A failed rebuild could not move the old database back (Phase 2, CLI exit code 6) |
| `Io` / `Database` | `INTERNAL_ERROR` | `500` | Unexpected filesystem or SQLite failure |

*(Phase 3 adds `StaleVersion`, `WriteInProgress`, `DraftExists`, `CommitNotFound`, `DraftNotFound`, `AttachmentNotFound`, `AttachmentTooLarge`, and `BlobIntegrityError`. Their codes and statuses are in [Phase 3, section 11.3](../phase-3/spec.md).)*

---

## 10. Verification & Acceptance Criteria

Phase 1 is complete when all criteria below are verified end-to-end:

1. **Bootstrap & Config**:
   - Running `ai_knowledge init` or `ai_knowledge serve` on an empty `<data_dir>` creates a valid default root `config.yaml` via atomic write-and-rename.
   - Invalid root `config.yaml` aborts startup with a clear error naming the file path and validation/parse failure.
   - Optional `auth`, `embeddings`, and `confluence` blocks in root `config.yaml` (and optional `embeddings` in per-project `config.yaml`) round-trip cleanly without data loss.
2. **Project/Subproject Discovery & Manual-Recovery Diagnostics**:
   - Valid projects load with nested subprojects synced into `subprojects`; `_assets/` and hidden folders (`.git`, `.jj`) are never treated as subprojects.
   - Missing `<project>/config.yaml`, invalid `<project>/config.yaml`, unknown `default_confluence_profile`, missing configured subproject folder, corrupted `knowledge.db`, and unavailable `knowledge.db` each surface their exact `HealthIssueCode`, **affected file/directory path**, and **exact error message** in `ai_knowledge status`, `GET /api/system/projects`, and the Web UI Project Health banner.
   - A corrupted/unreadable `knowledge.db` (or fatal project config error) locks **only that affected project** from loading (`503 PROJECT_UNHEALTHY`); the server starts normally and all other healthy projects remain fully accessible and editable.
   - A corrupted/unreadable `global.db` stops the application with exit code 6 and an error that names the file.
   - Fixing a broken file/folder/DB manually on disk and clicking **Rescan** (or calling `POST /api/system/projects/refresh`) clears the diagnostic and loads the project cleanly.
3. **SQLite Initialization & Reconciliation**:
   - `<project>/knowledge.db` opens in WAL mode with `schema_version = 2` containing only `project_parameters`, `subprojects`, and `documents`.
   - Offline `.md` additions, edits, deletions, and content-identical renames on disk are reconciled into `documents` on startup and manual rescan, preserving `documents.id` across renames.
   - Rebuilding a deleted `knowledge.db` keeps each document `id` found as an unused UUID in frontmatter, assigns new IDs to other documents, and does not modify any `.md` file.
   - A version 1 database is migrated on open: subprojects get UUIDs, nesting is kept, and documents keep their IDs and subprojects.
4. **Live Document CRUD & Frontmatter**:
   - Creating, reading, updating, moving/renaming (within a project or across projects), and deleting live `.md` files via both the Web UI and `/api/*` keeps disk and `knowledge.db` strictly consistent.
   - Frontmatter `title` and `tags` parse correctly with filename stem fallback; an update leaves every frontmatter line (unknown keys, comments, formatting) as sent; frontmatter edited outside the app is synced to `documents`; renaming a document changes its title and filename together, keeping the exact title in frontmatter when the filename cannot hold it; moving/renaming within a project preserves `documents.id`, while cross-project moves add the copy in the destination project first (leaving the source untouched on conflict/error) and delete the original.
5. **IDs, Navigation & Ordering**:
   - Project, subproject, and document URLs use UUIDs. Renaming a project or subproject, including one with a non-ASCII folder name, reloads the same URL with the new name.
   - A recursive document listing returns only documents in the requested subproject and its nested subprojects (`a_b` does not match `a-b`).
   - Breadcrumbs on subproject, document, edit, and new-document pages show the project and every parent subproject by display name.
   - Dragging items saves their order in `_index.md` and keeps other content in that file.
   - Failed actions outside a form, such as **Delete** and **Rescan**, show a visible error on the page.
6. **Foundational Web UI, TS/SCSS Build & Standard GFM Rendering**:
   - Running `pnpm typecheck` and `pnpm build` in `frontend/` cleanly produces minified `static/dist/app.js` (bundling `htmx.org` v2 + TS via `esbuild`) and `static/dist/app.css` (compiled from SCSS via Dart `sass` CLI), plus the per-page files in `static/dist/pages/`, and `pnpm dev` watches and rebuilds incrementally.
   - Opening `http://<host>:<port>/` in a browser renders the Maud + HTMX Web UI with embedded `/static/app.js` and `/static/app.css`, zero runtime Node dependency, and zero external CDN requests.
   - Users can create projects and nested subprojects, edit `<project>/config.yaml`, browse the sidebar tree, view standard GFM-rendered documents in Local Live View, and edit/create live `.md` files switching cleanly between **Code Only**, **Side by Side**, and **Preview** modes with HTMX live preview (`POST /api/preview`).
   - Comment syntax (e.g., `<!-- comment -->`) is HTML-escaped and rendered visibly in both Local Live View and editor preview (never hidden); active script content outside code blocks (`<script>`, inline event handlers like `onerror=`, or `javascript:` links) is neutralized/escaped **and** displays a visible Script Warning Banner in both Local Live View and `POST /api/preview` (without false positives inside fenced/inline code blocks).
7. **Server Lifecycle**:
   - `ai_knowledge serve` binds `host:port`, responds to `GET /health` and Web UI / `/api/*` routes, and shuts down cleanly on `SIGINT`/`SIGTERM`.
