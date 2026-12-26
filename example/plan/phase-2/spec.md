# Phase 2 Specification — Automated Project Health Recovery

> **Source design**: [`notes.md`](../notes.md) (Section 10 — *Phase 2: Automated Project Health Recovery*)
> **Builds on**: [`phase-1/spec.md`](../phase-1/spec.md)
> **Status**: Planned. Section 2.1 (step 1 of the implementation order) is implemented.

---

## 1. Objective & Scope

Phase 1 reports broken projects and leaves the repair to the user. Phase 2 adds buttons to those reports, so the user can fix the three repairable problems from the Web UI without editing YAML or deleting SQLite files.

### 1.1 In Scope
- **Initialize `config.yaml`** in a project folder that has none, then load the project.
- **Rebuild `knowledge.db`** from `config.yaml` and the `.md` files when it is corrupted. The old file is kept.
- **Restore or remove a missing subproject** that is listed in `config.yaml` but has no folder on disk.
- **Separate "corrupted" from "unavailable" databases**, so that a rebuild is never offered for a database that may be fine (section 2.1).

### 1.2 Out of Scope
| Problem or feature | Reason |
| --- | --- |
| `InvalidProjectConfig` | The app cannot know what the user meant. The exact YAML error stays visible. |
| `UnknownConfluenceProfile` | Already fixable in Project Settings. |
| Corrupted `global.db` | The application does not start (Phase 1 spec, section 4.1), so there is no Web UI to click in. |
| Automatic repair without a click | Every repair is started by the user. |
| CLI recovery commands | The milestone covers the Web UI. The engine API does not prevent adding them later. |
| Deleting old database backups | The user deletes them by hand. |

---

## 2. Issues & Recovery Actions

### 2.1 Fix First: Unavailable Databases Are Reported as Corrupted
**Implemented** together with the [Phase 1 gaps](../phase-1/gaps.md). Before that, every failure to open `knowledge.db` was reported as `CorruptedDatabase`:

| Cause | Reported before | Would a rebuild be right? |
| --- | --- | --- |
| File is not a database | `corrupted_database` | Yes |
| `documents` table is missing | `corrupted_database` | Yes |
| Another process holds a lock | `corrupted_database` | No, the database is healthy |
| No permission to open the file | `corrupted_database` | No, the cause is the permission |
| `schema_version` is newer than supported | `corrupted_database` | No, a newer app version can still read it |
| File is read-only | `healthy`, or `corrupted_database` if the scan had something to write | No, the cause is the permission |

`HealthIssueCode::DatabaseUnavailable` (`database_unavailable`, severity `Error`) and `EngineError::DatabaseUnavailable` separate the two:

- **Unavailable**: the SQLite error code is `DatabaseBusy`, `DatabaseLocked`, `PermissionDenied`, `CannotOpen`, `ReadOnly`, `DiskFull` or `SystemIoFailure`, the file can only be opened read-only, or the schema version is not supported.
- **Corrupted**: every other failure to open, check, migrate or sync the database.

`classify_db_error` in `db/database.rs` uses the SQLite error code, not the message text. Failures from `open_project_db`, `sync_subprojects_table` and `reconcile_documents` all go through it.

SQLite opens a read-only file without an error, so `open_project_db` also checks `is_readonly`. The project is locked like any other with an unavailable database.

### 2.2 Actions on an Issue
Discovery decides which actions an issue offers. The Web UI and API only show and accept those.

```rust
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum RecoveryAction {
    InitProjectConfig,
    RebuildProjectDb,
    RestoreSubproject { relative_path: String },
    RemoveSubproject { relative_path: String },
}

pub struct HealthIssue {
    // ...existing fields
    pub actions: Vec<RecoveryAction>, // Empty when only a manual fix is possible
}
```

| Issue | Actions |
| --- | --- |
| `MissingProjectConfig` | `InitProjectConfig` |
| `CorruptedDatabase` | `RebuildProjectDb` |
| `MissingSubprojectPath` | `RestoreSubproject`, `RemoveSubproject` |
| `InvalidProjectConfig`, `UnknownConfluenceProfile`, `DatabaseUnavailable` | None |

`manual_hint` stays for every issue. Discovery stops at the first fatal issue, so a repaired project can show another one. For example, a folder can get its `config.yaml` and then report a corrupted database.

---

## 3. Recovery Engine

### 3.1 Common Flow
`KnowledgeEngine::recover_project(slug, action) -> Result<RecoveryOutcome>` runs every action:

