# AI Knowledge — Project Design Notes

## 1. Vision & Goals

A local-first knowledge and document management application built in **Rust** for both **humans** and **AI agents** to store, search, review, and update project documentation.

- **Single local-network server instance**: Runs as one Rust binary on a single HTTP address (e.g., `http://<LAN>:8787`) serving both:
  - **Web UI (`/`, `/api/*`)** for human browsing, editing, reviewing history, and managing Confluence sync from any device on the local network.
  - **MCP Server (`/mcp`, Streamable HTTP)** so multiple AI agents/clients can connect concurrently to the same running server.
- **Human-friendly & VCS-friendly files**: Documents live as multiple Confluence-Flavored Markdown (`.md`) files on disk, backed by a per-project SQLite database for indexing, search, metadata, sync state, and version history.
- **Direct agent editing with full auditability**: AI agents can create and update documents directly; every change is tracked with version history, diffs, author attribution, and easy revert.
- **Hybrid search from day one**: Combines full-text keyword search and semantic vector search.
- **Confluence bi-directional sync**: Supports pulling pages from Confluence, keeping format fidelity locally, and publishing updates directly back to Confluence.

---

## 2. Project Hierarchy & Storage Model

### 2.1 Single Data Directory Layout
All configuration and project knowledge live inside a **single root directory** (configurable via CLI flag or env var, e.g., `AI_KNOWLEDGE_DIR`):

```text
<data_dir>/
├── config.yaml                 # Global config only: server, Ollama, Confluence auth profiles
├── big-project/
│   ├── config.yaml             # Project marker + durable project/subproject & Confluence config
│   ├── knowledge.db            # Local-only SQLite DB for big-project + all subprojects (never committed)
│   ├── _assets/                # Project images & attachments (referenced via relative Markdown links)
│   │   └── architecture/
│   │       └── flow.png
│   ├── architecture.md
│   ├── onboarding.md
│   ├── billing-service/        # Subproject / child knowledge directory
│   │   ├── overview.md
│   │   └── invoicing.md
│   └── auth-service/           # Subproject / child knowledge directory
│       └── tokens.md
└── side-project/
    ├── config.yaml             # Project marker + project config
    ├── knowledge.db            # Local-only SQLite DB
    └── notes.md
```

**Key properties:**
- **Global `config.yaml`** at the root holds only global app settings (server, Ollama embeddings, Confluence auth profiles)—no duplicate project registry to maintain.
- **Per-project `<project>/config.yaml`** serves as both the **project marker file** and durable project configuration (managed primarily via the Web UI using atomic write-and-rename, and synced into SQLite).
- **One local-only SQLite DB per top-level project** (`<project>/knowledge.db`): Holds search indexes (FTS5 + vectors), version history, and Confluence sync cache. Never committed if VCS (`git`/`jj`) is enabled in the future—it can always be rebuilt from `<project>/config.yaml` and the `.md` files.
- **No plain subfolders — every subdirectory is a subproject**: Any subdirectory inside `<project>/` (except the reserved `_assets/` directory) is automatically treated as a **subproject** (supporting nested subprojects as well). Documents live directly under `<project>/*.md` (root project) or `<project>/<subproject>/*.md`.
- **Subprojects share the parent project's SQLite DB**: All subproject directories inside `<project>/` are indexed into the parent `<project>/knowledge.db` and tracked in the `subprojects` table.

### 2.2 Project Discovery & Error Reporting
On startup and on filesystem changes, the server scans immediate subdirectories of `<data_dir>/`:
- A directory containing a valid `config.yaml` is loaded as a project (automatically creating/opening `<project>/knowledge.db` and syncing all non-`_assets` subdirectories into the `subprojects` table).
- Any invalid state is surfaced directly as an **error/warning in the Web UI** with clear diagnostics and recovery actions:
  - Directory missing `config.yaml` (e.g., empty or uninitialized folder) -> quick action to initialize `config.yaml`
  - Invalid/unparseable `config.yaml` or unknown Confluence profile reference -> show exact validation error
  - Configured subproject path missing on disk -> flag broken subproject
  - Corrupted/unreadable `knowledge.db` -> quick action to rebuild index DB

### 2.3 Config Examples

**Root `<data_dir>/config.yaml` (global settings only):**
```yaml
server:
  host: 0.0.0.0               # Accessible on local network (LAN); serves both Web UI and /mcp
  port: 8787
  mcp_path: /mcp

auth:
  kdf: argon2id
  kdf_salt_b64: "<random-salt>"
  kdf_params: { m_cost_kib: 65536, t_cost: 3, p_cost: 1 }
  vault_key_enc: "enc:v1:<nonce>:<ciphertext>" # Master Vault Key wrapped by password-derived KEK

embeddings:
  provider: ollama
  base_url: http://127.0.0.1:11434
  model: embeddinggemma:300m

confluence:
  poll_interval_minutes: 30
  profiles:
    work:
      base_url: https://borobudur.atlassian.net/wiki
      email_enc: "enc:v1:<nonce>:<ciphertext>"
      api_token_enc: "enc:v1:<nonce>:<ciphertext>"
```

**Per-project `<data_dir>/big-project/config.yaml`:**
```yaml
name: Big Project
default_confluence_profile: work

# Optional per-project embedding override (if omitted, falls back to root config.yaml)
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

**Why a single parent SQLite DB for big projects:**
- Enables unified hybrid search across the parent project and all subprojects, while still supporting scoped filtering by subproject/namespace.
- Simplifies cross-document links, unified changelog/version history, and shared Confluence space/tree sync metadata.
- Avoids managing dozens of separate SQLite files and connections for a single large project.

---

## 3. Document Format & Confluence Bi-Directional Sync

### 3.1 The Core Challenge: Format Fidelity
Confluence stores pages in **Confluence Storage Format** (an XHTML dialect with custom tags like `<ac:structured-macro>`, `<ri:attachment>`, info/note panels, expand blocks, Jira macros, tables with merged cells, etc.). Standard Markdown cannot natively express all Confluence constructs, so naive `XHTML -> Markdown -> XHTML` conversion causes lossy diffs and broken layouts on publish.

### 3.2 Chosen Format: Confluence-Flavored Markdown (CFM)
All documents are stored as `.md` files using **Confluence-Flavored Markdown**—standard GFM + YAML frontmatter + structured extensions + lossless XML/HTML fallbacks:

1. **YAML Frontmatter (durable metadata)**:
   - Stores `title`, `tags`, and (for Confluence-linked pages) `confluence_url`, `confluence_page_id`, `confluence_profile`, `space_key`.
2. **Standard GFM (1:1 lossless mapping)**:
   - Headings, paragraphs, emphasis, bullet/numbered lists, task lists (`- [x]` <-> `<ac:task-list>`), fenced code blocks (mapped to Confluence `code` macro with language/title), links, simple tables, and images/attachments.
3. **Structured Directives for Common Confluence Macros**:
   - Panels (`info`, `note`, `warning`, `tip`, `success`): `:::info[Title] ... :::`
   - Expand/collapse blocks: `:::expand[Title] ... :::`
   - Inline macros: status badges (`:status[APPROVED]{color=green}`), Jira issues (`:jira[KEY-123]`), table of contents (`::toc`).
   - Rendered with Confluence-like styling in the Web UI preview so local preview closely matches Confluence.
4. **Lossless Escape Hatch for Complex / Unknown Confluence Markup**:
   - Complex tables (merged cells, cell shading) are preserved as raw HTML `<table>...</table>` blocks inside the `.md` file.
   - Unsupported/third-party macros (draw.io, multi-column layouts, custom `<ac:structured-macro>`) are preserved verbatim in fenced ` ```confluence-xml ` blocks and emitted untouched when publishing back to Confluence.
5. **No Hidden Comments (All Comment Text Renders Visibly)**:
   - There is no concept of hidden/invisible "code comments" in CFM documents (e.g., HTML `<!-- ... -->` comments are not treated as invisible comments).
   - Any comment syntax written in `.md` files is kept as visible document content—HTML-escaped and rendered visibly in the Web UI preview, included in search indexing, and never silently stripped or hidden.

