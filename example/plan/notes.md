# Cowrite — Project Design Notes

## 1. Vision & Goals

A local-first knowledge and document management application built in **Rust** for both **humans** and **AI agents** to store, search, review, and update project documentation.

- **Single local-network server instance**: Runs as one Rust binary on a single HTTP address (e.g., `http://<LAN>:6900`) serving both:
  - **Web UI (`/`, `/api/*`)** for human browsing, editing, reviewing history, and managing Confluence sync from any device on the local network.
  - **MCP Server (`/mcp`, Streamable HTTP)** so multiple AI agents/clients can connect concurrently to the same running server.
- **Human-friendly & VCS-friendly files**: Documents live as multiple Confluence-Flavored Markdown (`.md`) files on disk, backed by a per-project SQLite database for indexing, search, metadata, sync state, and version history.
- **Direct agent editing with full auditability**: AI agents can create and update documents directly; every change is tracked with version history, diffs, author attribution, and easy revert.
- **Hybrid search from day one**: Combines full-text keyword search and semantic vector search.
- **Confluence bi-directional sync**: Supports pulling pages from Confluence, keeping format fidelity locally, and publishing updates directly back to Confluence.

---

## 2. Project Hierarchy & Storage Model

### 2.1 Single Data Directory Layout
All configuration and project knowledge live inside a **single root directory** (configurable via CLI flag or env var, e.g., `COWRITE_DIR`):