1. Take the new engine-wide `recovery_lock`. `refresh_all` takes it too, so that an older scan cannot overwrite the result of a repair.
2. If the project is loaded, take its `write_lock`. Always take `recovery_lock` first.
3. Run `discover_project` again. The page may be old, and the user may have fixed the problem on disk.
4. If the fresh result does not offer the requested action, register that result and change nothing on disk:
   - Project in `Error` state: return `ProjectUnhealthy` with the current reason.
   - Otherwise: return success with `changed: false`. This also makes a double click harmless.
5. Run the action (sections 3.2 to 3.4).
6. Run `discover_project` again, update `global.db` with `ensure_project_id`, and register the project.

```rust
pub struct RecoveryOutcome {
    pub changed: bool,
    pub backup_path: Option<String>, // Relative to <data_dir>; set only by a rebuild
    pub project: DiscoveredProjectSummary,
}
```

The project keeps its UUID, because `global.db` already has a row for projects in `Error` state.

### 3.2 `InitProjectConfig`
- Write `<project>/config.yaml` with `name` set to the folder name. All other fields are omitted. The user can change the name later with the existing rename.
- Never overwrite: use the temp-file write from Phase 1 with `persist_noclobber`. If the file appeared in the meantime, return `AlreadyExists`.
- An existing `knowledge.db` and all `.md` files stay as they are.

### 3.3 `RebuildProjectDb`
1. Rename the old files in the same folder, in this order: `knowledge.db-wal`, `knowledge.db-shm`, `knowledge.db`. Missing files are skipped. The new names are:
   ```text
   knowledge.corrupt-<UTC timestamp with milliseconds>.db
   knowledge.corrupt-<same timestamp>.db-wal
   knowledge.corrupt-<same timestamp>.db-shm
   ```
2. Let `discover_project` create the new database, run the migrations, and fill `subprojects` and `documents` from disk. This is the same code as for a new project.
3. If the project is still in `Error` state, delete the new database files, rename the old ones back, and return the error.

Rules:
- The three files must keep a matching name. A `-wal` file next to a different database can corrupt it, and SQLite needs the pair to read the backup.
- The main file moves last. After a crash at any point, the next start either finds the old database or creates a new one, as Phase 1 already does for a missing file.
- The backup name ends in `.db`, so the existing `.gitignore` patterns cover it. Discovery ignores it, because it is neither a folder nor an `.md` file.
- A rebuild never writes to `.md` files, `config.yaml` or `_index.md`.

| Data | After a rebuild |
| --- | --- |
| Document text, titles, tags, order | Kept (stored in files) |
| Document ID | Kept if the frontmatter has a unique UUID `id`; otherwise new, so old links return `404` |
| Subproject IDs | New, so old links return `404` |
| `created_at`, `updated_at` | Taken from frontmatter; otherwise the rebuild time |

> **Later phases**: This function is the single place to extend with the first Merkle DAG commit (Phase 4) and search indexing with embeddings (Phase 7). Do not add an empty hook now. From Phase 4 on, the database also holds history and drafts that cannot be rebuilt from disk, so Phase 4 must update the confirmation text in section 4.1.

### 3.4 `RestoreSubproject` and `RemoveSubproject`
Both read `config.yaml` from disk inside the lock, not the copy in memory, so that edits made since the last scan are kept.

**Restore**
- Validate the path with `RelPath` and `ensure_within_root`, then create the folder and any missing parents.
- If something already exists at that path, return `AlreadyExists` and explain that it is not a usable folder with exactly this name. This was reproduced for two cases that Phase 1 reports as missing: a symlink, and a folder that differs only in letter case on macOS (`billing` for `Billing`).
- If the subproject is still reported as missing after step 6 (for example, because a parent differs in letter case), return the same error.

**Remove**
- Delete only that key from `subprojects` and save the file. Entries for nested paths such as `billing/invoices` have their own issue and stay.
- No folder or document is deleted.
- Saving rewrites the YAML, so comments and unknown keys in `config.yaml` are lost. Project Settings already behaves this way.

---

## 4. Web UI & HTTP Surface

### 4.1 Buttons
The health banner and the project error page currently have separate copies of the issue markup. Move it into one component in `views/components.rs`, used by both, and add the buttons there. The component needs the project UUID in addition to the slug.