### 3.3 Confluence Cloud Sync, Drift & Publish Workflow
Targets **Confluence Cloud** (`*.atlassian.net`, e.g., `https://borobudur.atlassian.net`) via **Confluence Cloud REST API v2** (`/wiki/api/v2/pages/{id}`, Basic Auth using the encrypted email and API token stored in `config.yaml`).

- **Manual Single-Page Import / Linking (by URL)**:
  - No automatic space/tree crawling. The user pastes a Confluence page URL in the Web UI, picks the target project/subproject and filename (or links an existing `.md`).
  - The app extracts the page ID, fetches **that single page only**, converts XHTML -> CFM (`.md`), writes durable link metadata (`confluence_url`, `confluence_page_id`, `confluence_profile`, `space_key`) to YAML frontmatter, and stores the **encrypted** baseline snapshot in SQLite.
- **Periodic & Manual Drift Polling (Strictly Non-Destructive & Encrypted at Rest)**:
  - While the vault is unlocked, a background poller checks linked Confluence pages every **30 minutes** (configurable in root `config.yaml`) or whenever the user triggers a manual check in the Web UI.
  - Fetches both the **Confluence Live** page (`?body-format=storage`) and, if present, the **Confluence Draft** version (`?get-draft=true&body-format=storage`).
  - **Never overwrites the local `.md` file automatically**—even if local has zero edits.
  - Encrypts both the latest fetched Live snapshot (`latest_remote_xhtml_enc`, `latest_remote_cfm_enc`) and Draft snapshot (`latest_remote_draft_xhtml_enc`, `latest_remote_draft_cfm_enc`) with the Master Vault Key before writing to SQLite alongside the encrypted synced baseline (`base_remote_xhtml_enc`, `base_remote_cfm_enc`).
  - Any mismatch between remote and baseline raises a **drift alert** in both the Web UI and MCP metadata. All Confluence drift checks, diffs, merges, and publishes always operate against **Local Live** (`.md` on disk)—never unpublished local drafts. Because the remote cache is encrypted on disk, no external process or agent reading `knowledge.db` directly can inspect remote Confluence changes.
- **Unblocked Local Editing During Drift**:
  - Users and AI agents can continue reading and editing the local `.md` file normally while drift is active (`update_document` never clears or modifies drift state).
- **Hard-Guardrail Merge Flow (Manual or Single-Agent Token)**:
  - **No automatic agent merges**: By default, MCP tools only warn the agent that Confluence has drifted (`confluence_drift: true`, remote version info) so the agent informs the user—they **do not** decrypt or expose the remote Confluence content.
  - **Manual merge (Web UI)**: Authenticated user inspects the decrypted 3-way diff (`base` / `local_live` / `latest_remote`), edits or accepts remote into Local Live manually, and clicks **"Mark Drift Resolved"**.
  - **User-triggered agent merge (Scoped, Single-Agent, Encrypted, Revocable Merge Token)**:
    1. Authenticated user clicks **"Generate Merge Token"** (with optional 1-click **"Copy Merge Prompt"**) on a drifted document in the Web UI.
    2. The token is scoped to `(project, document_id, target_remote_version)`, has a short TTL (e.g., 30 min), is stored encrypted & MAC-authenticated under the Master Vault Key (so it cannot be read or forged via direct SQLite access), and can be **revoked at any time** by the user in the Web UI.
    3. **Single-agent lock**: On first use (or pre-bound to an active MCP session), the token locks to that specific MCP client session (`Mcp-Session-Id` + agent identity). Any other agent/session trying to use the token is rejected.
    4. Using the token, the bound agent calls `get_confluence_drift` (server verifies the token and decrypts the 3-way `base` / `local_live` / `latest_remote` CFM + diff in memory), applies the merge via `update_document(target: "live")`, and calls `resolve_confluence_drift` with the same token to mark drift resolved.
    5. `resolve_confluence_drift` verifies the token is active, not revoked/expired, bound to the calling session, and that `target_remote_version` still matches `latest_remote_version` (guarding against mid-merge remote changes). On success, it advances the synced baseline, clears the drift alert, logs a `drift_resolved` audit entry, and marks the token `used`.