```text
<data_dir>/
├── config.yaml                 # Global config only: server, UI theme, Ollama, Confluence auth profiles (never committed)
├── global.db                   # Local-only project folder to UUID mapping (never committed)
├── themes/                     # Optional custom Web UI theme definitions (*.yaml)
├── .trash/                     # Deleted projects and subprojects, erased after 30 days (never committed)
├── big-project/
│   ├── config.yaml             # Project marker + durable project/subproject & Confluence config
│   ├── knowledge.db            # Local-only SQLite DB for big-project + all subprojects (never committed)
│   ├── _index.md               # Optional order of the sidebar and project pages (not a document)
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
- **Global `config.yaml`** at the root holds only global app settings (server, default UI theme, Ollama embeddings, Confluence auth profiles). There is no list of projects to maintain: projects are found by scanning the folder. The file is never committed, because it holds the wrapped vault key and encrypted credentials (Phase 5). Optional custom Web UI themes live under `<data_dir>/themes/*.yaml` (ignored by project discovery).
- **`global.db`** at the root maps each project folder to a stable UUID. The app creates and updates it by itself. The UUID is also stored as `id` in the project's `config.yaml`, which wins over `global.db`, so it survives renaming the folder or deleting `global.db`. A new project always gets a new UUID, and so does a copy of a project folder.
- **URLs and the API use UUIDs** for projects, subprojects, and documents, so changing a display name or moving a document within its project does not change its URL. Folder paths stay in `config.yaml` and `_index.md`, so those files are readable.
- **Per-project `<project>/config.yaml`** serves as both the **project marker file** and durable project configuration (managed primarily via the Web UI using atomic write-and-rename, and synced into SQLite).
- **One local-only SQLite DB per top-level project** (`<project>/knowledge.db`): Holds search indexes (FTS5 + vectors), version history, and Confluence sync cache. Never committed if VCS (`git`/`jj`) is enabled in the future—except for version history and drafts, which exist only there, its content can be rebuilt from `<project>/config.yaml` and the `.md` files. A rebuild from files alone keeps each document ID found in frontmatter and assigns new IDs to other documents and to all subprojects. The Phase 2 rebuild action also keeps IDs that can still be read from the damaged database.
- **No plain subfolders — every subdirectory is a subproject**: Any subdirectory inside `<project>/` (except the reserved `_assets/` directory) is automatically treated as a **subproject** (supporting nested subprojects as well). Documents live directly under `<project>/*.md` (root project) or `<project>/<subproject>/*.md`.
- **Manual order in `_index.md`**: An optional Markdown list at the project root sets the order of documents and subprojects in the sidebar and on project pages. Dragging items in the Web UI updates it. Unlisted items come last, sorted by file name.
- **Subprojects share the parent project's SQLite DB**: All subproject directories inside `<project>/` are indexed into the parent `<project>/knowledge.db` and tracked in the `subprojects` table.

### 2.2 Project Discovery & Error Reporting
On startup and on filesystem changes, the server scans immediate subdirectories of `<data_dir>/`:
- A directory containing a valid `config.yaml` is loaded as a project (automatically creating/opening `<project>/knowledge.db` and syncing all non-`_assets` subdirectories into the `subprojects` table).
- Any invalid state is strictly **isolated to the affected project** (for example, a corrupted/unreadable `knowledge.db` only locks that project from being loaded and never blocks server startup or other projects) and is surfaced directly as an **error/warning in the Web UI** with clear diagnostics and recovery actions:
  - Directory missing `config.yaml` (e.g., empty or uninitialized folder) -> quick action to initialize `config.yaml`
  - Invalid/unparseable `config.yaml` or unknown Confluence profile reference -> show exact validation error
  - Configured subproject path missing on disk -> flag broken subproject
  - Corrupted `knowledge.db` -> quick action to rebuild index DB
  - Unavailable `knowledge.db` (locked, no permission, read-only, disk full, created by a newer app version, or an unknown read error) -> show the cause and no rebuild action, because the database may be healthy
- **Exception**: `global.db` is shared by all projects, so a corrupted/unreadable `global.db` stops the whole application with an error that names the file.

### 2.3 Config Examples

**Root `<data_dir>/config.yaml` (global settings only):**
```yaml
server:
  host: 0.0.0.0               # Accessible on local network (LAN); serves both Web UI and /mcp
  port: 6900
  mcp_path: /mcp
  mcp_access: local           # local (only this computer) or network

ui:
  theme: default              # Built-in (default/light, dark, system) or custom slug from <data_dir>/themes/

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
  poll_interval_seconds: 1800 # 30 minutes
  profiles:
    work:
      base_url: https://borobudur.atlassian.net/wiki
      email_enc: "enc:v1:<nonce>:<ciphertext>"
      api_token_enc: "enc:v1:<nonce>:<ciphertext>"
```

**Per-project `<data_dir>/big-project/config.yaml`:**
```yaml
id: f1e08cd1-fb2a-47c3-95d1-c4f517c1cbc6 # added by the app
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
   - Stores `id`, `title`, `tags`, `created_at`, and (for Confluence-linked pages) `confluence_url`, `confluence_page_id`, `confluence_profile`, `space_key`. `updated_at` is stored in the database only.
   - **Title**: a frontmatter `title` wins, which is the usual case for Confluence documents. Without one, the filename is the title. The app never writes a title taken from the filename.
   - **Rename**: renaming a document in the Web UI changes the frontmatter `title` if there is one, and the filename follows the title. If the filename cannot hold the title exactly (for example, it contains `/`), the frontmatter keeps the exact title.
   - **Minimal edits**: the app changes only the lines it needs. Creating a document adds `id` if missing. All other lines, including comments and formatting, stay unchanged.
   - **Line endings**: every file the app writes uses LF. A document with CRLF is converted when the app saves, renames or moves it. A scan never rewrites files.
   - **Outside edits**: frontmatter changed outside the app is synced to SQLite on startup, on rescan, and when the document is opened (`id` only on startup and rescan). The sync never writes to the file.
2. **Standard GFM (1:1 lossless mapping)**:
   - Headings, paragraphs, emphasis, bullet/numbered lists, task lists (`- [x]` <-> `<ac:task-list>`), fenced code blocks (mapped to Confluence `code` macro with language/title), links, simple tables, and images/attachments.
3. **Structured Directives for Common Confluence Macros**:
   - Panels (`info`, `note`, `success`, `warning`, `error`, and `tip` for old pages): `:::info[Title] ... :::`. The names are those of the Confluence Cloud editor, not of the storage macros, where `note` is the yellow panel and `warning` the red one.
   - Expand/collapse blocks: `:::expand[Title] ... :::`
   - Inline macros: status badges (`:status[APPROVED]{color=green}`), Jira issues (`:jira[KEY-123]`), mentions (`:mention[@Name]{id=ACCOUNT_ID}`), table of contents (`::toc`, `::toc{maxLevel=3}`).
   - Image captions use the Markdown title, and sizes follow the image: `![alt](path "Caption"){width=278 align=left}`.
   - Link cards (`:card[https://...]`), dates (`:date[2026-12-28]`), columns (`:::columns`), synced blocks (`:::synced{id=...}`), and widths of tables, panels and code blocks. Underline, colors, and raised and lowered text use a few inline HTML tags.
   - **Goal**: an imported Confluence page looks the same in this app as in Confluence. Everything visible on a page has a CFM syntax. The exact rules and the remaining differences are in the [Phase 8 spec](phase-8/spec.md).
   - **Closing and nesting**: a line of only colons closes the innermost open container that was opened with the same number of colons. Nesting works with the same or a different number.
   - **Escaping**: `\:status[x]` is text. Titles and labels are plain text, and brackets inside them are balanced or escaped as `\[` and `\]`.
   - **Invalid input**: anything that is not valid CFM, such as a container without a closing line, stays visible as written.
   - **Markdown in table cells**: in a raw HTML table, Markdown works in a cell between blank lines. Inline directives also work without them.
   - **Diagrams**: a ` ```mermaid ` block is drawn in the browser, without internet access. ` ```mermaid source ` stays a code block, as Confluence shows a code block with this language.
   - Rendered with Confluence-like styling in the Web UI preview so local preview closely matches Confluence.
4. **Lossless Escape Hatch for Complex / Unknown Confluence Markup**:
   - Complex tables (merged cells, cell shading) are preserved as raw HTML `<table>...</table>` blocks inside the `.md` file.
   - Unsupported/third-party macros (draw.io, multi-column layouts, custom `<ac:structured-macro>`) are preserved verbatim in fenced ` ```confluence-xml ` blocks and emitted untouched when publishing back to Confluence.
5. **No Hidden Comments (All Comment Text Renders Visibly)**:
   - There is no concept of hidden/invisible "code comments" in CFM documents (e.g., HTML `<!-- ... -->` comments are not treated as invisible comments).
   - Any comment syntax written in `.md` files is kept as visible document content—HTML-escaped and rendered visibly in the Web UI preview, included in search indexing, and never silently stripped or hidden.
6. **Script Content Detection & Warning**:
   - Active script markup outside code blocks/inline code (e.g., `<script>` tags, inline event handlers like `onerror=`/`onclick=`, or `javascript:`/`vbscript:` links) is always neutralized/HTML-escaped (never executed) **and** surfaces a visible warning banner in both Local Live View and editor live preview so suspicious or pasted script content is immediately flagged to the user.

### 3.3 Confluence Cloud Sync, Drift & Publish Workflow
> The [Phase 9 spec](phase-9/spec.md) has the details and wins where it differs from this section. The main changes:
> - **Fidelity**: a block that did not change is published with its original XHTML, instead of converting the whole page.
> - **Drift** means other content on the live page, not only a higher version number. A changed Confluence draft is a notice, and does not block publishing.
> - **Attachments** are listed with each check, but loaded only when they are needed. A picture that is only in Confluence is linked as `confluence:<filename>` until the drift is resolved.
> - **A lost database** means that a linked document needs a new baseline before it can be published.
> - Publishes and resolved drifts are recorded in `confluence_events`, not as commits.

Targets **Confluence Cloud** (`*.atlassian.net`, e.g., `https://borobudur.atlassian.net`) via **Confluence Cloud REST API v2** (`/wiki/api/v2/pages/{id}`, Basic Auth using the encrypted email and API token stored in `config.yaml`).

- **Manual Single-Page Import / Linking (by URL)**:
  - No automatic space/tree crawling. The user pastes a Confluence page URL in the Web UI, picks the target project/subproject and filename (or links an existing `.md`).
  - The app extracts the page ID, fetches **that single page only**, converts XHTML -> CFM (`.md`), writes the page `title` and durable link metadata (`confluence_url`, `confluence_page_id`, `confluence_profile`, `space_key`) to YAML frontmatter, and stores the **encrypted** baseline snapshot in SQLite.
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
    3. **Single-agent lock**: The first `get_confluence_drift` call claims the token and returns a random `merge_handle`. Every later call with that token must also send the handle, so an agent that only has the token is rejected. If the handle is lost, the user revokes the token and generates a new one. The lock does not use `Mcp-Session-Id`, because MCP 2026-07-28 removed protocol sessions.
    4. Using the token, the bound agent calls `get_confluence_drift` (server verifies the token, decrypts `base` and `latest_remote` in memory, and returns the diffs, or one full version on request), applies the merge via `update_document(target: "live")`, and calls `resolve_confluence_drift` with the same token and `merge_handle` to mark drift resolved.
    5. `resolve_confluence_drift` verifies the token is active, not revoked/expired, that `merge_handle` matches, and that `target_remote_version` still matches `latest_remote_version` (guarding against mid-merge remote changes). On success, it advances the synced baseline, clears the drift alert, logs a `drift_resolved` audit entry, and marks the token `used`.
- **Publishing to Confluence (Draft & Live — Human-Triggered Only)**:
  - **Blocked while drifted**: Publishing is strictly blocked until drift is resolved (and performs a live pre-flight version check right before pushing to prevent clobbering concurrent remote edits).
  - **Publish as Draft (`status: "draft"`)**: Pushes converted Confluence Storage XHTML (plus any new/modified referenced local attachments) as an unpublished draft (supports both updating an existing page's draft and creating a new draft page under a pasted parent URL).
  - **Publish Live (`status: "current"`)**: Publishes live to Confluence (including attachments), increments the remote version, advances the local encrypted synced baseline in SQLite, and records a publish entry in history.

### 3.4 Attachments & Images
- **Active Working-Tree Storage (`_assets/`)**: `<project>/_assets/<doc-slug>/<short-id>-<filename>` stores **only active assets** referenced by current **Local Live** documents and **Local Drafts** (linked via relative Markdown: `![Architecture](./_assets/architecture/a1b2-flow.png)` or `[Spec PDF](./_assets/spec/c3d4-spec.pdf)`). Using a short ID prefix prevents filename collisions with existing live images and eliminates link rewriting when promoting drafts. The short ID is 8 hex characters. A file that a live document links to is always live, also if it was first uploaded to a draft of another document.
- **Draft -> Live / Discard Attachment Lifecycle**:
  - **During Edit Mode (Draft)**: Uploaded/pasted assets are written to `_assets/` and inserted into `attachments` with `draft_id = <draft_id>` (not yet added to `blobs` or Merkle DAG `trees`, and excluded from default MCP attachment tools).
  - **Draft-only uploads**: New files can be attached only to a draft, by users and agents alike, so every file that is not live yet belongs to a draft and is cleaned up with it. A direct live write can link only files that are already live.
  - **On "Save to Live" or `save_draft_to_live` (Atomic Promotion)**:
    1. After passing the `base_blob_hash` stale check, parse referenced `_assets/` links in the saved Markdown.
    2. **Kept draft assets**: Write binary snapshot into `blobs` (`content_type = 'binary'`, `storage_kind = 'snapshot'`, `compression = 'none'` for PNG/JPEG/WebP/ZIP/PDF) and promote in `attachments` (`document_id = <doc_id>`, `draft_id = NULL`).
    3. **Abandoned draft assets** (removed from Markdown before saving): Delete from `attachments` and delete from `_assets/` on disk (never enters `blobs`).
    4. **Removed previously-live assets** (no longer referenced by any live doc): Delete from `attachments` and remove from `_assets/` on disk (old bytes stay in `blobs` for revert).
    5. Write `.md` to disk and create **one atomic Merkle DAG commit** covering both the `.md` and `_assets/` tree changes, delete `document_drafts`, and re-index FTS5 + Ollama embeddings.
  - **On "Discard Draft"**: Delete all `attachments` with `draft_id = <draft_id>`, remove those files from `_assets/`, and delete `document_drafts` (a live asset that the draft linked to stays while any live document or other draft links to it, otherwise it is deleted with its own commit and stays in the history).
- **History & Revert via `blobs`**: Viewing a historical commit resolves old images directly from `blobs` (even if no longer in `_assets/`), and **reverting a commit or document automatically recreates the restored image/file in `_assets/` from `blobs`**.
- **Web UI Integration**: Drag-and-drop or clipboard paste (`Cmd/Ctrl+V`) images directly into **Edit Mode** (uploads via `multipart/form-data` and inserts Markdown at cursor). The live preview then shows the image.
- **Confluence Bi-Directional Attachment Sync (Live & Draft)** (changed by the [Phase 9 spec](phase-9/spec.md), sections 5.4, 5.6 and 7.2):
  - **Import / Poll**: Fetches attachments for both **Confluence Live** and **Confluence Draft** (`GET /wiki/api/v2/pages/{id}/attachments`) and maps `<ac:image><ri:attachment ri:filename="..."/></ac:image>` <-> `![...](./_assets/...)` and `<ac:link><ri:attachment .../></ac:link>` <-> `[...](./_assets/...)`.
  - **Confluence Mode Previews (Encrypted at Rest)**: Unmerged Confluence Live/Draft attachments are cached **AEAD-encrypted** in `confluence_attachments` (never written plaintext to `_assets/` until imported/merged into Local Live) and decrypted on the fly when viewing **Confluence Mode (Live / Draft)** in the browser.
  - **Publish (Draft or Live)**: Uploads new or hash-changed local attachments referenced by the page via Confluence Cloud's attachment API (`POST /wiki/rest/api/content/{id}/child/attachment`) and emits `<ac:image>` / `<ri:attachment>` tags in Storage XHTML.
- **MCP Agent Access**: Agents can list live attachments, inspect live images (returned as MCP image content so vision-capable agents can read diagrams/screenshots), and add attachments/images to a draft.
  - **Upload by URL, not base64**: `add_attachment` takes a `draft_id` and filename and returns the upload URL. It fails with a clear error if the draft does not exist. The agent sends the file itself, for example `curl -T flow.png <upload_url>`, so the model never writes file content as tokens. The agent therefore needs a shell or another way to send HTTP requests.
  - **Upload endpoint**: `PUT <mcp_path>/attachments/<project_id>/<draft_id>/<filename>`, a plain endpoint without tokens or expiry. It is outside `/api/*` because agents cannot sign requests.
  - **Checks**: the server enforces a size limit while receiving, detects the MIME type from the content, and writes to `_assets/` only after the full file has arrived. The response returns the relative Markdown link, size and `blob_hash`.

---

## 4. Authentication, Request Signing & Encryption

### 4.1 Single-User Password Login (Persistent Until Logout)
- **First-run setup**: When accessing the Web UI before a password is configured, the user is prompted to set a master password. The first visitor sets it, so it should be done right after the first start.
- **Login screen**: Single-user **password-only** login screen (no username field) with brute-force rate limiting / exponential backoff.
- **No re-prompts until explicit Logout**: Once logged in, the browser stays authenticated across tab closes/reopens—even for sensitive actions like generating merge tokens or publishing to Confluence—until the user explicitly clicks **Logout** (or the server process restarts and needs a one-time login to unlock the in-memory vault).
- **Logout / Lock**: Clicking **Logout** destroys the browser session, revokes that browser's registered signing public key, wipes the browser's encrypted signing key from `IndexedDB` and RAM, and clears the session cookie. An explicit **"Lock Vault"** action can also zeroize the server's in-memory Master Vault Key and invalidate all active browser sessions.

### 4.2 Browser-Held Ed25519 Request Signing (Proof-of-Possession & Anti-`curl`)
To ensure Web UI API calls—especially sensitive actions (**generating merge tokens**, **publishing to Confluence**, **updating Confluence credentials**)—can only originate from an authenticated human browser and never from an AI agent running `curl` or a stolen cookie alone, the Web UI uses **Split-Key Browser Ed25519 Signing** on **every `/api/*` request** (both reads and writes):

1. **Enrollment on Login (2-of-2 Split-Key Storage)**:
   - On login, the browser generates an **Ed25519 keypair** (`private_key`, `public_key`) using a pure-JS crypto library (`@noble/curves` + `@noble/ciphers` + `@noble/hashes`, which works identically over plain HTTP on LAN IPs without needing WebCrypto/TLS).
   - The server creates a persistent session (`HttpOnly; SameSite=Strict` cookie), binds `public_key` + `key_id` to that session, and returns a random per-session `wrap_key` (sessions exist only in server memory, never on disk).
   - The browser encrypts `private_key` with `wrap_key` (`XChaCha20-Poly1305`) and persists **only the encrypted blob** in `IndexedDB`. `private_key` is kept decrypted **in JavaScript RAM only**.
2. **Silent Auto-Unlock on Tab Reopen (`POST /api/auth/session-key`)**:
   - `POST /api/auth/session-key` is the **sole cookie-only bootstrap endpoint** (since JS RAM is empty after a tab close/reopen, it cannot be signed yet).
   - It enforces the `HttpOnly; SameSite=Strict` session cookie + a matching `Origin` (browsers send `Sec-Fetch-Site` only over HTTPS or to `localhost`, so it is checked only if present) and responds with `Cache-Control: no-store`, returning **only `wrap_key`** (never docs, merge tokens, Confluence data, or `private_key`).
   - The browser silently decrypts `private_key` from `IndexedDB` back into JS RAM—**zero password prompt**.
   - Even if someone obtained both the cookie and `wrap_key`, `wrap_key` is useless without the encrypted `private_key` blob stored in the browser's `IndexedDB` (and vice versa: `IndexedDB` alone is unreadable without `wrap_key`).
3. **Proof-of-Possession Signature on Every `/api/*` Request (1-RTT, No Extra Challenge Call)**:
   - Every `/api/*` request (reads and writes) attaches 5 headers:
     - `X-Key-Id`: this browser's registered key ID
     - `X-Timestamp`: Unix timestamp in ms (server rejects if outside a **±30s** skew window)
     - `X-Nonce`: fresh random 128-bit value per request (server caches seen nonces in memory for **60s** and rejects duplicates)
     - `X-Content-SHA256`: hash of the body, so the server can check the signature before it reads the body
     - `X-Signature`: Ed25519 signature of version, method, path + query, timestamp, nonce and body hash, one per line (Phase 5 spec, section 4.2)
   - The Rust server (`ed25519-dalek`) validates the active session cookie, checks `Origin` / `Sec-Fetch-Site` headers, enforces the ±30s timestamp window and 60s nonce dedup cache, and verifies the Ed25519 signature against that session's registered `public_key`.
4. **Why Forged `curl`, Replays & Stolen Cookies Fail**:
   - **Forged `curl`**: Without `private_key`, any agent/script request fails Ed25519 verification (`403`, or `401` without a session).
   - **Stolen cookie alone**: Even with a captured `HttpOnly` cookie, an attacker cannot call any `/api/*` endpoint (not even `GET` reads) without `private_key` from the browser's `IndexedDB`. HTML pages need only the cookie, because a browser cannot sign the opening of a page.
   - **Replay / tampering**: Changing any part of the method, path, query, body, or timestamp invalidates the signature; replaying within 30s hits the nonce dedup cache, and after 30s fails the timestamp window.
   - **Route isolation**: `/mcp` never exposes login, vault unlock, `/api/auth/session-key`, merge-token minting, or Confluence publish endpoints.

### 4.3 Envelope Encryption Architecture
- **Key derivation**: Master password -> **Argon2id** (with random salt stored in root `config.yaml`) -> 256-bit **Key Encryption Key (KEK)**.
- **Master Vault Key (DEK)**: Randomly generated 256-bit symmetric key encrypted with the KEK (`XChaCha20-Poly1305` or `AES-256-GCM`) and stored as `auth.vault_key_enc` in root `config.yaml`.
  - Changing the login password only re-wraps the single Master Vault Key—no need to re-encrypt cached snapshots or credentials across projects.
  - The decrypted Master Vault Key lives **in memory only** (`zeroize` on lock/shutdown) and is never persisted in plaintext.

### 4.4 Encrypted Data at Rest
All sensitive artifacts use AEAD (`XChaCha20-Poly1305` / `AES-256-GCM`) with unique random nonces and Additional Authenticated Data (AAD) binding each ciphertext to its record context:

1. **Confluence credentials in `config.yaml`**: `email_enc` and `api_token_enc` per Confluence profile (entered/updated in the Web UI settings—no plaintext secrets or env vars needed). The AAD includes the profile name and `base_url`, so a changed address cannot receive the token.
2. **Cached Confluence page snapshots in `knowledge.db`**: `base_remote_xhtml_enc`, `base_remote_cfm_enc`, `latest_remote_xhtml_enc`, and `latest_remote_cfm_enc` (AAD bound to `document_id` + `remote_version`). Even if an agent or local process opens `knowledge.db` directly, cached remote changes are unreadable.
3. **Merge tokens in `knowledge.db`**: Looked up via `token_mac = HMAC-SHA256(vault_key, raw_token)` with token metadata, scope and handle MAC encrypted in `payload_enc` (AAD bound to `document_id` + `target_remote_version`). Prevents both reading active tokens from disk **and** forging/tampering with a `merge_tokens` row directly in SQLite.

### 4.5 Locked vs. Unlocked Server Behavior
- **Unlocked (after user logs in once in the browser)**: Master Vault Key is held in memory -> Web UI is accessible, background 30-min Confluence polling decrypts credentials in memory and writes encrypted snapshots to disk, and valid merge tokens can decrypt drift content on demand.
- **Locked (cold server start before first login, or after manual Lock Vault)**: Master Vault Key is absent/zeroized -> Web UI redirects to the password login screen, Confluence polling and encrypted drift operations pause cleanly (*"Vault locked — log in to resume Confluence sync"*), while normal local `.md` search/read/edit via MCP can continue uninterrupted.

---

## 5. Direct Edits, Version History & Review

### 5.1 Live vs. Draft Editing Model
- **Live documents (`.md` on disk)**: The canonical published knowledge base—rendered in Web UI **View Mode**, indexed in FTS5 + vector embeddings, versioned in the Merkle DAG, and returned by default to MCP agents (`search_knowledge`, `read_document`).
- **Drafts (`document_drafts` in SQLite)**:
  - In the Web UI, editing a document opens a dedicated **Edit Mode** where work-in-progress changes auto-save as a **draft** in SQLite—**not** written to the `.md` file on disk, **not** indexed in search, and **not visible** to MCP searches or default `read_document` calls. While a document has a changed draft, the app does not change its live version in any other way: live updates, renames and moves fail with `DRAFT_EXISTS`. Restores and reverts fail with it too, unless the user confirms that the draft is removed. Saving the draft or deleting the document is still possible.
  - Clicking **Save** in Edit Mode applies the draft to the live `.md` file, records a Merkle DAG commit, updates FTS5/embeddings, clears the draft, and returns to View Mode. (If the live file was changed outside the app while the draft was open, the editor shows a note and the difference before **Save to Live** replaces it.)
- **AI Agent Live & Draft Access**:
  - AI agents can write directly to **live** (`target: "live"`, immediate disk write + Merkle commit + full auditability/revert) **or** write to a document's **draft** (`target: "draft"`, leaving live untouched until the user clicks **Save to Live** in Edit Mode or an agent calls `save_draft_to_live`). A live write is rejected while the document has a changed draft.
  - Drafts are excluded from MCP search and default reads so unpublished work never leaks into agent context unintentionally, but agents can explicitly inspect a draft via `read_document(target: "draft")` when asked to review or continue editing it (returning draft content, its `draft_id` and its `hash`, which `save_draft_to_live` requires).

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
- **Commits (`commits`) + `refs`**: Immutable project-wide snapshots (`commit_hash`, `parent_hashes` [1 parent normally, 2 for merges], `root_tree_hash`, `author_type`, `author_name`, `summary`, `created_at`), with `refs.HEAD` pointing to the latest commit.
- **Per-file history index (`commit_changes`)**: Materialized index `(commit_hash, document_id, path, old_path, old_blob_hash, new_blob_hash, change_kind)` written alongside each commit so per-document history queries—even across renames—stay O(1) indexed SQL lookups (`WHERE document_id = ?`) instead of walking trees.
- **Renames & atomic multi-file changes**: Renaming/moving a file within the same project updates `documents.rel_path` (and `subproject_id`) in place while preserving `documents.id` (keeping `confluence_pages`, `attachments`, `document_drafts`, and full history attached) and reuses the same `blob_hash` in `trees`. Moving a file **across projects** is performed as a safe add-then-delete across the two isolated project databases (creating the copy with a new `documents.id` in the destination project first, then deleting the original from the source project so conflicts or I/O errors never lose data). Multi-file ops (e.g., via `batch_update_documents`) record a single atomic commit that can be reviewed or reverted as a whole—or per file.

### 5.3 Concurrency Control (Rejecting Conflicting Concurrent Writes)
To prevent simultaneous or stale writes from silently overwriting another agent's or user's edits:
- **Optimistic Lock (Compare-And-Swap)**:
  - `read_document` (both `target: "live"` and `target: "draft"`) and write tools (`create_document`, `update_document`) return a unified `hash` field (`blob_hash` for live, `draft_hash` for draft), plus `commit_hash` on live reads/writes.
  - `update_document` **requires `expected_hash`** (checked against live `blob_hash`) when `target: "live"`; draft edits do not need it (section 5.6). `save_draft_to_live` requires it against `draft_hash`, `move_document` and `delete_document` require it against live `blob_hash`, and whole-project operations/reverts require `expected_commit_hash`.
  - If the current hash no longer matches -> **reject immediately with `409 Conflict (STALE_VERSION)`**, prompting the caller to re-read and re-apply cleanly.
- **Non-Blocking In-Flight Lock (`try_lock`)**:
  - Per-file in-memory `Mutex::try_lock()` around the `(write file -> update Merkle DAG -> commit SQLite)` critical section rejects true simultaneous writes to the same file immediately with `409 Conflict (WRITE_IN_PROGRESS)`. MCP tools first wait up to 1 second for the lock, then check `expected_hash` as usual, so an agent rarely sees this error.
  - Concurrent writes to *different* files serialize their `<1ms` SQLite `HEAD` commit cleanly with zero false conflicts.

### 5.4 External File System Edits
- A background file watcher (`notify`) monitors project directories. A changed project is scanned 5 seconds after the first change, and every 5 seconds while changes continue. Without changes, nothing is scanned.
- Within one scan, a deleted path + added path with the same frontmatter `id`, an identical `blob_hash`, or a matching frontmatter `confluence_page_id` is automatically detected as a **rename**, preserving `documents.id` and recording `change_kind = 'renamed'` with `old_path`.
- Any edits made outside the app (e.g., in an IDE) are captured as a single clean `external_fs` commit in the Merkle DAG and trigger incremental FTS5 + Ollama embedding re-indexing.
- Deleting a file outside the app also deletes its draft, which cannot be restored. A renamed file keeps its draft.

### 5.5 History & Revert UX
- **Project History**: Filterable by subproject and edit type (UI, Agent, External).
- **Commit & File Diff View**: Inspect all files changed in a commit or compare any two commits/versions side-by-side (unchanged subtrees skipped in O(1) via `tree_hash`).
- **One-Click Revert (Commit or Single File)**: Non-destructively restores either a whole commit or a single file's blob to disk and records a new revert commit in the DAG.

### 5.6 Editing a Draft Together
The user and agents can edit the same draft at the same time. The design follows operational transformation (OT) with the server as the central authority, as in Google Docs.

- **Changes, not full text**: the editor sends small changes, such as "insert this text at this position", with the draft version they are based on. Each accepted change increases `document_drafts.version`.
- **Server**: accepts a change only if it is based on the current version. Otherwise it rejects it, and the browser applies the changes it missed, shifts its own unsent changes and sends them again. The new text and version are stored in `document_drafts` before the server confirms the change, so a confirmed change survives a restart.
- **Browser**: CodeMirror 6 with `@codemirror/collab`, which does the shifting. The cursor stays in place, and undo covers only the user's own changes.
- **Agent edits**: `update_document(target: "draft")` finds `old_string` in the current draft and turns the edit into the same kind of change, on the server and under the same per-draft lock. It needs no `expected_hash`, because the hash changes while the user types and the exact match is the check. If the user changed that text, the edit fails and the agent reads the draft again.
- **Same spot**: if both write at the same position, both texts are kept and no conflict screen is shown.
- **Live edits**: while a draft has changes, a live edit of its document is rejected with `DRAFT_EXISTS`, so the agent edits the draft instead.
- **Receiving changes**: an open editor keeps one response stream open under `/api/*` and gets every change over it. It opens the stream with `fetch`, because `EventSource` cannot send the signature headers from section 4.2.
- **Reconnecting**: recent changes are kept in memory only. If the server no longer has the ones an editor missed, the editor compares its last confirmed text with the current draft and treats the difference as one change, so unsent text is not lost.
- **Positions**: count UTF-16 code units and one unit per line break, as CodeMirror does. The server converts them to its own text, which uses LF.
- **Save or discard while an editor is open**: agents may call `save_draft_to_live` while the user is editing. It requires the current `draft_hash`, so it fails if the user typed after the agent's last read. The open editor is told that the draft was saved or discarded. If it still has unsent changes, it keeps them and offers to start a new draft with them.

---

## 6. Hybrid Search (Full-Text + Semantic Vector)

All search ships in Phase 6, before the MCP server, so agents have it from the start.

### 6.1 Indexing Pipeline
On document create/update (or initial project scan):
1. Parse document structure (title, frontmatter/tags, headings hierarchy, links).
2. Split document into semantic/heading-aware **chunks** (preserving heading breadcrumbs like `Architecture > Auth > Token Refresh` and line/section offsets).
3. Update **SQLite FTS5** table immediately with chunk text, title, headings, tags, and path (BM25 ranking).
4. Compute **vector embeddings** via local **Ollama** (`POST /api/embed`, default `model: "embeddinggemma:300m"`, 768-dim float32 vectors):
   - **Config resolution**: If `<project>/config.yaml` defines an `embeddings` block, use that project-specific model/endpoint; otherwise fall back to the global `embeddings` config in root `<data_dir>/config.yaml`. The active `embedding_model` and `embedding_dim` are recorded in `project_parameters`.
   - Only embed modified chunks (skip unchanged chunks via `content_hash`).
   - Batch multiple chunks in a single Ollama `/api/embed` call for speed.
   - Format inputs using EmbeddingGemma's recommended prompts (`title: <doc title + heading> | text: <chunk>` for documents; `task: search result | query: <query>` for queries) to maximize retrieval accuracy. Other models get the text without these prompts.
   - Store vectors in SQLite via `sqlite-vec` (`chunks_vec` is created with the first answer from Ollama, when the dimensions are known). If Ollama is temporarily offline, mark chunks as `pending_embedding` so edits and FTS5 search continue uninterrupted and vectors backfill automatically once Ollama is reachable.
   - **Changing embedding models *(Low Priority)***: Switching a project's or global embedding model drops/recreates `chunks_vec` with the new vector dimensions, updates `project_parameters`, and re-embeds all chunks in the background while FTS5 search stays live. This never starts by itself: after a model changed in `config.yaml`, Phase 6 shows an error with a **Reindex** button. Phase 12 adds model switching in the Web UI.
5. The index compares `documents` with `search_documents` to find what has to be indexed, so it needs no list of changes. It can always be created again, so a damaged index never locks a project.

### 6.2 Query & Ranking Pipeline
1. Accept query + optional filters (`project`, `subproject`, `tags`, `path_prefix`, `confluence_synced`).
2. Run **FTS5 BM25** search and **vector cosine similarity** search in parallel.
3. Combine results using **Reciprocal Rank Fusion (RRF)** (or configurable hybrid weighting).
4. Return matched chunks with surrounding context, document metadata, section heading, line range, and relevance scores.

Semantic results below a minimum similarity are left out, so a query without any match returns nothing. While Ollama is unreachable, only the FTS5 search runs and its BM25 order is the result order.

### 6.3 Exact Text Search (`grep_documents`)
- Scans the live `.md` files on disk line by line with a regular expression (Rust `regex` crate). It needs no index, and it never searches drafts.
- It complements ranked search: use it for exact names, config keys and error messages.

---

## 7. Architecture & Interfaces

### 7.1 Single Local-Network Rust Server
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

**Installed server**: `make install` builds the release binary, copies it to `~/.local/bin`, and installs it as a background service: a launchd agent on macOS, a systemd user service on Linux. Its documents are in `~/cowrite` by default, and an update keeps the chosen data directory. `cowrite start` and `stop` also turn the start at login on and off. `cowrite restart` and `logs` complete the set. `make mcp` adds the server to Claude Code for all projects of the user. The [Phase 7 spec](phase-7/spec.md) (section 12) has the details.

### 7.2 MCP Server Surface (Streamable HTTP)
Exposed on the local server as `POST /mcp`, per the Streamable HTTP transport of MCP 2026-07-28. There is no authentication. By default only programs on the computer of the server may connect; `server.mcp_access: network` opens it to any client that can reach the server. A request with an `Origin` header is rejected. Older protocol versions from 2024-11-05 on work too. The [Phase 7 spec](phase-7/spec.md) has the details: a tool names a project or document by ID or path, a new draft is named by its draft ID or path, the author defaults to the name of the client, `save_draft_to_live` takes `base_blob_hash`, `batch_update_documents` takes a list of edits per document, and results are text. The server is stateless: it issues no session IDs, and `GET` and `DELETE` return `405`.

**Tool errors**: when a tool fails, the HTTP status stays `200` and the tool result has `isError: true`, because an agent reads tool results but may never see an HTTP status. The text is `<status> <CODE>: <what happened>. <next step>.`, with the same status numbers and codes as `/api/*`. Every `409` in this section means this format. Real HTTP error statuses are only for protocol errors, such as an unsupported MCP version.

```json
{
  "isError": true,
  "content": [{
    "type": "text",
    "text": "409 STALE_VERSION: the document changed since you read it. Read it again, then retry with the new hash."
  }]
}
```

**Output limits**: one call returns at most 50 KB of text. A cut or paged result says so and tells the agent how to get the rest, so that it never takes a partial result for the full one. Lists use `limit` and `cursor`, and return `next_cursor` while more items remain.

**Proposed MCP Tools:**
- **Projects & Discovery**
  - `list_projects` — list registered root projects and their subprojects.
  - `create_project` — create a new top-level project (`slug`, `name`, optional `default_confluence_profile`), atomically writing `<project>/config.yaml` and initializing `<project>/knowledge.db` (fails with `409 ALREADY_EXISTS` if the directory already exists).
  - `create_subproject` — create a subproject (including nested paths) inside an existing project with an optional display name in `<project>/config.yaml`.
  - `list_documents` — list/browse document tree within a project or subproject. Returns only ID, path and title per document, plus the total count. Paged with `limit` (default 100) and `cursor`.
- **Search & Read**
  - `search_knowledge` — ranked search over **live documents only** (drafts are never indexed/returned), with project/subproject and tag filters. Optional mode: `hybrid` (default), `keyword` or `semantic`. Returns the size of the document, and the `offset` and `limit` of each matched section for `read_document`, so the agent can read a small document whole and only that part of a large one. Includes `confluence_drift` flag on matched docs (from Phase 9).
  - `grep_documents` — find exact text or a regular expression in live documents. Takes `pattern`, optional `project` / `subproject`, `ignore_case` (default `false`) and `limit` (default 100 matches). Returns each document (ID, path, size) once with its line numbers and matching lines, and says when more matches exist.
  - `read_document` — accepts `target: "live" | "draft"` (default `"live"`). Default `"live"` returns the live document, metadata, tags, `hash` (`blob_hash`), `commit_hash`, and `confluence_drift` alert metadata (remote version/timestamp only—never returns remote Confluence body without a merge token). Explicit `target: "draft"` returns the document's current unpublished draft content, `draft_id`, `hash` (`draft_hash`), and `base_blob_hash` (or not-found if no draft exists).
    - **Partial reads**: optional `offset` (first line, 1-based) and `limit` (default 2000 lines). One call returns at most 50 KB; a single longer line is cut and marked. A document over 20 KB (about 7,000 tokens) is refused if both are missing, and the error lists its sections with the `offset` and `limit` of each. The result includes the total line count and, if text remains, the next `offset`. `hash` always covers the whole document.
    - **Line numbers**: count from the first line of the raw file, including frontmatter, and match `grep_documents` and `search_knowledge`. They are a prefix on each returned line, not part of the text, so they must not appear in `old_string`.
- **Write & Maintain**
  - `create_document` — create a new document (`target: "live" | "draft"`, default `"live"`) in a project/child path with summary/reason; returns the resulting `hash` (live creates a Merkle commit; draft creates an unpublished draft in SQLite and also returns its `draft_id`).
  - `update_document` — edit either **live** (`target: "live"`, default) or **draft** (`target: "draft"`), in the edit format below. Live edits **require `expected_hash`** (the live `blob_hash`) to reject stale or simultaneous writes with `409 STALE_VERSION` or `409 WRITE_IN_PROGRESS`, returns the new `hash`, records `author_name` and `change_summary`, is always allowed during drift, and never clears drift state. Draft edits need no `expected_hash`, work while the user edits the same draft (section 5.6), and also return the `draft_id`. A live edit is rejected with `DRAFT_EXISTS` while the document has a changed draft.
    - **Edit**: `old_string`, `new_string` and optional `replace_all` (default `false`), the format that coding agents already use to edit files. `old_string` must match the raw file text exactly, including frontmatter and whitespace; only line endings may differ, and the file is saved with LF. The call fails without changing anything if `old_string` is missing, or if it occurs more than once and `replace_all` is `false`. An empty `new_string` deletes the text. An empty `old_string` is allowed only when the document is empty.
    - **No full replacement**: the tool does not accept the whole document as `content`, so an agent cannot drop frontmatter by leaving it out. Only `create_document` takes full content. The first edit of a new draft applies to a copy of the live content.
  - `save_draft_to_live` — make a draft live, with the same steps as **Save to Live** in the Web UI (section 3.4): write the `.md`, promote linked attachments, delete unlinked ones, create one Merkle commit, and delete the draft. Takes `draft_id`, `expected_hash` (the `draft_hash`), `author_name` and `change_summary`, and returns the live `hash` and `commit_hash`. Rejects with `409 STALE_VERSION` if live changed since the draft's `base_blob_hash`; the agent then reads live, merges it into the draft with `update_document(target: "draft", base_blob_hash: <live hash>)`, and tries again. This changes only the local document and never publishes to Confluence.
  - `batch_update_documents` — atomically create/update/move/delete multiple live documents in a single Merkle commit (requires `expected_hash` for every updated, moved or deleted file; updates use the same edit format as `update_document`).
  - `move_document` / `delete_document` — reorganize or delete. Both **require `expected_hash`** (the live `blob_hash`) and reject a stale version, so an agent cannot move or delete a version it has not read (same-project moves preserve `documents.id` and are captured in tree diff; cross-project moves perform add-then-delete across isolated project databases; all changes remain recoverable from each project's DAG history).
- **Attachments & Images**
  - `list_attachments` — list images and file attachments linked to a document or project.
  - `read_attachment` — read attachment metadata and content (returns MCP image content for images so vision-capable agents can inspect diagrams/screenshots).
  - `add_attachment` — return the upload URL for a new image or file on a draft (`draft_id` required). The agent sends the file to that URL with HTTP `PUT` and gets the relative Markdown link in the response (see section 3.4); the tool does not accept base64 content.
- **History & Token-Gated Confluence Drift Resolution**
  - `get_document_history` / `get_project_history` — list commits, newest first, with hash, author, date, summary and changed paths, but no diffs. Paged with `limit` (default 20) and `cursor` (the last commit hash, so new commits do not shift the pages). With `commit_hash`, return the diff of that commit instead, optionally for one file.
  - `get_confluence_sync_status` — check drift/sync state metadata (informs agent to notify the user if drifted; never exposes remote body or allows publishing).
  - `get_confluence_drift` — **requires a valid `merge_token`**; the first call claims the token and also returns a `merge_handle`, which later calls must send. By default, returns two diffs: `base` to `latest_remote` (changes in Confluence) and `base` to `local` (changes here). With `version: "base" | "latest_remote"`, returns that full CFM text instead, with `offset` and `limit` as in `read_document`; the local text is available through `read_document`.
  - `resolve_confluence_drift` — **requires the same `merge_token` and its `merge_handle`**; validates the handle, revocation/expiry, and remote version match, then advances baseline, clears drift, logs audit entry, and consumes the token.

### 7.3 Web UI Features
- **Single-User Password Login & Vault Controls**: First-run master password setup, password-only login screen, change password (re-wraps vault key), manual **"Lock Vault"** button, and Confluence profile credential management (encrypts email & API token into `config.yaml`).
- **Breadcrumbs**: Shown above the page title on every project page, linking to the project and every parent subproject by display name.
- **Visible errors**: A failed action shows its error in its own form, or as a toast that closes by itself if it has no form (from Phase 2; Phase 1 shows it at the top of the page).
- **Project & Child Tree Sidebar**: Switch discovered projects, browse parent + subproject trees, drag items to reorder them (saved in `_index.md`), drag documents and subprojects onto a project or subproject to move them there (a subproject keeps its IDs within a project; in another project everything gets new IDs and the source folder goes to `.trash/`), create/configure projects and subprojects via UI (writes `<project>/config.yaml` atomically).
- **Project Health & Error Banner**: Surfaces invalid directories (missing `config.yaml`, YAML parse errors, broken subproject paths, corrupted `knowledge.db`) with exact error messages and one-click recovery actions.
- **Document Page Modes (2-Level Switcher: Source -> Live / Draft)**:
  - **Primary Mode**: **Local Mode** (default) <-> **Confluence Mode** (available on Confluence-linked pages).
  - **Local Mode**:
    - **Live (Default View)**: Clean read-only rendered Confluence-Flavored Markdown view (with Confluence macro/panel rendering), metadata/tags, backlinks, Confluence sync badge, inline title rename, a **"Move"** modal popup (project selector at top, navigable file-picker directory list below, **Move File** / **Cancel** footer for same-project and cross-project moves), an **"Edit"** button, and a banner if an unpublished local draft exists (*"Draft available — Resume Editing"*).
    - **Draft / Editor (Distinct Editor View)**: Dedicated Markdown editor (CodeMirror 6, shared live with agents, see section 5.6) with 3 switchable view modes (**Code Only**, **Side by Side**, **Preview**) + server-rendered HTMX live preview (`POST /api/preview`, sharing the exact same Rust CFM renderer as View Mode) + frontmatter/tag editor + drag-and-drop / paste image upload. Auto-saves work-in-progress to `document_drafts` (invisible to MCP and Local Live view); includes **"Save to Live"** (writes `.md` to disk, creates Merkle commit, re-indexes, returns to Local Live; warns with diff if live changed since `base_blob_hash`) and **"Discard Draft"**.
  - **Confluence Mode** *(on Confluence-linked pages; always diffs against **Local Live**)*:
    - **Live**: Read-only Confluence-styled preview of the latest cached live Confluence page (`status=current`), with remote version/last-checked timestamp and optional diff vs. **Local Live**.
    - **Draft**: Read-only Confluence-styled preview of the latest cached unpublished Confluence draft (`status=draft`, if one exists), with version/timestamp and optional diff vs. **Local Live**.
- **Hybrid Search Bar**: Instant search across a project (and its children) with scope filters and highlighted snippets.
- **History Panel**:
  - Project history with a colored edit type label on each commit.
  - Commit & per-file diff viewer with one-click revert (whole commit or single file).
- **Confluence Panel (Per Document & Project Overview)**:
  - Paste a Confluence Cloud page URL to import/link a single page into a project or subproject.
  - Trigger manual drift check (alongside 30-min background polling) and view active drift alerts.
  - Inspect 3-way diffs (`base` / `local_live` / `latest_remote`), resolve manually, or **generate / copy prompt / revoke** single-agent merge tokens (showing bound agent & status).
  - Preview generated Confluence Storage XHTML diff (from **Local Live**) and **Publish as Draft** or **Publish Live** (blocked while drift is unresolved).
- **Theme Switcher & Custom Theme Manager**:
  - Switch between built-in themes (**Light**, **Dark**, **System**) and user-defined custom themes stored in `<data_dir>/themes/*.yaml`, with a global default in root `config.yaml` and optional per-browser preference.
  - Create, duplicate, edit (color pickers, typography/radius tokens, and instant live preview), import/export (`.yaml`), and delete custom themes built on strictly validated CSS custom properties inheriting from `light` or `dark` base themes.

---

## 8. Proposed SQLite Schema (Per Root Project)

All tables in 8.1 to 8.3 live inside `<project>/knowledge.db` (WAL mode). The only other database is `<data_dir>/global.db` (8.4). No explicit SQLite `FOREIGN KEY` constraints are enforced—logical table references are documented in the **Notes** column and managed in application code. Every regular table includes `created_at` and `updated_at` (ISO-8601 UTC timestamps).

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
| `search_documents` | Hybrid Search | Which version of each document is in the search index |
| `chunks` | Hybrid Search | Heading-aware document chunks and embedding backfill state |
| `chunks_fts` | Hybrid Search | SQLite FTS5 virtual table for BM25 keyword search |
| `chunks_vec` | Hybrid Search | `sqlite-vec` virtual table storing 768-dim `embeddinggemma:300m` vectors |
| `confluence_pages` | Confluence | Linked Confluence Cloud page metadata, sync state, and AEAD-encrypted Live/Draft snapshots |
| `confluence_attachments` | Confluence | AEAD-encrypted cached remote Confluence Live & Draft attachments for Confluence Mode previews |
| `merge_tokens` | Confluence | HMAC-indexed, AEAD-encrypted single-agent revocable drift merge tokens |

### 8.2 Detailed Table Schemas
The Confluence tables below were a first design. The real ones are in the [Phase 9 spec](phase-9/spec.md), section 5.2.

#### `project_parameters`
| Column | Type | Keys / Constraints | Notes |
| --- | --- | --- | --- |
| `key` | `TEXT` | `PRIMARY KEY` | e.g., `schema_version`, `search_index_version`, `embedding_model`, `embedding_dim` |
| `value` | `TEXT` | `NOT NULL` | String/JSON value |
| `created_at` | `TEXT` | `NOT NULL` | ISO-8601 UTC timestamp |
| `updated_at` | `TEXT` | `NOT NULL` | ISO-8601 UTC timestamp |

#### `subprojects`
| Column | Type | Keys / Constraints | Notes |
| --- | --- | --- | --- |
| `id` | `TEXT` | `PRIMARY KEY` | Stable UUID, used in URLs and the API. A rebuilt `knowledge.db` gets new ones, because the ID is stored only there |
| `parent_id` | `TEXT` | `NULL` | Ref: `subprojects.id` — `NULL` for top-level subprojects, set for nested subprojects |
| `name` | `TEXT` | `NOT NULL` | Display name (from `config.yaml` override or folder name) |
| `relative_path` | `TEXT` | `NOT NULL UNIQUE` | Relative folder path inside `<project>/` (every non-`_assets` subfolder is a subproject) |
| `created_at` | `TEXT` | `NOT NULL` | ISO-8601 UTC timestamp |
| `updated_at` | `TEXT` | `NOT NULL` | ISO-8601 UTC timestamp |

#### `documents`
| Column | Type | Keys / Constraints | Notes |
| --- | --- | --- | --- |
| `id` | `TEXT` | `PRIMARY KEY` | Stable UUID. Documents created in the app also store it as `id` in frontmatter, so it survives a rebuild |
| `subproject_id` | `TEXT` | `NULL` | Ref: `subprojects.id` — `NULL` for root project docs, set for subproject docs |
| `rel_path` | `TEXT` | `NOT NULL UNIQUE` | Path relative to project root (e.g., `billing-service/invoicing.md`) |
| `title` | `TEXT` | `NOT NULL` | Parsed from frontmatter `title` / filename stem |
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
| `draft_hash` | `TEXT` | `NOT NULL` | BLAKE3 of `content` (used as `expected_hash` by `save_draft_to_live`) |
| `version` | `INTEGER` | `NOT NULL` | Increases with every accepted change (section 5.6) |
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

#### `search_documents`
| Column | Type | Keys / Constraints | Notes |
| --- | --- | --- | --- |
| `document_id` | `TEXT` | `PRIMARY KEY` | Ref: `documents.id` |
| `blob_hash` | `TEXT` | `NOT NULL` | Indexed version. The document is indexed again if it differs from `documents.blob_hash` |
| `rel_path` | `TEXT` | `NOT NULL` | Indexed path. The document is indexed again if it differs from `documents.rel_path` |
| `created_at` | `TEXT` | `NOT NULL` | ISO-8601 UTC timestamp |
| `updated_at` | `TEXT` | `NOT NULL` | ISO-8601 UTC timestamp |

#### `chunks`
| Column | Type | Keys / Constraints | Notes |
| --- | --- | --- | --- |
| `id` | `INTEGER` | `PRIMARY KEY AUTOINCREMENT` | Shared key with `chunks_fts` and `chunks_vec` |
| `document_id` | `TEXT` | `NOT NULL` | Ref: `documents.id` — source live document |
| `chunk_index` | `INTEGER` | `NOT NULL` | Order within document |
| `heading_path` | `TEXT` | `NOT NULL` | Breadcrumb (e.g., `Architecture > Auth > Tokens`) |
| `heading_id` | `TEXT` | `NULL` | Anchor of the heading in the rendered page (`NULL` before the first heading) |
| `content` | `TEXT` | `NOT NULL` | Chunk text |
| `content_hash` | `TEXT` | `NOT NULL` | BLAKE3 of the text sent to Ollama, including title and headings (skips re-embedding unchanged chunks) |
| `start_line` | `INTEGER` | `NOT NULL` | 1-based start line in `.md` |
| `end_line` | `INTEGER` | `NOT NULL` | 1-based end line in `.md` |
| `embedding_status` | `TEXT` | `NOT NULL` | `'ready'` \| `'pending_embedding'` (for offline Ollama backfill) \| `'failed'` (Ollama rejected this chunk) |
| `created_at` | `TEXT` | `NOT NULL` | ISO-8601 UTC timestamp |
| `updated_at` | `TEXT` | `NOT NULL` | ISO-8601 UTC timestamp |

#### `chunks_fts` *(Virtual Table — `FTS5`)*
| Column | Type | Keys / Constraints | Notes |
| --- | --- | --- | --- |
| `rowid` | `INTEGER` | — | Ref: `chunks.id` — join key back to `chunks` / `documents` (an `UNINDEXED` column could not be looked up quickly) |
| `title` | `TEXT` | Full-text indexed | Document title |
| `heading_path` | `TEXT` | Full-text indexed | Section heading breadcrumb |
| `tags` | `TEXT` | Full-text indexed | Space-delimited document tags |
| `rel_path` | `TEXT` | Full-text indexed | Document path |
| `content` | `TEXT` | Full-text indexed | Chunk text (BM25 ranked) |

#### `chunks_vec` *(Virtual Table — `sqlite-vec` `vec0`)*
| Column | Type | Keys / Constraints | Notes |
| --- | --- | --- | --- |
| `chunk_id` | `INTEGER` | `PRIMARY KEY` | Ref: `chunks.id` |
| `embedding` | `FLOAT[768]` | `NOT NULL` | `embeddinggemma:300m` float32 vector (cosine distance). Other models can have other dimensions |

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
| `payload_enc` | `BLOB` | `NOT NULL` | AEAD blob (`merge_handle_mac`, `bound_agent_name` as reported by the client, scope metadata) |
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
| `documents` | `idx_documents_blob_hash` | `(blob_hash)` | Fast external FS rename matching by identical `blob_hash` (used after matching by frontmatter `id`) |
| `documents` | `idx_documents_updated_at` | `(updated_at DESC)` | Recently modified documents feed |
| `document_drafts` | `idx_document_drafts_subproject_id` | `(subproject_id)` | List unpublished drafts per subproject |
| `attachments` | `idx_attachments_document_id` | `(document_id)` | List active live attachments for a document |
| `attachments` | `idx_attachments_draft_id` | `(draft_id) WHERE draft_id IS NOT NULL` | Fast Draft -> Live promotion and Discard Draft cleanup |
| `attachments` | `idx_attachments_blob_hash` | `(blob_hash)` | Reference checks before removing unused `_assets/` files |
| `blobs` | `idx_blobs_base_hash` | `(base_hash) WHERE base_hash IS NOT NULL` | Inspect reverse-diff chains / integrity checks |
| `commits` | `idx_commits_created_at` | `(created_at DESC)` | Chronological project activity / commit feed |
| `commit_changes` | `idx_commit_changes_document_id` | `(document_id, commit_hash)` | O(1) full document history across renames |
| `commit_changes` | `idx_commit_changes_path` | `(path, commit_hash)` | History lookup by path (including deleted docs) |
| `chunks` | `idx_chunks_document_order` | `(document_id, chunk_index)` | Fetch/replace all chunks for a document in section order |
| `chunks` | `idx_chunks_content_hash` | `(content_hash)` | Copy the embedding of an identical chunk |
| `chunks` | `idx_chunks_pending_embedding` | `(id) WHERE embedding_status = 'pending_embedding'` | Fast background embedding backfill when Ollama comes online |
| `confluence_pages` | `idx_confluence_pages_sync_status` | `(sync_status)` | Instant drifted/diverged alert badge & filter |
| `confluence_pages` | `idx_confluence_pages_last_checked` | `(last_checked_at)` | 30-min background poller selecting pages due for refresh |
| `confluence_attachments` | `idx_confluence_attachments_doc_state` | `UNIQUE (document_id, remote_state, filename)` | Resolve `<ri:attachment>` in Confluence Mode (Live/Draft) & prevent duplicates |
| `merge_tokens` | `idx_merge_tokens_doc_status` | `(document_id, status)` | List active/revokable merge tokens per document in Web UI |
| `merge_tokens` | `idx_merge_tokens_active_expires` | `(expires_at) WHERE status = 'active'` | Fast expiry sweep for active tokens |

### 8.4 Global Database (`<data_dir>/global.db`)

#### `projects`
| Column | Type | Keys / Constraints | Notes |
| --- | --- | --- | --- |
| `id` | `TEXT` | `PRIMARY KEY` | Stable UUID, used in URLs and the API |
| `slug` | `TEXT` | `NOT NULL UNIQUE` | Project folder name under `<data_dir>/` |
| `name` | `TEXT` | `NOT NULL` | Display name, copied from `<project>/config.yaml` |
| `created_at` | `TEXT` | `NOT NULL` | ISO-8601 UTC timestamp |
| `updated_at` | `TEXT` | `NOT NULL` | ISO-8601 UTC timestamp |

---

## 9. Candidate Rust Tech Stack

- **HTTP Server**: `axum` + `tokio` (single LAN HTTP listener serving Web UI + `/mcp`)
- **Config Store (YAML)**: `serde` + `serde-saphyr` (pure Rust, rich YAML error diagnostics)
- **Timestamps**: `jiff` (ISO-8601 / RFC 3339 UTC timestamps)
- **Auth, Signing & Encryption**:
  - Server (Rust): `argon2` (KDF), `chacha20poly1305` or `aes-gcm` (AEAD envelope encryption), `ed25519-dalek` (browser request signature verification), keyed `blake3` (token MAC), `zeroize`, `rand`
  - Browser (TypeScript): `@noble/curves` (Ed25519), `@noble/ciphers` (XChaCha20-Poly1305), `@noble/hashes` (bundled via `esbuild`; works over plain HTTP on LAN IPs)
- **Outbound HTTP**: `reqwest` (standard Confluence Cloud HTTPS API & local Ollama `/api/embed`)
- **MCP**: `rmcp` 3.x (official Rust MCP SDK with Streamable HTTP transport; supports MCP 2026-07-28)
- **Database & Hybrid Search**: `rusqlite` (bundled SQLite + FTS5) + `sqlite-vec`
- **Exact Text Search**: `regex` (`grep_documents`)
- **Embeddings**: Local Ollama (`embeddinggemma:300m`) called via `reqwest` (`/api/embed`)
- **File Watching**: `notify`
- **Markdown / Confluence Conversion**: `pulldown-cmark` + `quick-xml` for lossless XHTML <-> Markdown conversion
- **Hashing, Diffing & Compression**: `blake3` (Merkle DAG content addressing), `diffy` / `similar` (deterministic unified diffs & patching), `zstd` (blob compression)
- **Web UI (Server-Rendered + HTMX + TS/SCSS)**:
  - `maud` (compile-time checked HTML-in-Rust macros with `axum` `IntoResponse` support) + **HTMX v2** (`htmx.org` `^2`).
  - Frontend assets authored in **TypeScript** and **SCSS** under `frontend/`, managed exclusively with **`pnpm`** (not `npm`), compiled/minified/watched with **`esbuild` CLI** + **Dart `sass` CLI** (type-checked via `tsc --noEmit`) into `static/dist/{app.js,app.css}` plus one bundle per page in `static/dist/pages/`, and embedded into the single Rust binary via `rust-embed` (zero runtime Node or CDN dependency).
  - TypeScript client bundle hooks `htmx:beforeSend` (the final address and body do not exist earlier) to automatically sign every `/api/*` HTMX request with the in-memory Ed25519 key (`@noble/curves` + `@noble/ciphers` + `@noble/hashes`).
  - `axum::extract::Multipart` for image/attachment uploads.
  - Draft editor: CodeMirror 6 (`@codemirror/state`, `view`, `commands`, `lang-markdown`, `collab`). None of these packages is deprecated on npm (checked on 2026-12-27). Their GitHub repositories are archived only because development moved to `code.haverbeke.berlin/codemirror`.

---

## 10. Implementation Phases & Milestones

Implementation is broken into **14 incremental phases**, designed so **Phase 1 ships the foundational Web UI right away**—allowing every subsequent phase's work to be reviewed and tested directly through the browser UI.

| Phase | Focus | Primary Milestone |
| --- | --- | --- |
| **Phase 1** | Core Storage, Discovery & Base Web UI | Working Maud + HTMX Web UI with `<data_dir>` discovery, manual-fix file/error diagnostics, SQLite indexing, standard GFM rendering, and direct live `.md` CRUD. |
| **Phase 2** | Automated Project Health Recovery | One-click Web UI recovery actions to initialize missing `config.yaml`, rebuild corrupted `knowledge.db`, and reconcile missing subproject folders. Projects and subprojects can be deleted. |
| **Phase 3** | Merkle DAG History, Concurrency, Drafts & Attachments | Full Local Live vs. Draft editing, `_assets/` uploads, `expected_hash` + `try_lock` concurrency, and Web UI history/diff/revert powered by the BLAKE3 Merkle DAG. |
| **Phase 4** | File Watcher | `notify` watcher with a scan every 5 seconds while files change captures external IDE edits, folder changes, and content-identical renames as `external_fs` commits visible live in the Web UI. |
| **Phase 5** | Auth, Request Signing & Vault Encryption | Single-user browser login, Argon2id vault encryption, encrypted Confluence credential settings, and per-request Ed25519 signing protecting all `/api/*` routes. |
| **Phase 6** | Text & Hybrid Search | Web UI Search Bar with FTS5 keyword search, Ollama `sqlite-vec` semantic search and hybrid ranking (RRF), plus exact text search, with incremental re-indexing and offline backfill. |
| **Phase 7** | MCP Server (Streamable HTTP) | Concurrent AI agents connect to `/mcp` for project/subproject creation & discovery, text and hybrid search, Live/Draft read/write with `expected_hash`, attachments, and history—all reviewable in the Web UI. |
| **Phase 8** | Confluence-Flavored Markdown (CFM) Renderer | Web UI Live View and live editor preview render all CFM extensions (panels, expands, status/Jira/mention/TOC macros, image captions, complex HTML tables, `confluence-xml` blocks) with Confluence-like styling. |
| **Phase 8.5** | Mermaid Diagram Rendering | ` ```mermaid ` blocks render as diagrams in Web UI Live View and live editor preview, fully offline. |
| **Phase 9** | Confluence Cloud Sync, Drift & Publishing | Lossless CFM <-> Storage XHTML sync, encrypted Live/Draft drift polling, Confluence Mode previews, 3-way diff, single-agent merge tokens, and Draft/Live publishing in the Web UI. |
| **Phase 10** | Performance: Partial Page Rendering & Sidebar Refresh | Navigation re-renders only the page content; the sidebar loads separately and refreshes on rescan and after in-app changes. |
| **Phase 11** | Custom Web UI Themes | Built-in Light/Dark/System themes plus validated custom CSS-token themes in `<data_dir>/themes/` with a live Web UI Theme Editor, YAML import/export, and zero-FOUC switching. |
| **Phase 12** | Embedding Model Switching *(Low Priority)* | Zero-downtime global or per-project embedding model changes from Web UI/config with live `chunks_vec` migration and background re-embedding status. |
| **Phase 13** | Symlink Handling *(Last / Low Priority)* | Symlinks in the data directory are reported with a clear reason instead of being skipped silently or causing unclear errors. |

---

### Phase 1: Core Storage, Discovery & Base Web UI
**What it does:**
- **Single data directory & YAML config**: Parse, validate, and atomically write (temp-file + rename) root `<data_dir>/config.yaml` and per-project `<project>/config.yaml` (preserving optional future `auth`, `embeddings`, and `confluence` blocks).
- **Project/subproject discovery & manual-recovery diagnostics**: Scan `<data_dir>/` for projects and recursively sync all non-`_assets/` subdirectories into `subprojects`; detect broken states (missing/invalid `config.yaml`, unknown Confluence profile ref, missing subproject folder, corrupted `knowledge.db`) and report **which file/directory has the issue and the exact error** so the user can fix it manually on disk (automated recovery is added in Phase 2).
- **Per-project SQLite initialization**: Open `<project>/knowledge.db` in WAL mode with incremental schema migrations creating Phase 1 tables (`project_parameters`, `subprojects`, `documents`), plus `<data_dir>/global.db` for project UUIDs.
- **Live `.md` document CRUD & frontmatter**: Create, read, update, move/rename within a project (preserving `documents.id`), move across projects (add-then-delete), and delete live `.md` files on disk; parse YAML frontmatter (`id`, `title`, `tags`, `created_at`, `updated_at`) with filename title fallback and no hidden comments, change only the related frontmatter lines on save, and sync frontmatter edited outside the app.
- **Foundational Web UI (Maud + HTMX + TS/SCSS)**: Single Axum HTTP server rendering compile-time HTML in Rust via `maud` alongside TypeScript/SCSS/HTMX bundles built via `pnpm` (`esbuild` + `sass`) and embedded via `rust-embed`:
  - Project & nested subproject tree sidebar with drag-to-reorder (`_index.md`), breadcrumbs through every parent subproject, plus UI-driven project/subproject creation, renaming, and config editing.
  - **Project Health & Error Banner** listing affected file/folder paths and exact validation/DB error messages for manual resolution (plus a refresh/rescan trigger).
  - **Standard GFM renderer** (`pulldown-cmark`, with visible HTML-escaped comment text—full CFM macro/panel rendering is added in Phase 8) powering **Local Live View** and a basic direct live Markdown editor with 3 view modes (**Code Only**, **Side by Side**, **Preview**) and HTMX live preview (`POST /api/preview`).

**Milestone:**
- Opening the Web UI in a browser displays all discovered projects, nested subprojects, and clear file-level diagnostics for any broken config/folder/DB so the user can fix them manually, and lets the user create/configure projects and subprojects, browse GFM-rendered docs, and create/edit/rename/move (within or across projects via the Move File popup directory picker)/delete live `.md` files directly from the UI—establishing the visual shell for reviewing all later phases.

---

### Phase 2: Automated Project Health Recovery
**What it does:**
- **One-click `config.yaml` initialization**: Add a Web UI quick action on directories missing `<project>/config.yaml` to generate a valid default `config.yaml` atomically and immediately load the project.
- **One-click `knowledge.db` rebuild**: Add a Web UI quick action for corrupted `<project>/knowledge.db` files to safely recreate the database from `<project>/config.yaml` and disk `.md` files (re-syncing `subprojects` and `documents`, keeping document IDs found in frontmatter and all IDs still readable in the damaged database, and providing the rebuild hook that later phases extend for Merkle DAG initialization and search re-indexing).
- **Broken subproject reconciliation**: Add quick actions on missing configured subprojects to either recreate the folder on disk or remove the stale entry from `<project>/config.yaml`.
- **Delete projects and subprojects**: Add delete buttons that move the folder to `<data_dir>/.trash/`, where it can be restored by hand for 30 days before it is permanently deleted.
- **Toasts**: Show every failed request that has no form as a toast.

**Milestone:**
- Users can recover uninitialized project folders, corrupted `knowledge.db` databases, and missing subproject references with one click directly from the Web UI Project Health banner—without manually editing YAML files or deleting SQLite files on disk.

---

### Phase 3: Merkle DAG History, Concurrency, Drafts & Attachments
**What it does:**
- **BLAKE3 Merkle DAG & revert**: Add DAG tables (`blobs`, `trees`, `commits`, `refs`, `commit_changes`) with `zstd` + `reverse_diff` text storage (~20-edit snapshot keyframes and write-time hash verification), binary `snapshot` support, structural-sharing `trees`, O(1) rename-spanning file history, subtree-skipping commit diffs, atomic multi-file batch operations, and non-destructive commit/single-file revert (also hooking initial DAG creation into Phase 2's `knowledge.db` rebuild flow).
- **Two-layer concurrency control**: Optimistic locking (`expected_hash` / `expected_commit_hash` -> `409 Conflict (STALE_VERSION)`), non-blocking per-file `Mutex::try_lock()` (`409 Conflict (WRITE_IN_PROGRESS)`), and serialized `<1ms` per-project `HEAD` commits.
- **Local Live vs. Draft Editor (`document_drafts`)**: Upgrade the Web UI editor to the dedicated **Draft / Editor Mode**—auto-saving work-in-progress to `document_drafts` in SQLite (invisible to search and default MCP reads), adding the *"Draft available — Resume Editing"* banner on Live View, **"Save to Live"** (with `base_blob_hash` conflict diff warning), and **"Discard Draft"**.
- **Shared draft editing (OT)**: Replace the Phase 1 `<textarea>` with CodeMirror 6 and `@codemirror/collab`, send versioned changes instead of full text, and stream changes to open editors (section 5.6). Agent edits join in Phase 7; until then, two browser tabs can test it.
- **Attachments & images (`attachments` + `_assets/`)**: Drag-and-drop & clipboard paste (`Cmd/Ctrl+V`) uploads (`axum::extract::Multipart`) into `<project>/_assets/<doc-slug>/<short-id>-<filename>`, atomic Draft -> Live asset promotion into `blobs` (`compression = 'none'` for already-compressed formats), abandoned/discarded draft cleanup, and historical/reverted asset restoration from `blobs`.
- **Web UI Review & History panel**: Filterable commit history (subproject, edit type), side-by-side commit & per-file diff viewer, and one-click whole-commit or single-file revert.

**Milestone:**
- Directly in the Web UI, the user can edit safely in Draft Mode with live preview and image/file uploads, promote or discard drafts with clean `_assets/` lifecycle and conflict checks, browse the project history and side-by-side commit/file diffs, and one-click revert whole commits or individual files (including restored `_assets/`).

---

### Phase 4: File Watcher
**What it does:**
- **Filesystem watcher (`notify`)**: Monitor `<data_dir>` and project directories and scan each changed project every 5 seconds while changes continue, ignoring hidden files/dirs and `knowledge.db*`.
- **External `.md` change & rename detection**: Capture external IDE/filesystem creates, edits, and deletions, automatically pairing deleted + added files with the same frontmatter `id`, identical `blob_hash`, or matching frontmatter `confluence_page_id` as **renames** that preserve `documents.id`. A deleted file also deletes its draft.
- **Project/subproject & config live sync**: Automatically sync newly created/removed subproject folders and refresh project health diagnostics when `<project>/config.yaml` or project directories change on disk.
- **Merkle DAG commits & re-index hook**: Record the external changes of each scan as clean `external_fs` commits in the Merkle DAG (and expose a post-commit hook that Phase 6 connects to incremental FTS5 + embedding re-indexing).

**Milestone:**
- Editing, creating, deleting, or renaming `.md` files or subprojects externally in an IDE automatically updates the Web UI sidebar/view and records clean `external_fs` commits (preserving document history across renames) in the Web UI History panel.

---

### Phase 5: Auth, Request Signing & Vault Encryption
**What it does:**
- **First-run setup & persistent single-user login**: First-run master password setup screen, password-only login UI with brute-force rate limiting / exponential backoff, persistent browser login across tab closes until explicit **Logout**, plus Web UI settings for **Change Password** (re-wrapping only the vault key), **"Lock Vault"**, and Confluence profile credential management.
- **Envelope encryption (Argon2id + AEAD)**: Derive a 256-bit KEK from the master password (`Argon2id` + salt/params in root `config.yaml`) to wrap/unwrap the random 256-bit Master Vault Key (`auth.vault_key_enc`), kept in server RAM only and `zeroize`d on lock/shutdown; AEAD-encrypt Confluence credentials (`email_enc`, `api_token_enc`) in root `config.yaml` with record-bound AAD.
- **Split-key browser Ed25519 request signing**: On login, enroll a browser-generated Ed25519 keypair (`@noble/curves` + `@noble/ciphers` + `@noble/hashes`, working over plain HTTP on LAN IPs), store `private_key` encrypted with per-session `wrap_key` in `IndexedDB` (decrypted in JS RAM only), silently restore on tab reopen via cookie-only `POST /api/auth/session-key` (matching `Origin`, `Cache-Control: no-store`), and hook `htmx:beforeSend` to automatically sign every `/api/*` request.
- **Server-side verification middleware & lock state**: Validate session cookie, `Origin`/`Sec-Fetch-Site`, `X-Key-Id`, `X-Timestamp` (±30s skew), `X-Nonce` (60s in-memory dedup cache), `X-Content-SHA256`, and `X-Signature` (`ed25519-dalek`) on **every `/api/*` request** (reads and writes), cleanly separating unlocked vs. locked runtime behavior for safe LAN hosting.

**Milestone:**
- Opening the Web UI on first run walks through master password setup; authenticated browsers stay logged in seamlessly across tab reopens without password re-prompts until Logout/Lock; Confluence credentials can be saved encrypted via Web UI settings; and any unsigned, replayed, or cookie-only `curl` request to `/api/*` fails (`401` without a session, otherwise `403`).

---

### Phase 6: Text & Hybrid Search
**What it does:**
- **Heading-aware chunking & SQLite FTS5**: Split live documents into heading-aware chunks (`chunks`) with heading breadcrumbs, line offsets, and `content_hash`, and index immediately into `chunks_fts` for BM25 keyword search. Re-index incrementally on live document writes, watcher changes, and Phase 2's `knowledge.db` rebuild; existing documents are indexed on the first start.
- **Exact text search**: `grep_documents` engine function (section 6.3), also a mode of the Search Bar, exposed as an MCP tool in Phase 7.
- **Ollama semantic embeddings (`sqlite-vec`)**: Batch-embed modified chunks via local Ollama (`POST /api/embed`, default `embeddinggemma:300m`, 768-dim vectors) using EmbeddingGemma document/query prompts, store vectors in `chunks_vec`, honor per-project `config.yaml` embedding overrides with root fallback, and record active `embedding_model` / `embedding_dim` in `project_parameters`.
- **Offline Ollama resilience**: Mark unembedded chunks as `pending_embedding` when Ollama is unreachable so edits and FTS5 search continue uninterrupted, with automatic background backfill (and status visibility in the Web UI, including a dismissible banner) once Ollama returns.
- **Hybrid RRF query pipeline**: Execute FTS5 BM25 and `sqlite-vec` cosine similarity in parallel, combine with **Reciprocal Rank Fusion (RRF)**, and support mode (`hybrid` | `keyword` | `semantic`) plus filters (`project`, `subproject`, `tags`, `path_prefix`; Phase 9 adds `confluence_synced`).
- **Web UI Search Bar**: A search dialog on every page (`Cmd/Ctrl+K`) with instant search in all modes, highlighted section snippets and scope filters. Phase 7 exposes the same search to agents as `search_knowledge`.
- **Layout**: A breadcrumb that stays visible while scrolling, and a left sidebar that does not scroll with the page.

**Milestone:**
- Users can run fast hybrid, keyword, and semantic search with highlighted section snippets and scope filters across projects and subprojects, in the Web UI Search Bar, with live incremental re-indexing on UI and IDE edits and graceful FTS5 fallback + automatic vector backfill when Ollama goes offline/online.

---

### Phase 7: MCP Server (Streamable HTTP)
**What it does:**
- **Streamable HTTP `/mcp` server (`rmcp`)**: Hosted on the same Axum LAN server (`http://<LAN>:6900/mcp`) as a stateless, POST-only endpoint for concurrent multi-agent connections, with strict route isolation (never exposing login, vault unlock, `/api/auth/session-key`, merge-token minting, or Confluence publish endpoints).
- **Project, discovery & read tools**: `list_projects`, `create_project`, `create_subproject`, `list_documents`, `search_knowledge` (hybrid, keyword and semantic search from Phase 6), `grep_documents`, and `read_document(target: "live" | "draft")` with `offset` / `limit`, returning unified `hash` (`blob_hash` or `draft_hash`) and `commit_hash` *(Confluence drift metadata & tools are added in Phase 9)*.
- **Write & maintenance tools**: `create_document` and `update_document` (exact `old_string` / `new_string` edits only, no full replacement) supporting `target: "live" | "draft"`, with mandatory `expected_hash` for live edits (`409 STALE_VERSION` on stale writes) and draft edits that join the user's open editor (section 5.6), `save_draft_to_live`, `batch_update_documents`, `move_document`, and `delete_document` (also with mandatory `expected_hash`) — all recording `author_name` and `change_summary`.
- **Output limits**: At most 50 KB per call, paging for `list_documents` and the history tools, and commit diffs only on request (section 7.2).
- **Readable tool errors**: Failed tools return `isError: true` with status number, code and next step in the text (section 7.2), and wait up to 1 second before `WRITE_IN_PROGRESS`.
- **Attachment & history tools**: `list_attachments`, `read_attachment` (returning MCP image content for vision-capable agents), `add_attachment` (returning the upload URL, served at `PUT <mcp_path>/attachments/<project_id>/<draft_id>/<filename>`; drafts only), `get_document_history`, and `get_project_history`.
- **Vault-locked compatibility**: Local project/subproject creation, discovery, read, and write MCP tools continue functioning cleanly even when the vault is locked.
- **Installation & background service**: `make install`, the commands `cowrite start`, `stop`, `restart` and `logs`, and `make mcp` to connect Claude Code (section 7.1), so that agents can always reach the server.

**Milestone:**
- Multiple AI agents connect concurrently over Streamable HTTP (`/mcp`) to create or discover projects/subprojects and documents, search them, inspect images, read and write Live documents or Drafts with strict `expected_hash` concurrency safety, and query history—while the user can review every agent edit (with `agent` attribution, side-by-side diffs and one-click revert) and every agent-created draft directly in the Web UI.

---

### Phase 8: Confluence-Flavored Markdown (CFM) Renderer
**What it does:**
- **Structured Confluence directives**: Extend the Rust Markdown renderer with Confluence-styled rendering for panel blocks (`:::info`, `:::note`, `:::success`, `:::warning`, `:::error`, `:::tip`) and collapsible `:::expand[Title] ... :::` blocks.
- **Inline macros & TOC**: Render status badges (`:status[APPROVED]{color=green}`), Jira issue badges (`:jira[KEY-123]`), mentions (`:mention[@Name]{id=ACCOUNT_ID}`), and auto-generated table of contents (`::toc`) derived from document headings. Show image titles as captions.
- **Lossless fallback block rendering**: Render raw HTML complex `<table>` blocks (merged cells, cell shading) cleanly and display verbatim ` ```confluence-xml ` escape-hatch blocks as distinct styled cards in the preview.
- **Consistent shared rendering**: Apply the CFM renderer uniformly across Local Live View and the Draft Editor's HTMX live preview (`POST /api/preview`, Phase 3), preserving the visible HTML-escaped comment rule (no hidden comments) and establishing the shared rendering pipeline reused by Confluence Mode (Phase 9).
- **Same look as Confluence**: The rendered document uses the original Atlassian fonts and icons, which are included in the app, and the sizes and colors of a real page.

**Milestone:**
- Opening any CFM document in Local Live View or editing it in the Web UI preview renders panels, expand blocks, status badges, Jira links, mentions, TOC, image captions, complex HTML tables, `confluence-xml` blocks, and visible comment text with Confluence-like fidelity directly in the browser.

---

### Phase 8.5: Mermaid Diagram Rendering
**What it does:**
- **Diagram rendering**: Render ` ```mermaid ` fenced code blocks as diagrams in Local Live View and the Draft Editor's live preview, on top of the Phase 8 shared rendering pipeline.
- **Offline bundle**: Bundle Mermaid with the Web UI assets (no CDN), within the existing Content-Security-Policy.
- **Readable errors**: A diagram with invalid syntax shows the error and its source instead of an empty block.
- **Source unchanged**: The `.md` file keeps the fenced block as written.

**Milestone:**
- Opening or editing a document with a ` ```mermaid ` block shows the diagram in the browser, without internet access.

---

### Phase 9: Confluence Cloud Sync, Drift & Publishing
**What it does:**
- **Lossless CFM <-> Confluence Storage XHTML converter**: Bidirectional conversion (`pulldown-cmark` + `quick-xml` / `scraper` / `html5ever`) supporting GFM, task lists, code macros, structured directives (`:::info`, `:::expand`, `:status`, `:jira`, `:mention`, `::toc`), raw HTML complex tables, verbatim `confluence-xml` blocks, and `<ac:image>` / `<ac:link>` `<ri:attachment>` mapping.
- **Single-page URL import & attachment sync**: Paste a Confluence Cloud page URL in the Web UI to fetch that single page and its Live/Draft attachments via REST API v2 (`/wiki/api/v2/pages/{id}`), write the page `title` and link metadata to frontmatter, and store AEAD-encrypted baselines in `confluence_pages` and remote attachments in `confluence_attachments`.
- **Encrypted non-destructive drift polling**: Periodic (30-min) and manual checks fetch both Confluence Live (`?body-format=storage`) and Draft (`?get-draft=true&body-format=storage`) while unlocked, encrypt snapshots at rest, never auto-overwrite local `.md`, raise drift alerts in Web UI and MCP `read_document` metadata (never exposing remote body without a token), and keep local editing unblocked during drift.
- **Search integration**: Add the `confluence_synced` filter to search and the `confluence_drift` flag to `search_knowledge` results.
- **Confluence Mode (Live / Draft) & 3-way diff UI**: 2-level document mode switcher (`Local` <-> `Confluence`, each with `Live` / `Draft`) decrypting remote previews and attachments on the fly, 3-way diff (`base` / `local_live` / `latest_remote`), and manual **"Mark Drift Resolved"**.
- **Scoped, single-agent, revocable merge tokens (`merge_tokens`)**: HMAC-indexed (`token_mac`), AEAD-encrypted (`payload_enc`) short-TTL tokens minted/revoked in the Web UI (with 1-click **"Copy Merge Prompt"**), locked on first use to the agent that receives the `merge_handle`, enabling the Confluence MCP tools (`get_confluence_sync_status`, `get_confluence_drift`, `resolve_confluence_drift`).
- **Human-triggered Draft & Live publishing**: Strictly blocked while drifted + live pre-flight version check, Storage XHTML diff preview from **Local Live**, attachment upload via Confluence Cloud's attachment API, supporting **Publish as Draft (`status: "draft"`)** (update or create under a pasted parent URL) and **Publish Live (`status: "current"`)** with baseline advancement and history logging.
- **Exact error for a locked project (postponed from Phase 2)**: If a project has an unknown Confluence profile and a database error, requests name the profile warning instead of the database error ([Phase 2 review](phase-2/review.md), finding 1.4).

**Milestone:**
- The six test pages in `test-pages/` (not in Git, because they are internal) are imported by URL. Each looks the same in Local Live View and Preview as in Confluence, except for the differences listed in the [Phase 8 spec](phase-8/spec.md), section 1.0.
- Directly from the Web UI, the user can import/link individual Confluence Cloud pages by URL, inspect encrypted remote Live and Draft previews in Confluence Mode, review drift alerts and 3-way diffs, resolve drift manually or mint/revoke a single-agent MCP merge token, and publish **Local Live** documents and attachments back to Confluence as Draft or Live with lossless format fidelity.

---

### Phase 10: Performance: Partial Page Rendering & Sidebar Refresh
**What it does:**
- **Content-only navigation (HTMX)**: Page links swap only the main content and breadcrumbs. On `HX-Request` requests the server skips the project and document listing for the sidebar. Direct URL visits and browser refresh still return the full page.
- **Separate sidebar fragment**: The sidebar is served by its own HTML fragment endpoint, fetched on first page load, after **Rescan**, and after in-app create, rename, move, delete, and reorder.
- **Client-side active state**: The active item highlight and the active project's **Settings** and **Add...** buttons are set in the browser after navigation. The **New Subproject** modal updates along with the content.
- **Page scripts**: The editor and new-document pages keep full page loads, so their scripts initialize as they do today.
- **No periodic refresh**: Phase 4 already updates an open sidebar after every change (Phase 4 spec, section 5.3).
- **Listing errors**: Log document listing failures instead of showing an empty project tree.

**Milestone:**
- Moving between pages no longer re-lists every project's documents, and the sidebar stays current after in-app changes, rescans, and the periodic refresh without losing its state.

---

### Phase 11: Custom Web UI Themes
**What it does:**
- **Tokenized theme system & built-in presets**: Formalize CSS custom property tokens (surfaces, borders, text hierarchy, accents, status colors, radius/shadows, typography, code/diff colors, and CFM panels/macros) in `frontend/styles/_tokens.scss` and across the entire Web UI, replacing any remaining hardcoded colors. Ship built-in **Light** (`default`), **Dark**, and **System** (`prefers-color-scheme`) themes.
- **Custom theme files (`<data_dir>/themes/*.yaml`)**: Discover user-defined themes under `<data_dir>/themes/<slug>.yaml` (ignored by project discovery), parsed with `serde-saphyr` and inheriting from a `light` or `dark` base theme so partial token overrides remain forward-compatible. Strictly validate all token names and values against an allowlist (blocking arbitrary CSS injection, external `url(...)`, and `@import` to preserve offline zero-CDN LAN security), surfacing invalid theme YAML errors cleanly without breaking the UI.
- **Zero-FOUC resolution & persistence**: Persist the server-wide default theme in root `<data_dir>/config.yaml` (`ui.theme`) with optional per-browser override (`localStorage`), injecting resolved theme CSS variables pre-paint so full page loads, HTMX swaps, and the locked-vault login screen render with zero flash of unstyled content.
- **Web UI Theme Switcher & Theme Editor**: Add a quick theme switcher plus a Theme Manager in Web UI settings to create, duplicate, edit (color pickers, typography/radius controls, and instant live preview), import/export (`.yaml`), and delete custom themes—writing files atomically (temp-file + rename) via authenticated Ed25519-signed `/api/*` endpoints.

**Milestone:**
- Users can switch smoothly between Light, Dark, System, and custom themes with zero FOUC (including on the login screen), customize Web UI and CFM styling live in the browser Theme Editor or by dropping validated `.yaml` files into `<data_dir>/themes/`, and import/export themes cleanly while maintaining full offline LAN security.

---

### Phase 12: Embedding Model Switching *(Low Priority)*
**What it does:**
- **Global & per-project model switching**: Allow changing the embedding model/endpoint in global `<data_dir>/config.yaml`, per-project `<project>/config.yaml`, or Web UI settings.
- **Safe vector migration**: Phase 6 already detects another model and offers **Reindex**, which recreates `chunks_vec` and embeds all chunks again. This phase keeps the old vectors in use until the new ones are complete.
- **Zero-downtime background re-embedding**: Re-embed in batches via Ollama in the background with live progress/status feedback in the Web UI while FTS5 keyword search and all document operations remain live.

**Milestone:**
- Switching the global or per-project embedding model from the Web UI (or config) shows live background re-embedding progress while reading, editing, and FTS5 search stay live, restoring full hybrid search once migration completes.

---

### Phase 13: Symlink Handling *(Last Phase / Low Priority)*
**Today:** the app never creates symlinks. Scans skip symlinked project folders, subproject folders and `.md` files without a message, and file operations reject paths that leave the project through a symlink. This stays as it is until this phase.

**What it does:**
- **Visible diagnostics**: Report each skipped symlink as a warning with its path and target, instead of skipping it silently or reporting a configured subproject as missing.
- **Clear errors**: When creating or restoring a subproject, detect a symlink at the path or in one of its parents before anything is created, including dangling symlinks and symlinks that leave the project. Return one clear error and change nothing on disk.
- **Symlinked files**: Define what happens when `config.yaml`, `_index.md` or `knowledge.db` is a symlink. An atomic write replaces a symlink with a regular file.
- **To decide in the spec**: Whether symlinks that stay inside the project may be followed. This needs protection against loops and against indexing a document twice. Symlinks that leave the project stay rejected.

**Milestone:**
- A symlink in the data directory is always shown with a clear reason, never causes an internal error, and never makes the app read or write outside the project.