| Action | Label | Confirmation (`hx-confirm`) |
| --- | --- | --- |
| `InitProjectConfig` | Create config.yaml | None |
| `RebuildProjectDb` | Rebuild database | "Rebuild the database of '{slug}' from its Markdown files? The old file is kept as knowledge.corrupt-<time>.db. Links to subprojects, and to documents without an ID in their frontmatter, will change." |
| `RestoreSubproject` | Create folder | None |
| `RemoveSubproject` | Remove from config | "Remove '{relative_path}' from config.yaml? No files are deleted." |

- Buttons use `hx-post`, `hx-vals`, `hx-swap="none"` and `hx-disabled-elt="this"`. No new TypeScript is needed: the existing handler shows errors at the top of the page.
- The banner title says projects are isolated "until fixed on disk". Change it to "until fixed".
- Add a small style for the button row in `_components.scss`.

### 4.2 Route
| Method & Path | Body | Response |
| --- | --- | --- |
| `POST /api/projects/{project_id}/recover` | A `RecoveryAction`, exactly as listed in `issues[].actions`, as JSON or form data | `200 OK` with `RecoveryOutcome`, or an HTMX header |

```json
{ "action": "restore_subproject", "relative_path": "billing-service" }
```

- **HTMX response**: `HX-Redirect: /projects/{project_id}` after a rebuild, because the current page may use an ID that no longer exists. `HX-Refresh: true` for the other actions.
- `GET /api/system/projects` and `ai_knowledge status --json` include the new `actions` field.

### 4.3 Errors
| Variant | Code | HTTP | CLI exit code |
| --- | --- | --- | --- |
| `DatabaseUnavailable` (new) | `STORAGE_UNAVAILABLE` | `503` | `6` |

All other failures use existing variants: `ProjectNotFound`, `ProjectUnhealthy`, `AlreadyExists`, `InvalidPath`, `InvalidConfig` and I/O errors.

---

## 5. Implementation Order

Each step is one commit and leaves the app working. No new dependency and no schema migration is needed (`schema_version` stays `2`).

1. **Classify database errors** (done): `error.rs`, `db/database.rs`, `discovery/health.rs`, `discovery/discovery.rs`, and the `walk_subprojects` call in `engine.rs`.
2. **Add `RecoveryAction` and `HealthIssue.actions`**: `discovery/health.rs`, `discovery/discovery.rs`.
3. **Add the recovery engine**: new `discovery/recovery.rs` with the file operations; `recovery_lock` and `recover_project` in `engine.rs`; a no-overwrite write in `config/io.rs`.
4. **Add the route**: `server/api.rs`, `server/server.rs`.
5. **Add the buttons**: `views/components.rs`, `views/layout.rs`, `views/project.rs`, `_components.scss`.
6. **Update documents**: status in `README.md` and in this file.

---

## 6. Verification & Acceptance Criteria

Check these against a running server with a throwaway data directory. Following the project rules, unit tests are added only on request.

1. **Initialize config**
   - A folder with `.md` files and no `config.yaml` loads after one click. Its name is the folder name, its documents are listed, and its URL is unchanged.
   - If `config.yaml` is created on disk after the page was opened, a click loads the project and does not change the file.
2. **Rebuild database**
   - A `knowledge.db` filled with random bytes, and one without the `documents` table, each load after one confirmed click.
   - The old files exist under the backup name with identical content. All `.md` files, `config.yaml` and `_index.md` are byte-for-byte unchanged.
   - A document with a UUID in its frontmatter keeps its URL.
   - If the rebuild fails, the original files are back under their original names and the page shows the error.
3. **Unavailable database**
   - A locked database, one without read permission, a read-only one, and one with a newer `schema_version` show `database_unavailable` and no rebuild button.
   - A rebuild request sent directly to the API for these returns `503` and does not touch the file.
   - After the lock is released, **Rescan** loads the project.
4. **Missing subproject**
   - **Create folder** creates a nested path with its parents and clears the warning. The configured display name is used.
   - **Remove from config** clears the warning, and keeps the other subprojects, the `embeddings` block and edits made to the file since the last scan.
   - A symlink or a different letter case at the path gives a clear error and changes nothing on disk.
5. **Safety**
   - A double click, or a click on an outdated page, does not repeat the repair or create a second backup.
   - Other projects stay usable during and after every repair.
   - Issues without an action show only the manual fix and **Rescan**.
6. **Build**
   - `cargo test`, `cargo clippy`, `pnpm typecheck` and `pnpm build` pass.