- **Publishing to Confluence (Draft & Live — Human-Triggered Only)**:
  - **Blocked while drifted**: Publishing is strictly blocked until drift is resolved (and performs a live pre-flight version check right before pushing to prevent clobbering concurrent remote edits).
  - **Publish as Draft (`status: "draft"`)**: Pushes converted Confluence Storage XHTML (plus any new/modified referenced local attachments) as an unpublished draft (supports both updating an existing page's draft and creating a new draft page under a pasted parent URL).
  - **Publish Live (`status: "current"`)**: Publishes live to Confluence (including attachments), increments the remote version, advances the local encrypted synced baseline in SQLite, and records a publish entry in history.

### 3.4 Attachments & Images
- **Active Working-Tree Storage (`_assets/`)**: `<project>/_assets/<doc-slug>/<short-id>-<filename>` stores **only active assets** referenced by current **Local Live** documents and **Local Drafts** (linked via relative Markdown: `![Architecture](./_assets/architecture/a1b2-flow.png)` or `[Spec PDF](./_assets/spec/c3d4-spec.pdf)`). Using a short ID prefix prevents filename collisions with existing live images and eliminates link rewriting when promoting drafts.
- **Draft -> Live / Discard Attachment Lifecycle**:
  - **During Edit Mode (Draft)**: Uploaded/pasted assets are written to `_assets/` and inserted into `attachments` with `draft_id = <draft_id>` (not yet added to `blobs` or Merkle DAG `trees`, and excluded from default MCP attachment tools).
  - **On "Save to Live" (Atomic Promotion)**:
    1. After passing the `base_blob_hash` stale check, parse referenced `_assets/` links in the saved Markdown.
    2. **Kept draft assets**: Write binary snapshot into `blobs` (`content_type = 'binary'`, `storage_kind = 'snapshot'`, `compression = 'none'` for PNG/JPEG/WebP/ZIP/PDF) and promote in `attachments` (`document_id = <doc_id>`, `draft_id = NULL`).
    3. **Abandoned draft assets** (removed from Markdown before saving): Delete from `attachments` and delete from `_assets/` on disk (never enters `blobs`).
    4. **Removed previously-live assets** (no longer referenced by any live doc): Delete from `attachments` and remove from `_assets/` on disk (old bytes stay in `blobs` for revert).
    5. Write `.md` to disk and create **one atomic Merkle DAG commit** covering both the `.md` and `_assets/` tree changes, delete `document_drafts`, and re-index FTS5 + Ollama embeddings.
  - **On "Discard Draft"**: Delete all `attachments` with `draft_id = <draft_id>`, remove those files from `_assets/`, and delete `document_drafts` (existing live assets with `draft_id IS NULL` stay untouched).
- **History & Revert via `blobs`**: Viewing a historical commit resolves old images directly from `blobs` (even if no longer in `_assets/`), and **reverting a commit or document automatically recreates the restored image/file in `_assets/` from `blobs`**.
- **Web UI Integration**: Drag-and-drop or clipboard paste (`Cmd/Ctrl+V`) images directly into **Edit Mode** (uploads via `multipart/form-data` and inserts Markdown at cursor), plus an **Attachments drawer** per document to upload, preview, copy Markdown link, or delete files.
- **Confluence Bi-Directional Attachment Sync (Live & Draft)**:
  - **Import / Poll**: Fetches attachments for both **Confluence Live** and **Confluence Draft** (`GET /wiki/api/v2/pages/{id}/attachments`) and maps `<ac:image><ri:attachment ri:filename="..."/></ac:image>` <-> `![...](./_assets/...)` and `<ac:link><ri:attachment .../></ac:link>` <-> `[...](./_assets/...)`.
  - **Confluence Mode Previews (Encrypted at Rest)**: Unmerged Confluence Live/Draft attachments are cached **AEAD-encrypted** in `confluence_attachments` (never written plaintext to `_assets/` until imported/merged into Local Live) and decrypted on the fly when viewing **Confluence Mode (Live / Draft)** in the browser.
  - **Publish (Draft or Live)**: Uploads new or hash-changed local attachments referenced by the page via Confluence Cloud's attachment API (`POST /wiki/rest/api/content/{id}/child/attachment`) and emits `<ac:image>` / `<ri:attachment>` tags in Storage XHTML.
- **MCP Agent Access**: Agents can list live attachments, inspect live images (returned as MCP image content so vision-capable agents can read diagrams/screenshots), and add attachments/images to a document.

---

## 4. Authentication, Request Signing & Encryption

### 4.1 Single-User Password Login (Persistent Until Logout)
- **First-run setup**: When accessing the Web UI before a password is configured, the user is prompted to set a master password.
- **Login screen**: Single-user **password-only** login screen (no username field) with brute-force rate limiting / exponential backoff.
- **No re-prompts until explicit Logout**: Once logged in, the browser stays authenticated across tab closes/reopens—even for sensitive actions like generating merge tokens or publishing to Confluence—until the user explicitly clicks **Logout** (or the server process restarts and needs a one-time login to unlock the in-memory vault).
- **Logout / Lock**: Clicking **Logout** destroys the browser session, revokes that browser's registered signing public key, wipes the browser's encrypted signing key from `IndexedDB` and RAM, and clears the session cookie. An explicit **"Lock Vault"** action can also zeroize the server's in-memory Master Vault Key and invalidate all active browser sessions.

### 4.2 Browser-Held Ed25519 Request Signing (Proof-of-Possession & Anti-`curl`)
To ensure Web UI API calls—especially sensitive actions (**generating merge tokens**, **publishing to Confluence**, **updating Confluence credentials**)—can only originate from an authenticated human browser and never from an AI agent running `curl` or a stolen cookie alone, the Web UI uses **Split-Key Browser Ed25519 Signing** on **every `/api/*` request** (both reads and writes):

1. **Enrollment on Login (2-of-2 Split-Key Storage)**:
   - On login, the browser generates an **Ed25519 keypair** (`private_key`, `public_key`) using a pure-JS crypto library (`@noble/curves` + `@noble/ciphers` + `@noble/hashes`, which works identically over plain HTTP on LAN IPs without needing WebCrypto/TLS).
   - The server creates a persistent session (`HttpOnly; SameSite=Strict` cookie), binds `public_key` + `key_id` to that session, and returns a random per-session `wrap_key` (stored encrypted on the server).
   - The browser encrypts `private_key` with `wrap_key` (`XChaCha20-Poly1305`) and persists **only the encrypted blob** in `IndexedDB`. `private_key` is kept decrypted **in JavaScript RAM only**.
2. **Silent Auto-Unlock on Tab Reopen (`GET /api/auth/session-key`)**:
   - `GET /api/auth/session-key` is the **sole cookie-only bootstrap endpoint** (since JS RAM is empty after a tab close/reopen, it cannot be signed yet).
   - It enforces the `HttpOnly; SameSite=Strict` session cookie + `Sec-Fetch-Site: same-origin` and responds with `Cache-Control: no-store`, returning **only `wrap_key`** (never docs, merge tokens, Confluence data, or `private_key`).
   - The browser silently decrypts `private_key` from `IndexedDB` back into JS RAM—**zero password prompt**.
   - Even if someone obtained both the cookie and `wrap_key`, `wrap_key` is useless without the encrypted `private_key` blob stored in the browser's `IndexedDB` (and vice versa: `IndexedDB` alone is unreadable without `wrap_key`).
3. **Proof-of-Possession Signature on Every `/api/*` Request (1-RTT, No Extra Challenge Call)**:
   - Every `/api/*` request (reads and writes) attaches 4 headers:
     - `X-Key-Id`: this browser's registered key ID
     - `X-Timestamp`: Unix timestamp in ms (server rejects if outside a **±30s** skew window)
     - `X-Nonce`: fresh random 128-bit value per request (server caches seen nonces in memory for **60s** and rejects duplicates)
     - `X-Signature`: `Ed25519.sign(private_key, "<METHOD>|<PATH+QUERY>|<TIMESTAMP>|<NONCE>|<SHA256(BODY)>")`
   - The Rust server (`ed25519-dalek`) validates the active session cookie, checks `Origin` / `Sec-Fetch-Site` headers, enforces the ±30s timestamp window and 60s nonce dedup cache, and verifies the Ed25519 signature against that session's registered `public_key`.
4. **Why Forged `curl`, Replays & Stolen Cookies Fail**:
   - **Forged `curl`**: Without `private_key`, any agent/script request fails Ed25519 verification (`403`).
   - **Stolen cookie alone**: Even with a captured `HttpOnly` cookie, an attacker cannot call any `/api/*` endpoint (not even `GET` reads) without `private_key` from the browser's `IndexedDB`.
   - **Replay / tampering**: Changing any part of the method, path, query, body, or timestamp invalidates the signature; replaying within 30s hits the nonce dedup cache, and after 30s fails the timestamp window.
   - **Route isolation**: `/mcp` never exposes login, vault unlock, `/api/auth/session-key`, merge-token minting, or Confluence publish endpoints.

### 4.3 Envelope Encryption Architecture
- **Key derivation**: Master password -> **Argon2id** (with random salt stored in root `config.yaml`) -> 256-bit **Key Encryption Key (KEK)**.
- **Master Vault Key (DEK)**: Randomly generated 256-bit symmetric key encrypted with the KEK (`XChaCha20-Poly1305` or `AES-256-GCM`) and stored as `auth.vault_key_enc` in root `config.yaml`.
  - Changing the login password only re-wraps the single Master Vault Key—no need to re-encrypt cached snapshots or credentials across projects.
  - The decrypted Master Vault Key lives **in memory only** (`zeroize` on lock/shutdown) and is never persisted in plaintext.

### 4.4 Encrypted Data at Rest
All sensitive artifacts use AEAD (`XChaCha20-Poly1305` / `AES-256-GCM`) with unique random nonces and Additional Authenticated Data (AAD) binding each ciphertext to its record context:

1. **Confluence credentials in `config.yaml`**: `email_enc` and `api_token_enc` per Confluence profile (entered/updated in the Web UI settings—no plaintext secrets or env vars needed).
2. **Cached Confluence page snapshots in `knowledge.db`**: `base_remote_xhtml_enc`, `base_remote_cfm_enc`, `latest_remote_xhtml_enc`, and `latest_remote_cfm_enc` (AAD bound to `document_id` + `remote_version`). Even if an agent or local process opens `knowledge.db` directly, cached remote changes are unreadable.
3. **Merge tokens in `knowledge.db`**: Looked up via `token_mac = HMAC-SHA256(vault_key, raw_token)` with token metadata/scope/session binding encrypted in `payload_enc` (AAD bound to `document_id` + `target_remote_version`). Prevents both reading active tokens from disk **and** forging/tampering with a `merge_tokens` row directly in SQLite.

### 4.5 Locked vs. Unlocked Server Behavior
- **Unlocked (after user logs in once in the browser)**: Master Vault Key is held in memory -> Web UI is accessible, background 30-min Confluence polling decrypts credentials in memory and writes encrypted snapshots to disk, and valid merge tokens can decrypt drift content on demand.
- **Locked (cold server start before first login, or after manual Lock Vault)**: Master Vault Key is absent/zeroized -> Web UI redirects to the password login screen, Confluence polling and encrypted drift operations pause cleanly (*"Vault locked — log in to resume Confluence sync"*), while normal local `.md` search/read/edit via MCP can continue uninterrupted.

---

## 5. Direct Edits, Version History & Review

### 5.1 Live vs. Draft Editing Model
- **Live documents (`.md` on disk)**: The canonical published knowledge base—rendered in Web UI **View Mode**, indexed in FTS5 + vector embeddings, versioned in the Merkle DAG, and returned by default to MCP agents (`search_knowledge`, `read_document`).
- **Drafts (`document_drafts` in SQLite)**:
  - In the Web UI, editing a document opens a dedicated **Edit Mode** where work-in-progress changes auto-save as a **draft** in SQLite—**not** written to the `.md` file on disk, **not** indexed in search, and **not visible** to MCP searches or default `read_document` calls.
  - Clicking **Save** in Edit Mode applies the draft to the live `.md` file, records a Merkle DAG commit, updates FTS5/embeddings, clears the draft, and returns to View Mode. (If the live file changed while the draft was open, `base_blob_hash` mismatch surfaces a conflict diff before overwriting.)
- **AI Agent Live & Draft Access**:
  - AI agents can write directly to **live** (`target: "live"`, immediate disk write + Merkle commit + full auditability/revert) **or** write to a document's **draft** (`target: "draft"`, leaving live untouched for the user to review and click **Save to Live** in Edit Mode).
  - Drafts are excluded from MCP search and default reads so unpublished work never leaks into agent context unintentionally, but agents can explicitly inspect a draft via `read_document(target: "draft")` when asked to review or continue editing it (returning draft content and its `hash` for safe `expected_hash` updates).

### 5.2 Content-Addressed Merkle DAG History in SQLite
Instead of tracking each file independently, the entire project (parent + all subprojects) is versioned as a **BLAKE3 content-addressed Merkle DAG** inside `<project>/knowledge.db`:

```text
HEAD ──► Commit C2 (parent: C1, author: agent, summary: "Split auth docs")
           └── root_tree (hash: T_root_2)
                 ├── architecture.md ──► Blob B1   (reused from C1)
                 ├── auth-service/   ──► Tree T_auth_2  (new)
                 │     ├── tokens.md ──► Blob B4   (new)
                 │     └── oauth.md  ──► Blob B5   (new)
                 └── billing-service/──► Tree T_bill_1  (entire subtree reused)
```

- **Blobs (`blobs`)**: Immutable file content keyed by `blob_hash = BLAKE3(content)` (reverts, moves, and identical files deduplicate automatically), enforcing strict format rules:
  - **Markdown / text (`content_type = 'text'`)**: Uses `compression = 'zstd'` with `storage_kind = 'reverse_diff'` (pointing to `base_hash`) and periodic full-snapshot keyframes (`storage_kind = 'snapshot'`, every ~20 edits), plus write-time hash verification (auto-falling back to a full snapshot on any mismatch).
  - **Binary attachments (`content_type = 'binary'`)**: Strictly `storage_kind = 'snapshot'` only (never reverse unified diffs!), with `compression = 'none'` for already-compressed formats (PNG, JPEG, WebP, ZIP, PDF) and `'zstd'` for compressible assets (SVG, BMP, etc.).
  - **Working tree vs. history**: Current live docs and active live/draft assets are read directly from disk; historical commits resolve old text and images from `blobs`, and reverting recreates restored `.md` and `_assets/` files on disk from `blobs`.
- **Trees (`trees`)**: Immutable directory snapshots (`tree_hash = BLAKE3(canonical sorted entries)`). Editing one file only creates 1 new blob + 1 tree per ancestor folder—untouched folders and files are reused by hash.
- **Commits (`commits`) + `refs`**: Immutable project-wide snapshots (`commit_hash`, `parent_hashes` [1 parent normally, 2 for merges], `root_tree_hash`, `author_type`, `author_name`, `summary`, `reviewed_at`, `created_at`), with `refs.HEAD` pointing to the latest commit.
- **Per-file history index (`commit_changes`)**: Materialized index `(commit_hash, document_id, path, old_path, old_blob_hash, new_blob_hash, change_kind)` written alongside each commit so per-document history queries—even across renames—stay O(1) indexed SQL lookups (`WHERE document_id = ?`) instead of walking trees.
- **Renames & atomic multi-file changes**: Renaming/moving a file updates `documents.rel_path` (and `subproject_id`) in place while preserving `documents.id` (keeping `confluence_pages`, `attachments`, `document_drafts`, and full history attached) and reuses the same `blob_hash` in `trees`. Multi-file ops (e.g., via `batch_update_documents`) record a single atomic commit that can be reviewed or reverted as a whole—or per file.

### 5.3 Concurrency Control (Rejecting Conflicting Concurrent Writes)
To prevent simultaneous or stale writes from silently overwriting another agent's or user's edits:
- **Optimistic Lock (Compare-And-Swap)**:
  - `read_document` (both `target: "live"` and `target: "draft"`) and write tools (`create_document`, `update_document`) return a unified `hash` field (`blob_hash` for live, `draft_hash` for draft), plus `commit_hash` on live reads/writes.
  - `update_document` **requires `expected_hash`** (checked against live `blob_hash` when `target: "live"`, or against `draft_hash`—or live `blob_hash` if no draft exists yet—when `target: "draft"`), and whole-project operations/reverts require `expected_commit_hash`.
  - If the current hash no longer matches -> **reject immediately with `409 Conflict (STALE_VERSION)`**, prompting the caller to re-read and re-apply cleanly.
- **Non-Blocking In-Flight Lock (`try_lock`)**:
  - Per-file in-memory `Mutex::try_lock()` around the `(write file -> update Merkle DAG -> commit SQLite)` critical section rejects true simultaneous writes to the same file immediately with `409 Conflict (WRITE_IN_PROGRESS)`.
  - Concurrent writes to *different* files serialize their `<1ms` SQLite `HEAD` commit cleanly with zero false conflicts.

### 5.4 External File System Edits
- A background file watcher (`notify`) monitors project directories and debounces rapid saves (e.g., ~500ms).
- Within a debounced batch, a deleted path + added path with an identical `blob_hash` (or matching frontmatter `confluence_page_id`) is automatically detected as a **rename**, preserving `documents.id` and recording `change_kind = 'renamed'` with `old_path`.
- Any edits made outside the app (e.g., in an IDE) are captured as a single clean `external_fs` commit in the Merkle DAG and trigger incremental FTS5 + Ollama embedding re-indexing.

### 5.5 Review & Revert UX
- **Activity / Commit Feed**: Filterable by project, subproject, author (`agent` vs `user`), and unreviewed commits (with "Mark Reviewed" toggle).
- **Commit & File Diff View**: Inspect all files changed in a commit or compare any two commits/versions side-by-side (unchanged subtrees skipped in O(1) via `tree_hash`).
- **One-Click Revert (Commit or Single File)**: Non-destructively restores either a whole commit or a single file's blob to disk and records a new revert commit in the DAG.

---

## 6. Hybrid Search (Full-Text + Semantic Vector)

### 6.1 Indexing Pipeline
On document create/update (or initial project scan):
1. Parse document structure (title, frontmatter/tags, headings hierarchy, links).
2. Split document into semantic/heading-aware **chunks** (preserving heading breadcrumbs like `Architecture > Auth > Token Refresh` and line/section offsets).
3. Update **SQLite FTS5** table immediately with chunk text, title, headings, tags, and path (BM25 ranking).
4. Compute **vector embeddings** via local **Ollama** (`POST /api/embed`, default `model: "embeddinggemma:300m"`, 768-dim float32 vectors):
   - **Config resolution**: If `<project>/config.yaml` defines an `embeddings` block, use that project-specific model/endpoint; otherwise fall back to the global `embeddings` config in root `<data_dir>/config.yaml`. The active `embedding_model` and `embedding_dim` are recorded in `project_parameters`.
   - Only embed modified chunks (skip unchanged chunks via `content_hash`).
   - Batch multiple chunks in a single Ollama `/api/embed` call for speed.
   - Format inputs using EmbeddingGemma's recommended prompts (`title: <doc title + heading> | text: <chunk>` for documents; `task: search result | query: <query>` for queries) to maximize retrieval accuracy.
   - Store vectors in SQLite via `sqlite-vec`. If Ollama is temporarily offline, mark chunks as `pending_embedding` so edits and FTS5 search continue uninterrupted and vectors backfill automatically once Ollama is reachable.
   - **Changing embedding models *(Last Phase / Low Priority)***: Switching a project's or global embedding model drops/recreates `chunks_vec` with the new vector dimensions, updates `project_parameters`, and re-embeds all chunks in the background while FTS5 search stays live.

### 6.2 Query & Ranking Pipeline
1. Accept query + optional filters (`project`, `subproject`, `tags`, `path_prefix`, `confluence_synced`).
2. Run **FTS5 BM25** search and **vector cosine similarity** search in parallel.
3. Combine results using **Reciprocal Rank Fusion (RRF)** (or configurable hybrid weighting).
4. Return matched chunks with surrounding context, document metadata, section heading, and relevance scores.

---

## 7. Architecture & Interfaces

### 7.1 Single Local-Network Rust Server
```text
┌──────────────────────────────────────────────────────────┐
│        ai_knowledge (Single HTTP Server :8787)           │
│                                                          │
│  ┌─────────────────────┐      ┌───────────────────────┐  │
│  │  Web UI + REST API  │      │  MCP Server (HTTP)    │  │
│  │  http://<LAN>:8787/ │      │  http://<LAN>:8787/   │  │
│  │  (Cookie + Ed25519) │      │  mcp                  │  │
│  └──────────┬──────────┘      └───────────┬───────────┘  │
│             └──────────────┬──────────────┘              │
│                            ▼                             │
│             ┌─────────────────────────────┐              │
│             │   Core Knowledge Engine     │              │
│             │  • Project & Child Registry │              │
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
│ Single Data Dir    │ │ Local Ollama      │ │ Confluence REST    │
│ • config.yaml      │ │ • embeddinggemma  │ │ API (Pull/Publish) │
│ • proj/config.yaml │ │   :300m           │ └────────────────────┘
│ • proj/knowledge.db│ └───────────────────┘
│ • proj/(sub/)*.md  │
└────────────────────┘
```

### 7.2 MCP Server Surface (Streamable HTTP)
Exposed on the local server (e.g., `POST/GET /mcp` per the MCP Streamable HTTP transport spec).

**Proposed MCP Tools:**
- **Discovery**
  - `list_projects` — list registered root projects and their subprojects.
  - `list_documents` — list/browse document tree within a project or subproject.
- **Search & Read**
  - `search_knowledge` — hybrid (FTS + vector) search over **live documents only** (drafts are never indexed/returned), with optional mode (`hybrid` | `keyword` | `semantic`), project/subproject, and tag filters. Includes `confluence_drift` flag on matched docs.
  - `read_document` — accepts `target: "live" | "draft"` (default `"live"`). Default `"live"` returns the live document, metadata, tags, `hash` (`blob_hash`), `commit_hash`, and `confluence_drift` alert metadata (remote version/timestamp only—never returns remote Confluence body without a merge token). Explicit `target: "draft"` returns the document's current unpublished draft content, `hash` (`draft_hash`), and `base_blob_hash` (or not-found if no draft exists).
- **Write & Maintain**
  - `create_document` — create a new document (`target: "live" | "draft"`, default `"live"`) in a project/child path with summary/reason; returns the resulting `hash` (live creates a Merkle commit; draft creates an unpublished draft in SQLite).
  - `update_document` — update full content or apply targeted section/patch edit to either **live** (`target: "live"`, default) or **draft** (`target: "draft"`). **Requires `expected_hash`** (matched against live `blob_hash` for live, or `draft_hash` / live `blob_hash` when starting a new draft) to reject stale or simultaneous writes with `409 Conflict`, returns the new `hash`, records `author_name` and `change_summary`, is always allowed during drift, and never clears drift state.
  - `batch_update_documents` — atomically create/update/move/delete multiple live documents in a single Merkle commit (requires `expected_hash` per modified file).
  - `move_document` / `delete_document` — reorganize or delete (captured in tree diff and fully recoverable from DAG history).
- **Attachments & Images**
  - `list_attachments` — list images and file attachments linked to a document or project.
  - `read_attachment` — read attachment metadata and content (returns MCP image content for images so vision-capable agents can inspect diagrams/screenshots).
  - `add_attachment` — upload/save an image or file attachment into a document's `_assets/` folder and return its relative Markdown link.
- **History & Token-Gated Confluence Drift Resolution**
  - `get_document_history` / `get_project_history` — inspect recent commits, changed files, and diffs.
  - `get_confluence_sync_status` — check drift/sync state metadata (informs agent to notify the user if drifted; never exposes remote body or allows publishing).
  - `get_confluence_drift` — **requires a valid `merge_token`**; locks token to the calling MCP session on first use and returns 3-way `base` / `local` / `latest_remote` CFM + diffs.
  - `resolve_confluence_drift` — **requires the same bound `merge_token`**; validates session lock, revocation/expiry, and remote version match, then advances baseline, clears drift, logs audit entry, and consumes the token.

### 7.3 Web UI Features
- **Single-User Password Login & Vault Controls**: First-run master password setup, password-only login screen, change password (re-wraps vault key), manual **"Lock Vault"** button, and Confluence profile credential management (encrypts email & API token into `config.yaml`).
- **Project & Child Tree Sidebar**: Switch discovered projects, browse parent + subproject trees, create/configure projects and subprojects via UI (writes `<project>/config.yaml` atomically).
- **Project Health & Error Banner**: Surfaces invalid directories (missing `config.yaml`, YAML parse errors, broken subproject paths, corrupted `knowledge.db`) with exact error messages and one-click recovery actions.
- **Document Page Modes (2-Level Switcher: Source -> Live / Draft)**:
  - **Primary Mode**: **Local Mode** (default) <-> **Confluence Mode** (available on Confluence-linked pages).
  - **Local Mode**:
    - **Live (Default View)**: Clean read-only rendered Confluence-Flavored Markdown view (with Confluence macro/panel rendering), metadata/tags, backlinks, Confluence sync badge, an **"Edit"** button, and a banner if an unpublished local draft exists (*"Draft available — Resume Editing"*).
    - **Draft / Editor (Distinct Editor View)**: Dedicated Markdown editor + server-rendered HTMX live preview (`POST /api/preview`, sharing the exact same Rust CFM renderer as View Mode) + frontmatter/tag editor + drag-and-drop / paste image upload & Attachments drawer. Auto-saves work-in-progress to `document_drafts` (invisible to MCP and Local Live view); includes **"Save to Live"** (writes `.md` to disk, creates Merkle commit, re-indexes, returns to Local Live; warns with diff if live changed since `base_blob_hash`) and **"Discard Draft"**.
  - **Confluence Mode** *(on Confluence-linked pages; always diffs against **Local Live**)*:
    - **Live**: Read-only Confluence-styled preview of the latest cached live Confluence page (`status=current`), with remote version/last-checked timestamp and optional diff vs. **Local Live**.
    - **Draft**: Read-only Confluence-styled preview of the latest cached unpublished Confluence draft (`status=draft`, if one exists), with version/timestamp and optional diff vs. **Local Live**.
- **Hybrid Search Bar**: Instant search across a project (and its children) with scope filters and highlighted snippets.
- **Review & History Panel**:
  - Recent activity feed highlighting AI agent edits (with "Mark Reviewed" toggle).
  - Commit & per-file diff viewer with one-click revert (whole commit or single file).
- **Confluence Panel (Per Document & Project Overview)**:
  - Paste a Confluence Cloud page URL to import/link a single page into a project or subproject.
  - Trigger manual drift check (alongside 30-min background polling) and view active drift alerts.
  - Inspect 3-way diffs (`base` / `local_live` / `latest_remote`), resolve manually, or **generate / copy prompt / revoke** single-agent merge tokens (showing bound agent & status).
  - Preview generated Confluence Storage XHTML diff (from **Local Live**) and **Publish as Draft** or **Publish Live** (blocked while drift is unresolved).

---

## 8. Proposed SQLite Schema (Per Root Project)

All tables live inside `<project>/knowledge.db` (WAL mode). No explicit SQLite `FOREIGN KEY` constraints are enforced—logical table references are documented in the **Notes** column and managed in application code. Every regular table includes `created_at` and `updated_at` (ISO-8601 UTC timestamps).

### 8.1 Table Overview

| Table | Domain | Purpose |
| --- | --- | --- |
| `project_parameters` | Project | Schema version, embedding model/dimensions, project-level runtime parameters |
| `subprojects` | Project | Every subdirectory under `<project>/` (excluding `_assets/`); supports optional display names from `config.yaml` |
| `documents` | Working Tree | Current live `.md` files on disk (indexed for UI, search, and MCP) |
| `document_drafts` | Drafts | Unpublished Web UI & agent drafts (excluded from FTS5, vectors, and default MCP reads) |
| `attachments` | Assets | Active Local Live & Draft images/files under `<project>/_assets/` + Confluence attachment IDs |
| `blobs` | Merkle DAG | Content-addressed text & binary blobs (`snapshot` / `reverse_diff`, `zstd` / `none`) |
| `trees` | Merkle DAG | Content-addressed immutable directory snapshots |
| `commits` | Merkle DAG | Project-wide immutable snapshots forming the version DAG |
| `refs` | Merkle DAG | Named commit pointers (`HEAD`) |
| `commit_changes` | Merkle DAG | Materialized per-file change index for O(1) document history queries |
| `chunks` | Hybrid Search | Heading-aware document chunks and embedding backfill state |
| `chunks_fts` | Hybrid Search | SQLite FTS5 virtual table for BM25 keyword search |
| `chunks_vec` | Hybrid Search | `sqlite-vec` virtual table storing 768-dim `embeddinggemma:300m` vectors |
| `confluence_pages` | Confluence | Linked Confluence Cloud page metadata, sync state, and AEAD-encrypted Live/Draft snapshots |
| `confluence_attachments` | Confluence | AEAD-encrypted cached remote Confluence Live & Draft attachments for Confluence Mode previews |
| `merge_tokens` | Confluence | HMAC-indexed, AEAD-encrypted single-agent revocable drift merge tokens |

### 8.2 Detailed Table Schemas

#### `project_parameters`
| Column | Type | Keys / Constraints | Notes |
| --- | --- | --- | --- |
| `key` | `TEXT` | `PRIMARY KEY` | e.g., `schema_version`, `embedding_model`, `embedding_dim` |
| `value` | `TEXT` | `NOT NULL` | String/JSON value |
| `created_at` | `TEXT` | `NOT NULL` | ISO-8601 UTC timestamp |
| `updated_at` | `TEXT` | `NOT NULL` | ISO-8601 UTC timestamp |

#### `subprojects`
| Column | Type | Keys / Constraints | Notes |
| --- | --- | --- | --- |
| `id` | `TEXT` | `PRIMARY KEY` | Subproject slug/path ID (e.g., `billing-service`) |
| `parent_id` | `TEXT` | `NULL` | Ref: `subprojects.id` — `NULL` for top-level subprojects, set for nested subprojects |
| `name` | `TEXT` | `NOT NULL` | Display name (from `config.yaml` override or folder name) |
| `relative_path` | `TEXT` | `NOT NULL UNIQUE` | Relative folder path inside `<project>/` (every non-`_assets` subfolder is a subproject) |
| `created_at` | `TEXT` | `NOT NULL` | ISO-8601 UTC timestamp |
| `updated_at` | `TEXT` | `NOT NULL` | ISO-8601 UTC timestamp |

#### `documents`
| Column | Type | Keys / Constraints | Notes |
| --- | --- | --- | --- |
| `id` | `TEXT` | `PRIMARY KEY` | Stable UUID |
| `subproject_id` | `TEXT` | `NULL` | Ref: `subprojects.id` — `NULL` for root project docs, set for subproject docs |
| `rel_path` | `TEXT` | `NOT NULL UNIQUE` | Path relative to project root (e.g., `billing-service/invoicing.md`) |
| `title` | `TEXT` | `NOT NULL` | Parsed from frontmatter / H1 / filename |
| `blob_hash` | `TEXT` | `NOT NULL` | Ref: `blobs.blob_hash` — BLAKE3 of current live `.md` content (used as `expected_hash`) |
| `tags_json` | `TEXT` | `NOT NULL` | JSON array of tags |
| `created_at` | `TEXT` | `NOT NULL` | ISO-8601 UTC timestamp |
| `updated_at` | `TEXT` | `NOT NULL` | ISO-8601 UTC timestamp |

#### `document_drafts`
| Column | Type | Keys / Constraints | Notes |
| --- | --- | --- | --- |
| `draft_id` | `TEXT` | `PRIMARY KEY` | Stable UUID |
| `document_id` | `TEXT` | `UNIQUE` | Ref: `documents.id` (nullable for brand-new unsaved draft docs) |
| `subproject_id` | `TEXT` | `NULL` | Ref: `subprojects.id` — `NULL` for root project drafts, set for subproject drafts |
| `rel_path` | `TEXT` | `NOT NULL UNIQUE` | Target path relative to project root |
| `base_blob_hash` | `TEXT` | `NULL` | Ref: `blobs.blob_hash` — live hash when draft started (detects stale live changes) |
| `content` | `TEXT` | `NOT NULL` | Unpublished CFM draft content |
| `draft_hash` | `TEXT` | `NOT NULL` | BLAKE3 of `content` (used as `expected_hash` for draft updates) |
| `updated_by_type` | `TEXT` | `NOT NULL` | `'user'` \| `'agent'` |
| `updated_by_name` | `TEXT` | `NOT NULL` | User or agent identifier |
| `created_at` | `TEXT` | `NOT NULL` | ISO-8601 UTC timestamp |
| `updated_at` | `TEXT` | `NOT NULL` | ISO-8601 UTC timestamp |

#### `attachments`
| Column | Type | Keys / Constraints | Notes |
| --- | --- | --- | --- |
| `id` | `TEXT` | `PRIMARY KEY` | Stable UUID |
| `document_id` | `TEXT` | `NULL` | Ref: `documents.id` — owning live document (`NULL` if only attached to an unsaved new draft) |
| `draft_id` | `TEXT` | `NULL` | Ref: `document_drafts.draft_id` — set while asset is draft-only (cleaned up if draft discarded) |
| `rel_path` | `TEXT` | `NOT NULL UNIQUE` | Active working-tree path under `<project>/_assets/...` |
| `filename` | `TEXT` | `NOT NULL` | Original/Confluence filename |
| `mime_type` | `TEXT` | `NOT NULL` | e.g., `image/png`, `application/pdf` |
| `size_bytes` | `INTEGER` | `NOT NULL` | File size in bytes |
| `blob_hash` | `TEXT` | `NOT NULL` | Ref: `blobs.blob_hash` — BLAKE3 of file bytes (used for history/revert & Confluence upload diff) |
| `confluence_attachment_id` | `TEXT` | `NULL` | Remote Confluence attachment ID (if synced) |
| `confluence_version` | `INTEGER` | `NULL` | Last synced Confluence attachment version |
| `created_at` | `TEXT` | `NOT NULL` | ISO-8601 UTC timestamp |
| `updated_at` | `TEXT` | `NOT NULL` | ISO-8601 UTC timestamp |

#### `blobs`
| Column | Type | Keys / Constraints | Notes |
| --- | --- | --- | --- |
| `blob_hash` | `TEXT` | `PRIMARY KEY` | BLAKE3 of uncompressed content |
| `content_type` | `TEXT` | `NOT NULL` | `'text'` \| `'binary'` |
| `compression` | `TEXT` | `NOT NULL` | `'zstd'` \| `'none'` (`'none'` for PNG/JPEG/WebP/ZIP/PDF) |
| `storage_kind` | `TEXT` | `NOT NULL` | `'snapshot'` \| `'reverse_diff'` (`binary` is strictly `'snapshot'` only) |
| `base_hash` | `TEXT` | `NULL` | Ref: `blobs.blob_hash` — target blob to patch from (only when `text` + `reverse_diff`) |
| `payload` | `BLOB` | `NOT NULL` | Raw or `zstd`-compressed full snapshot or reverse unified diff |
| `raw_size` | `INTEGER` | `NOT NULL` | Uncompressed byte length |
| `created_at` | `TEXT` | `NOT NULL` | ISO-8601 UTC timestamp |
| `updated_at` | `TEXT` | `NOT NULL` | ISO-8601 UTC timestamp |

#### `trees`
| Column | Type | Keys / Constraints | Notes |
| --- | --- | --- | --- |
| `tree_hash` | `TEXT` | `PRIMARY KEY` | BLAKE3 of canonical sorted entries |
| `entries_json` | `TEXT` | `NOT NULL` | Sorted `[{"name","kind":"blob"\|"tree","hash"}]` |
| `created_at` | `TEXT` | `NOT NULL` | ISO-8601 UTC timestamp |
| `updated_at` | `TEXT` | `NOT NULL` | ISO-8601 UTC timestamp |

#### `commits`
| Column | Type | Keys / Constraints | Notes |
| --- | --- | --- | --- |
| `commit_hash` | `TEXT` | `PRIMARY KEY` | BLAKE3 of parents + root tree + metadata |
| `parent_hashes_json` | `TEXT` | `NOT NULL` | Ref: `commits.commit_hash[]` — JSON array (0 root, 1 normal, 2 merge) |
| `root_tree_hash` | `TEXT` | `NOT NULL` | Ref: `trees.tree_hash` — root directory tree at this commit |
| `author_type` | `TEXT` | `NOT NULL` | `'user'` \| `'agent'` \| `'sync'` \| `'external_fs'` |
| `author_name` | `TEXT` | `NOT NULL` | Author/agent identifier |
| `summary` | `TEXT` | `NOT NULL` | Change summary / commit message |
| `reviewed_at` | `TEXT` | `NULL` | Timestamp when user marked commit reviewed |
| `created_at` | `TEXT` | `NOT NULL` | ISO-8601 UTC timestamp |
| `updated_at` | `TEXT` | `NOT NULL` | ISO-8601 UTC timestamp |

#### `refs`
| Column | Type | Keys / Constraints | Notes |
| --- | --- | --- | --- |
| `name` | `TEXT` | `PRIMARY KEY` | Named pointer (e.g., `'HEAD'`) |
| `commit_hash` | `TEXT` | `NOT NULL` | Ref: `commits.commit_hash` — current target commit |
| `created_at` | `TEXT` | `NOT NULL` | ISO-8601 UTC timestamp |
| `updated_at` | `TEXT` | `NOT NULL` | ISO-8601 UTC timestamp |

#### `commit_changes`
| Column | Type | Keys / Constraints | Notes |
| --- | --- | --- | --- |
| `commit_hash` | `TEXT` | `PK (commit_hash, path)` | Ref: `commits.commit_hash` — commit where change occurred |
| `document_id` | `TEXT` | `NULL` | Ref: `documents.id` — indexed `(document_id, commit_hash)` for full history across renames |
| `path` | `TEXT` | `PK (commit_hash, path)` | New/current path (indexed `(path, commit_hash)`) |
| `old_path` | `TEXT` | `NULL` | Previous path before move/rename (`NULL` unless `change_kind = 'renamed'`) |
| `old_blob_hash` | `TEXT` | `NULL` | Ref: `blobs.blob_hash` — previous blob (`NULL` on `added`) |
| `new_blob_hash` | `TEXT` | `NULL` | Ref: `blobs.blob_hash` — new blob (`NULL` on `deleted`) |
| `change_kind` | `TEXT` | `NOT NULL` | `'added'` \| `'modified'` \| `'deleted'` \| `'renamed'` |
| `created_at` | `TEXT` | `NOT NULL` | ISO-8601 UTC timestamp |
| `updated_at` | `TEXT` | `NOT NULL` | ISO-8601 UTC timestamp |

#### `chunks`
| Column | Type | Keys / Constraints | Notes |
| --- | --- | --- | --- |
| `id` | `INTEGER` | `PRIMARY KEY AUTOINCREMENT` | Shared key with `chunks_fts` and `chunks_vec` |
| `document_id` | `TEXT` | `NOT NULL` | Ref: `documents.id` — source live document |
| `chunk_index` | `INTEGER` | `NOT NULL` | Order within document |
| `heading_path` | `TEXT` | `NOT NULL` | Breadcrumb (e.g., `Architecture > Auth > Tokens`) |
| `content` | `TEXT` | `NOT NULL` | Chunk text |
| `content_hash` | `TEXT` | `NOT NULL` | BLAKE3 of chunk (skips re-embedding unchanged chunks) |
| `start_line` | `INTEGER` | `NOT NULL` | 1-based start line in `.md` |
| `end_line` | `INTEGER` | `NOT NULL` | 1-based end line in `.md` |
| `embedding_status` | `TEXT` | `NOT NULL` | `'ready'` \| `'pending_embedding'` (for offline Ollama backfill) |
| `created_at` | `TEXT` | `NOT NULL` | ISO-8601 UTC timestamp |
| `updated_at` | `TEXT` | `NOT NULL` | ISO-8601 UTC timestamp |

#### `chunks_fts` *(Virtual Table — `FTS5`)*
| Column | Type | Keys / Constraints | Notes |
| --- | --- | --- | --- |
| `chunk_id` | `UNINDEXED` | — | Ref: `chunks.id` — join key back to `chunks` / `documents` |
| `title` | `TEXT` | Full-text indexed | Document title |
| `heading_path` | `TEXT` | Full-text indexed | Section heading breadcrumb |
| `tags` | `TEXT` | Full-text indexed | Space-delimited document tags |
| `rel_path` | `TEXT` | Full-text indexed | Document path |
| `content` | `TEXT` | Full-text indexed | Chunk text (BM25 ranked) |

#### `chunks_vec` *(Virtual Table — `sqlite-vec` `vec0`)*
| Column | Type | Keys / Constraints | Notes |
| --- | --- | --- | --- |
| `chunk_id` | `INTEGER` | `PRIMARY KEY` | Ref: `chunks.id` |
| `embedding` | `FLOAT[768]` | `NOT NULL` | `embeddinggemma:300m` float32 vector (cosine distance) |

#### `confluence_pages`
| Column | Type | Keys / Constraints | Notes |
| --- | --- | --- | --- |
| `document_id` | `TEXT` | `PRIMARY KEY` | Ref: `documents.id` — 1:1 link to a Local Live document |
| `profile` | `TEXT` | `NOT NULL` | Profile name from root `config.yaml` |
| `page_url` | `TEXT` | `NOT NULL` | Original pasted Confluence Cloud URL |
| `page_id` | `TEXT` | `NOT NULL UNIQUE` | Confluence Cloud page ID |
| `space_key` | `TEXT` | `NOT NULL` | Confluence space key |
| `base_remote_version` | `INTEGER` | `NOT NULL` | Last synced/resolved Confluence Live version |
| `base_remote_xhtml_enc` | `BLOB` | `NOT NULL` | AEAD-encrypted baseline Storage XHTML |
| `base_remote_cfm_enc` | `BLOB` | `NOT NULL` | AEAD-encrypted baseline CFM (3-way merge base) |
| `base_local_hash` | `TEXT` | `NOT NULL` | Ref: `blobs.blob_hash` — Local Live hash at last sync/publish |
| `latest_remote_version` | `INTEGER` | `NOT NULL` | Most recently polled Confluence Live version |
| `latest_remote_xhtml_enc` | `BLOB` | `NOT NULL` | AEAD-encrypted latest Confluence Live XHTML |
| `latest_remote_cfm_enc` | `BLOB` | `NOT NULL` | AEAD-encrypted latest Confluence Live CFM |
| `latest_remote_draft_version` | `INTEGER` | `NULL` | Latest polled Confluence Draft version (if present) |
| `latest_remote_draft_xhtml_enc` | `BLOB` | `NULL` | AEAD-encrypted latest Confluence Draft XHTML |
| `latest_remote_draft_cfm_enc` | `BLOB` | `NULL` | AEAD-encrypted latest Confluence Draft CFM |
| `last_checked_at` | `TEXT` | `NOT NULL` | Last 30-min or manual poll timestamp |
| `last_synced_at` | `TEXT` | `NOT NULL` | Last import / drift-resolve / publish timestamp |
| `sync_status` | `TEXT` | `NOT NULL` | `'in_sync'` \| `'local_ahead'` \| `'drifted'` \| `'diverged'` |
| `created_at` | `TEXT` | `NOT NULL` | ISO-8601 UTC timestamp |
| `updated_at` | `TEXT` | `NOT NULL` | ISO-8601 UTC timestamp |

#### `confluence_attachments`
| Column | Type | Keys / Constraints | Notes |
| --- | --- | --- | --- |
| `id` | `TEXT` | `PRIMARY KEY` | Stable UUID |
| `document_id` | `TEXT` | `NOT NULL` | Ref: `documents.id` — linked Confluence document |
| `remote_state` | `TEXT` | `NOT NULL` | `'live'` \| `'draft'` (which Confluence Mode preview uses it) |
| `confluence_attachment_id` | `TEXT` | `NOT NULL` | Remote Confluence attachment ID |
| `filename` | `TEXT` | `NOT NULL` | Remote filename referenced by `<ri:attachment>` |
| `mime_type` | `TEXT` | `NOT NULL` | Content type for authenticated preview rendering |
| `remote_version` | `INTEGER` | `NOT NULL` | Remote Confluence attachment version |
| `payload_enc` | `BLOB` | `NOT NULL` | AEAD-encrypted attachment bytes (decrypted in memory for Confluence Mode preview) |
| `created_at` | `TEXT` | `NOT NULL` | ISO-8601 UTC timestamp |
| `updated_at` | `TEXT` | `NOT NULL` | ISO-8601 UTC timestamp |

#### `merge_tokens`
| Column | Type | Keys / Constraints | Notes |
| --- | --- | --- | --- |
| `token_mac` | `BLOB` | `PRIMARY KEY` | `HMAC-SHA256(vault_key, raw_token)` (prevents reading & forgery) |
| `document_id` | `TEXT` | `NOT NULL` | Ref: `documents.id` — scoped drifted document |
| `target_remote_version` | `INTEGER` | `NOT NULL` | Remote version being merged (guards against mid-merge changes) |
| `payload_enc` | `BLOB` | `NOT NULL` | AEAD blob (`bound_session_id`, `bound_agent_name`, scope metadata) |
| `status` | `TEXT` | `NOT NULL` | `'active'` \| `'used'` \| `'revoked'` \| `'expired'` |
| `expires_at` | `TEXT` | `NOT NULL` | Short TTL expiry timestamp |
| `revoked_at` | `TEXT` | `NULL` | Set if user revokes in Web UI |
| `used_at` | `TEXT` | `NULL` | Set when `resolve_confluence_drift` consumes token |
| `created_at` | `TEXT` | `NOT NULL` | ISO-8601 UTC timestamp |
| `updated_at` | `TEXT` | `NOT NULL` | ISO-8601 UTC timestamp |

### 8.3 Secondary & Partial Indexes

*(Excludes `PRIMARY KEY` and `UNIQUE` columns, which SQLite auto-indexes.)*

| Table | Index Name | Columns / Predicate | Purpose |
| --- | --- | --- | --- |
| `subprojects` | `idx_subprojects_parent_id` | `(parent_id)` | Build nested subproject tree in sidebar |
| `documents` | `idx_documents_subproject_path` | `(subproject_id, rel_path)` | List/filter live docs per subproject (or root `IS NULL`) ordered by path |
| `documents` | `idx_documents_blob_hash` | `(blob_hash)` | Fast external FS rename matching by identical `blob_hash` |
| `documents` | `idx_documents_updated_at` | `(updated_at DESC)` | Recently modified documents feed |
| `document_drafts` | `idx_document_drafts_subproject_id` | `(subproject_id)` | List unpublished drafts per subproject |
| `attachments` | `idx_attachments_document_id` | `(document_id)` | List active live attachments for a document |
| `attachments` | `idx_attachments_draft_id` | `(draft_id) WHERE draft_id IS NOT NULL` | Fast Draft -> Live promotion and Discard Draft cleanup |
| `attachments` | `idx_attachments_blob_hash` | `(blob_hash)` | Reference checks before removing unused `_assets/` files |
| `blobs` | `idx_blobs_base_hash` | `(base_hash) WHERE base_hash IS NOT NULL` | Inspect reverse-diff chains / integrity checks |
| `commits` | `idx_commits_created_at` | `(created_at DESC)` | Chronological project activity / commit feed |
| `commits` | `idx_commits_unreviewed` | `(author_type, created_at DESC) WHERE reviewed_at IS NULL` | Fast "Unreviewed agent edits" filter in Web UI |
| `commit_changes` | `idx_commit_changes_document_id` | `(document_id, commit_hash)` | O(1) full document history across renames |
| `commit_changes` | `idx_commit_changes_path` | `(path, commit_hash)` | History lookup by path (including deleted docs) |
| `chunks` | `idx_chunks_document_order` | `(document_id, chunk_index)` | Fetch/replace all chunks for a document in section order |
| `chunks` | `idx_chunks_pending_embedding` | `(id) WHERE embedding_status = 'pending_embedding'` | Fast background embedding backfill when Ollama comes online |
| `confluence_pages` | `idx_confluence_pages_sync_status` | `(sync_status)` | Instant drifted/diverged alert badge & filter |
| `confluence_pages` | `idx_confluence_pages_last_checked` | `(last_checked_at)` | 30-min background poller selecting pages due for refresh |
| `confluence_attachments` | `idx_confluence_attachments_doc_state` | `UNIQUE (document_id, remote_state, filename)` | Resolve `<ri:attachment>` in Confluence Mode (Live/Draft) & prevent duplicates |
| `merge_tokens` | `idx_merge_tokens_doc_status` | `(document_id, status)` | List active/revokable merge tokens per document in Web UI |
| `merge_tokens` | `idx_merge_tokens_active_expires` | `(expires_at) WHERE status = 'active'` | Fast expiry sweep for active tokens |

---

## 9. Candidate Rust Tech Stack

- **HTTP Server**: `axum` + `tokio` (single LAN HTTP listener serving Web UI + `/mcp`)
- **Config Store (YAML)**: `serde` + `serde_yaml_ng` (or `serde_yml`)
- **Auth, Signing & Encryption**:
  - Server (Rust): `argon2` (KDF), `chacha20poly1305` or `aes-gcm` (AEAD envelope encryption), `ed25519-dalek` (browser request signature verification), `hmac` + `sha2` (token MAC), `zeroize`, `rand`
  - Browser (JS): `@noble/curves` (Ed25519), `@noble/ciphers` (XChaCha20-Poly1305), `@noble/hashes` (works over plain HTTP on LAN IPs)
- **Outbound HTTP**: `reqwest` (standard Confluence Cloud HTTPS API & local Ollama `/api/embed`)
- **MCP**: `rmcp` (official Rust MCP SDK with Streamable HTTP transport)
- **Database & Hybrid Search**: `rusqlite` (bundled SQLite + FTS5) + `sqlite-vec`
- **Embeddings**: Local Ollama (`embeddinggemma:300m`) called via `reqwest` (`/api/embed`)
- **File Watching**: `notify` + `notify-debouncer-mini`
- **Markdown / Confluence Conversion**: `pulldown-cmark` + `quick-xml` / `scraper` / `html5ever` for lossless XHTML <-> Markdown conversion
- **Hashing, Diffing & Compression**: `blake3` (Merkle DAG content addressing), `diffy` / `similar` (deterministic unified diffs & patching), `zstd` (blob compression)
- **Web UI (Server-Rendered + HTMX)**:
  - `askama` (compile-time checked Rust HTML templates) + **HTMX** (vendored, embedded via `rust-embed`—zero Node build step).
  - Tiny client script hooks `htmx:configRequest` to automatically sign every `/api/*` HTMX request with the in-memory Ed25519 key (`@noble/curves` + `@noble/ciphers` + `@noble/hashes`, vendored bundle).
  - `axum::extract::Multipart` for image/attachment uploads.

---

## 10. High-Level Implementation Milestones

1. **Core Storage & Discovery**: Root `config.yaml`, per-project `config.yaml` discovery & UI health errors, `<project>/knowledge.db` initialization, and BLAKE3 Merkle DAG (`blobs`, `trees`, `commits`, `refs`, `commit_changes`) + concurrency control (`expected_hash` + `try_lock`).
2. **Auth, Signing & Vault Encryption**: First-run password setup, Argon2id envelope encryption, split-key browser Ed25519 signing (`htmx:configRequest`), and encrypted secret storage.
3. **Web UI (Askama + HTMX) & Live/Draft Editor**: Project/subproject sidebar, Local Live view, Draft/Editor view with server-rendered CFM preview, image paste/upload & attachments, and commit/file history + revert.
4. **Hybrid Search & File Watcher**: Heading-aware chunking, SQLite FTS5, Ollama `embeddinggemma:300m` batch indexing (`sqlite-vec`, offline backfill), RRF ranking, and debounced `notify` watcher.
5. **MCP Server (Streamable HTTP)**: `/mcp` on the same Axum server exposing discovery, hybrid search, `read_document` (`live` | `draft`), `create_document` / `update_document` (`expected_hash`), `batch_update_documents`, attachments, and history.
6. **Confluence Cloud Sync, Drift & Publishing**: CFM <-> Confluence Storage XHTML converter, single-page URL import + attachment sync, 30-min/manual encrypted drift polling, Confluence Mode Live/Draft previews, single-agent revocable merge tokens, and drift-blocked Draft/Live publishing.
7. **Embedding Model Switching *(Last Phase / Low Priority)***: Ability to change the global or per-project embedding model in config/UI, detect mismatches against `project_parameters`, recreate `chunks_vec` with the new dimensions, and re-embed all chunks in the background while FTS5 search remains available.
