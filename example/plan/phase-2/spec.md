# Phase 2 Specification — Automated Project Health Recovery

> **Source design**: [`notes.md`](../notes.md) (Section 10 — *Phase 2: Automated Project Health Recovery*)
> **Builds on**: [`phase-1/spec.md`](../phase-1/spec.md)
> **Status**: Implemented.

---

## 1. Objective & Scope

Phase 1 reports broken projects and leaves the repair to the user. Phase 2 adds buttons to those reports, so the user can fix the three repairable problems from the Web UI without editing YAML or deleting SQLite files.

### 1.1 In Scope
- **Initialize `config.yaml`** in a project folder that has none, then load the project.
- **Rebuild `knowledge.db`** from `config.yaml` and the `.md` files when it is corrupted. The old file is kept.
- **Restore or remove a missing subproject** that is listed in `config.yaml` but has no folder on disk.
- **Separate "corrupted" from "unavailable" databases**, so that a rebuild is never offered for a database that may be fine (section 2.1).
- **Keep old IDs** that can still be read from the damaged database (section 3.3).
- **Show database errors of a loaded project** instead of an empty project (section 3.5).
- **Delete a project or subproject** from the Web UI. The folder stays in a trash folder for 30 days and is then erased (sections 3.6 and 4.6).
- **Show failed requests as a toast** (section 4.5), and use one clear message when a name already exists (section 4.3).
- **Protect unsaved editor text** when a repair or **Rescan** reloads the page (section 4.4).

### 1.2 Out of Scope
| Problem or feature | Reason |
| --- | --- |
| `InvalidProjectConfig` | The app cannot know what the user meant. The exact YAML error stays visible. |
| `UnknownConfluenceProfile` | Already fixable in Project Settings. |
| Corrupted `global.db` | The application does not start (Phase 1 spec, section 4.1), so there is no Web UI to click in. |
| Automatic repair without a click | Every repair is started by the user. |
| Automatic detection of damage while a project is loaded | Rare. The request returns an error, and **Rescan** finds the damage (section 3.5). |
| CLI recovery commands | The milestone covers the Web UI. The engine API does not prevent adding them later. |
| Deleting old database backups | The user deletes them by hand. |
| Restoring from the trash, or emptying it early, in the Web UI | The user moves or deletes the folders by hand (section 3.6). |
| Symlinks in a project folder | Moved to Phase 13. The path check (section 2.3) reports a symlink only as something that is not a folder, without its target. **Create folder** never writes through it. |

---

## 2. Issues & Recovery Actions

### 2.1 Fix First: Unavailable Databases Are Reported as Corrupted
**Implemented.** Before the first version, every failure to open `knowledge.db` was reported as `CorruptedDatabase`:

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

The last rule of that version also covered errors that say nothing about damage, such as out of memory. Both rules are replaced with these, so that every error names its cause and only known damage offers a rebuild:

| Cause | Issue | Message |
| --- | --- | --- |
| `DatabaseCorrupt`, `NotADatabase`, failed `quick_check` | `corrupted_database` | The SQLite error or the `quick_check` result |
| Missing table or column | `corrupted_database` | The name of the missing table or column |
| Missing `schema_version` in a database that already has a `subprojects` or `documents` table | `corrupted_database` | `schema_version is missing, but the database already has tables` |
| Invalid `schema_version`, or a stored value of the wrong type | `corrupted_database` | The parameter or column, and the reason |
| `DatabaseBusy`, `DatabaseLocked`, `FileLockingProtocolFailed` | `database_unavailable` | Locked by another connection or program, plus the SQLite error |
| `PermissionDenied`, `CannotOpen`, `ReadOnly`, `DiskFull`, `SystemIoFailure`, newer `schema_version` | `database_unavailable` | The specific cause, plus the SQLite error |
| Anything else | `database_unavailable` | `Failed to read database: <SQLite error>` |

- The message always contains the path and the original error text.
- SQLite reports a missing table only as the general code `SQLITE_ERROR`. Therefore `open_project_db` checks that the tables and columns of the stored `schema_version` exist before it runs migrations. A database without a `schema_version` is new only if it has neither a `subprojects` nor a `documents` table; it then skips this check. Otherwise it is corrupted. Without this rule, migration 2 would run again and give every subproject a new ID without any message.
- The last row has no rebuild button, because the database may be fine.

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
    // ...existing fields without `manual_hint`
    pub hint: Option<String>, // Only for DatabaseUnavailable
    pub actions: Vec<RecoveryAction>, // Empty when the app cannot fix the problem
}
```

| Issue | Actions |
| --- | --- |
| `MissingProjectConfig` | `InitProjectConfig` |
| `CorruptedDatabase` | `RebuildProjectDb` |
| `MissingSubprojectPath`, nothing at the path | `RestoreSubproject`, `RemoveSubproject` |
| `MissingSubprojectPath`, something in the way (section 2.3) | `RemoveSubproject` |
| `InvalidProjectConfig`, `UnknownConfluenceProfile`, `DatabaseUnavailable` | None |

Discovery stops at the first fatal issue, so a repaired project can show another one. For example, a folder can get its `config.yaml` and then report a corrupted database.

**No manual steps**: an issue shows only what is wrong and its buttons. The message says exactly what the problem is, so the "Manual fix" line is removed from the banner, the project error page and `ai_knowledge status`. The only exception is `DatabaseUnavailable`, which has no button and where removing the file would lose a healthy database:

```text
The database may be healthy, so do not remove it. Fix the cause, then click Rescan.
```

`manual_hint` becomes `hint: Option<String>` and is set only for this issue.

### 2.3 Path Check for a Missing Subproject
Today the scan only says that the folder does not exist, even if a file with that name is in the way. For every configured subproject that the scan did not find, it now also checks why, so that the banner shows the reason and does not offer **Create folder** when something is in the way.

The check goes through every part of the path from the project root down. It compares names with the entries that `read_dir` returns, because on macOS `exists()` also finds a name in a different letter case:

| Found | Result |
| --- | --- |
| A folder with exactly this name (`DirEntry::file_type`, as in `walk_subprojects`) | Continue with the next part |
| An entry with exactly this name that is not a folder | In the way |
| No entry with this name, but `symlink_metadata` finds something at the path, for example `billing` for `Billing` | In the way |
| The parent folder cannot be read | In the way, with the I/O error |
| Nothing at the path | This part and all parts below it are missing. Stop checking |

If something is in the way, the issue keeps the code `missing_subproject_path`. Its message names that part of the path and what is there, for example: `Subproject 'billing' is configured in config.yaml, but 'billing' is a file, not a folder.`

---

## 3. Recovery Engine

### 3.1 Common Flow
`KnowledgeEngine::recover_project(slug, action) -> Result<RecoveryOutcome>` runs every action:

1. Take the new engine-wide `recovery_lock`. `refresh_all` takes it too, so that an older scan cannot overwrite the result of a repair.
2. If the project is loaded, take its `write_lock`. Always take `recovery_lock` first.
3. Scan the project with `scan_project` (see "Scans" below). The page may be old, and the user may have fixed the problem on disk.
4. If the fresh result does not offer the requested action, register that result and change nothing on disk:
   - Project in `Error` state: return `ProjectUnhealthy` with the current reason.
   - `RestoreSubproject`, and something is now in the way (section 2.3): return `AlreadyExists` (section 4.3).
   - Otherwise: return success with `changed: false`. This also makes a double click harmless.
5. Run the action (sections 3.2 to 3.4).
6. Run `scan_project` again, update `global.db` with `ensure_project_id`, and register the project. A rebuild uses the scan from its own step 4 instead of a second one.

**Scans**
- Every scan of a single project goes through one function, `scan_project(slug)`. This includes the scan after a failure, `delete_project` and `delete_subproject` (section 3.6), and the existing `rescan_project`.
- It first checks that `<data_dir>/<slug>` is still a folder, with the same rule as `discover_all`. If the folder is gone, it removes the project from the registry and returns `ProjectNotFound`. Otherwise it runs `discover_project`, and the caller registers the result.
- Without this check, `discover_project` reports a deleted folder as `MissingProjectConfig` and would offer to create it again.
- The row in `global.db` is removed. A folder that comes back keeps the UUID stored in its `config.yaml`.

**Failures**
- If the action fails in step 5, still run `scan_project`, register the result, and then return the error of the action. The registry then always matches the disk. If the folder is gone, return `ProjectNotFound` instead.
- If only `ensure_project_id` fails, the repair itself worked. Register the project with the UUID that is already in memory, log a warning, and return success. The next **Rescan** updates the name in `global.db`.

**Locks**
- `recovery_lock` protects the whole `knowledge.db` file: only one repair or **Rescan** runs at a time. The existing `write_lock` stays in the `ProjectHandle` and keeps two saves in one project apart. Phase 3 adds `expected_hash` and locks per file, which protect the text of one document and do not replace these two.
- A request that started before a scan can still use the old connection, and a project in `Error` state has no `write_lock` to wait for. The engine therefore keeps a `Weak` reference to every `ProjectHandle` it creates. A rebuild uses them to wait until all old connections are closed (section 3.3). This covers reads and saves, because both hold the handle while they run.

```rust
pub struct RecoveryOutcome {
    pub changed: bool,
    pub backup_path: Option<String>, // Relative to <data_dir>; set only by a rebuild
    pub project: DiscoveredProjectSummary,
}
```

The project keeps its UUID, because `global.db` already has a row for projects in `Error` state.

### 3.2 `InitProjectConfig`
- Write `<project>/config.yaml` with `name` set to the folder name and `id` set to the project UUID. All other fields are omitted. The user can change the name later with the existing rename.
- Never overwrite: use the temp-file write from Phase 1 with `persist_noclobber`. If the file appeared in the meantime, return `AlreadyExists`.
- Never create the project folder: unlike `write_bytes_atomic`, this write does not call `create_dir_all`. If the folder is deleted after step 3, the write fails with an I/O error.
- An existing `knowledge.db` and all `.md` files stay as they are.

### 3.3 `RebuildProjectDb`
1. Register the project in `Error` state with the scan from step 3 of the common flow, so that new requests get `PROJECT_UNHEALTHY`. If the project was loaded, release its `write_lock` and handle. Otherwise a save that waits for the lock keeps its handle, and the rebuild waits for that handle. Once the lock is free, the waiting save finds the `Error` state and stops without writing.

   Wait up to 5 seconds until no old handle is left. If one is still in use, return `DatabaseUnavailable` and change nothing. This needs the `time` feature of `tokio`.

   Then read the old rows that are still readable, as described in "Keeping old IDs" below, and close that connection.
2. Rename the old files in the same folder, in this order: `knowledge.db-wal`, `knowledge.db-shm`, `knowledge.db`. Missing files are skipped. The new names are:
   ```text
   knowledge.corrupt-<timestamp>.db
   knowledge.corrupt-<same timestamp>.db-wal
   knowledge.corrupt-<same timestamp>.db-shm
   ```
   The timestamp is UTC with milliseconds and without separators, for example `20261227T061325123Z`. The RFC 3339 format used elsewhere contains `:`, which Windows does not allow in file names.
3. Create the new database with `open_project_db` and insert the rows from step 1 in one transaction.
4. Let `scan_project` align `subprojects` and `documents` with the disk. This is the same code as for every other scan.
5. If a step from 2 on fails, or the project is still in `Error` state, roll back and return the error.

**Rollback**
- Close the new connection, delete the new database files, and rename the old ones back in reverse order: `knowledge.db`, `knowledge.db-shm`, `knowledge.db-wal`. If step 2 failed halfway, only the files that were already renamed go back.
- If a new file cannot be deleted, do not rename anything, because an old database must not be next to a new `-wal` file.
- If a rename fails, give the files that are already back their backup name again, so that the three files stay together.
- In both cases return `RollbackFailed`, which contains the original error, the rollback error and the backup path, and write it to the server log. The scan after the failure can then create a new database from the files. The old data stays in the backup.

**Keeping old IDs**
- Open the old database read-only, and read `subprojects` and `documents` separately, so that damage to one does not affect the other. Read row by row and keep everything before the first error. If nothing can be read, continue without old rows.
- Skip a row if its `id` is not a UUID, its path is not a valid `RelPath`, or a value has the wrong type. This also skips the path-based subproject IDs of a version 1 database.
- Insert with `INSERT OR IGNORE`, so that duplicates in a damaged table cannot stop the rebuild. If the insert still fails, roll it back and continue without old rows.
- The files on disk always win. The scan in step 4 removes rows without a file, follows renames, updates changed content, and prefers a unique `id` from the frontmatter.
- This was tested with a scratch program on a project with 400 documents without an `id`. With `documents` dropped, the subproject ID was kept. With `subprojects` dropped, all document IDs were kept. With one overwritten page, the subproject ID and 180 document IDs were kept. With a file of random text, nothing was kept, and the project still loaded.

Rules:
- The three files must keep a matching name. A `-wal` file next to a different database can corrupt it, and SQLite needs the pair to read the backup.
- The main file moves last. After a crash at any point, the next start either finds the old database or creates a new one, as Phase 1 already does for a missing file.
- The backup name ends in `.db`, so the existing `.gitignore` patterns cover it. Discovery ignores it, because it is neither a folder nor an `.md` file.
- A rebuild never writes to `.md` files, `config.yaml` or `_index.md`.

| Data | After a rebuild |
| --- | --- |
| Document text, titles, tags, order | Kept (stored in files) |
| Document ID | Kept if the frontmatter has a unique UUID `id` or the old row is readable; otherwise new, so old links return `404` |
| Subproject IDs | Kept if the old row is readable; otherwise new, so old links return `404` |
| `created_at`, `updated_at` | `created_at` from frontmatter, then from the old row; `updated_at` from the old row. Otherwise the rebuild time |

> **Phase 3**: a rebuild now also copies the readable history, drafts and attachments from the old database ([Phase 3, section 10](../phase-3/spec.md)). Phase 6 extends this function with search indexing and embeddings.

### 3.4 `RestoreSubproject` and `RemoveSubproject`
Both read `config.yaml` from disk inside the lock, not the copy in memory, so that edits made since the last scan are kept.

**Restore**
1. Validate the path with `RelPath` and `ensure_within_root`.
2. Get the missing parts of the path from the check in section 2.3, before anything is created. The scan in step 3 of the common flow has just used the same check, so normally nothing is in the way. If something appeared since then, return `AlreadyExists`.
3. Create the missing folders one at a time with `create_dir`. If one appeared in the meantime, return `AlreadyExists`.
4. If creating a folder fails, or the subproject is still reported as missing after step 6 of the common flow, remove the folders created in step 3, deepest first. Use `remove_dir`, which only removes empty folders.

`AlreadyExists` names the part of the path that is in the way and its directory (section 4.3).

**Remove**
- Delete only that key from `subprojects` and save the file. Entries for nested paths such as `billing/invoices` have their own issue and stay.
- No folder or document is deleted.
- Saving rewrites the YAML, so comments and unknown keys in `config.yaml` are lost. Project Settings already behaves this way.

### 3.5 Database Errors While a Project Is Loaded
A database that is damaged while the server runs is rare, so Phase 2 does not detect or repair it automatically. The request only returns a clear error. **Rescan** or a restart then finds the damage and shows the rebuild button.

- An operation on a loaded project that fails with `EngineError::Database` returns one of these errors:
  - `DatabaseUnavailable` with the cause, for the known "unavailable" causes in section 2.1, such as a locked database.
  - `DatabaseCorruption` for every other database error: `The database of '<slug>' is corrupted. Click Rescan to check it. (<SQLite error>)`
- The error changes nothing else: the project stays loaded, no scan starts, and no rebuild is offered until a scan confirms the damage.
- `get_project_summary` returns this error instead of 0 documents and no subprojects, so the project page shows it. `list_project_summaries` logs it and keeps the empty values, so that the other projects stay usable.

### 3.6 Delete a Project or Subproject
Until Phase 3 there is no history, so a wrong click could not be undone. Therefore the folder is first moved to the trash, and erased after 30 days:

```text
<data_dir>/.trash/<timestamp>/big-project/            # deleted project
<data_dir>/.trash/<timestamp>/big-project/billing/    # deleted subproject 'billing'
```

- The timestamp has the format from section 3.3. One rename moves the whole folder, including nested subprojects and files that are not Markdown, so a crash cannot leave it half deleted.
- Discovery already skips `.trash`, because its name starts with a dot. The app creates `.trash/.gitignore` with the content `*`, so that Git and jj ignore the deleted files.
- To restore a folder within 30 days, the user moves it back and clicks **Rescan**.

**Erasing after 30 days**
- `serve` checks the trash at startup and then once a day. `init` and `status` never erase anything. The 30 days are a constant, not a setting.
- The age comes from the timestamp in the folder name, because the modification time of a folder does not show when it was deleted.
- Only folders directly in `.trash` whose name is exactly a timestamp are erased. Everything else in `.trash` stays, and so does a folder with a timestamp in the future. If `.trash` itself is a symlink, nothing is erased.
- Use `remove_dir_all`, which does not follow symlinks, in `spawn_blocking`, so that a large folder does not block requests. Write every erased folder to the server log.
- If erasing fails, log a warning and try again at the next check. This never stops the server from starting.

**`delete_project(slug)`** also works for a project in `Error` state:
1. Take `recovery_lock`, and the `write_lock` if the project is loaded. If the folder is already gone, remove the project from the registry and return `ProjectNotFound`.
2. Remove the project from the registry, release its `write_lock` and handle, and wait up to 5 seconds until no old handle is left, as in section 3.3. Without this wait, a running save could create the folder again.
3. Move the folder to the trash.
4. If step 2 or 3 fails, run `scan_project`, register the project again and return the error. A database that is still in use gives `DatabaseUnavailable`.

A delete removes the row in `global.db`. A restored project keeps its UUID and links, because `config.yaml` holds the UUID. A new project with the same folder name gets a new UUID.

**`delete_subproject(slug, subproject_id)`** needs a loaded project:
1. Take `recovery_lock` and the `write_lock`, and find the path by ID. Check it with `ensure_within_root`, and check that it is still a folder.
2. Move the folder to the trash. If this fails, nothing has changed.
3. Remove the subproject and all subprojects inside it from `subprojects` in `config.yaml`, and their entries and documents from `_index.md`. Read both files from disk first.
4. Run `scan_project` and register the project. This removes the rows of the subprojects and documents.

If step 3 fails, the folder is already in the trash, so log a warning, continue with step 4 and return success. An entry left in `config.yaml` then shows as a missing subproject with **Remove from config**, and entries left in `_index.md` are ignored.

After a restore, a subproject gets a new ID and loses its display name and its position. Its documents keep their IDs if they have an `id` in the frontmatter.

---

## 4. Web UI & HTTP Surface

### 4.1 Buttons
The health banner and the project error page currently have separate copies of the issue markup. Move it into one component in `views/components.rs`, used by both, and add the buttons there. The component needs the project UUID in addition to the slug.

The project error page would show the same issues and buttons twice, once in the banner and once in its own list. On this page the banner leaves out the issues of the shown project, and is hidden if no other issue is left. The counts in the top bar still include all issues.

| Action | Label | Confirmation (`hx-confirm`) |
| --- | --- | --- |
| `InitProjectConfig` | Create config.yaml | None |
| `RebuildProjectDb` | Rebuild database | "Rebuild the database of '{slug}'? The old file is kept as knowledge.corrupt-<time>.db. Documents are not changed. History, drafts and IDs that can still be read are kept, everything else in the database is lost." |
| `RestoreSubproject` | Create folder | None |
| `RemoveSubproject` | Remove from config | "Remove '{relative_path}' from config.yaml? No files are deleted." |

- Buttons use `hx-post`, `hx-vals`, `hx-swap="none"` and `hx-disabled-elt="this"`. Failures are shown as a toast (section 4.5).
- The banner title says projects are isolated "until fixed on disk". Change it to "until fixed".
- Add a small style for the button row in `_components.scss`.

### 4.2 Routes
| Method & Path | Body | Response |
| --- | --- | --- |
| `POST /api/projects/{project_id}/recover` | A `RecoveryAction`, exactly as listed in `issues[].actions`, as JSON or form data | `200 OK` with `RecoveryOutcome`, or an HTMX header |
| `DELETE /api/projects/{project_id}` | None | `200 OK` with `{ "trash_path": "..." }` (relative to `<data_dir>`), or `HX-Redirect: /` |
| `DELETE /api/projects/{project_id}/subprojects/{subproject_id}` | None | `200 OK` with `{ "trash_path": "..." }`, or `HX-Redirect` to the parent subproject or the project |

```json
{ "action": "restore_subproject", "relative_path": "billing-service" }
```

- **HTMX response**: `HX-Redirect: /projects/{project_id}` after a rebuild, because the current page may use an ID that no longer exists. `HX-Refresh: true` for the other actions. After a failure the page does not reload, because the reload would remove the toast. Some reasons exist only there: no permission, a full disk, a database that is still in use, and the backup path after a failed rollback.
- `GET /api/system/projects` and `ai_knowledge status --json` include the new `actions` field.

### 4.3 Errors
| Variant | Code | HTTP | CLI exit code |
| --- | --- | --- | --- |
| `DatabaseUnavailable` (added in step 1) | `STORAGE_UNAVAILABLE` | `503` | `6` |
| `RollbackFailed` (new) | `ROLLBACK_FAILED` | `500` | `6` |

All other failures use existing variants: `ProjectNotFound`, `ProjectUnhealthy`, `AlreadyExists`, `InvalidPath`, `InvalidConfig` and I/O errors.

**Message for `AlreadyExists`**: today there are four different texts. Use one everywhere, for projects, subprojects, documents and `config.yaml`:

```text
Already exists: '<name>' already exists in the directory '<directory>'
```

- `<name>` is only the file or folder name. `<directory>` is the path relative to `<data_dir>`, for example `Already exists: 'invoices' already exists in the directory 'big-project/billing'`. A new project has no directory path to show, so the message is `Already exists: '<name>' already exists in the data directory`.
- A document can also exist only in the database, when its file was deleted outside the app. Then add: `The file is no longer on disk. Click Rescan and try again.`

### 4.4 Unsaved Editor Text
The health banner is also shown on the edit and new-document pages, and a repair or **Rescan** reloads or leaves the page. Today this discards unsaved text without a warning.

> **Replaced in Phase 3**: the editor saves every change to a draft, so the browser only asks before leaving while a change is not yet confirmed by the server. The rules below describe the Phase 2 editor.

- `editor.ts` compares the form fields with their values at page load. If they differ, a `beforeunload` handler makes the browser ask before it leaves the page. This covers repairs, **Rescan**, links, **Cancel**, reload and closing the tab.
- If the user stays, the text remains in the editor, and the repair is already done.
- A successful save must not ask. On `htmx:beforeOnLoad` of the editor form with a `2xx` status, the submitted values become the new comparison values. htmx sends this event before it follows `HX-Redirect`. Text typed while the save was running still counts as unsaved.
- A failed save changes nothing: the text stays, and the error is shown in the form. This includes the `404` when a rebuild could not keep the document ID.

### 4.5 Toast for Failed Requests
A failed request that has no form shows its error message as a toast. This applies to the whole Web UI, not only to repairs: **Delete**, **Rescan**, reordering, an unreachable server, and every later feature.

- **Where errors are shown**:
  - An error from a form stays in that form, because the user has to correct the input.
  - A lasting problem with a project is in the health banner.
  - Every other error is a toast. It replaces the error box at the top of the page (`data-page-error`) and both `window.alert` calls in `app.ts`.
- **Text**: the error message from the server, `Could not reach the server.` if there is no response, or `Request failed (<status>)` if the response has no message.
- **Behavior**: the toast is in a corner above all other content, also above modals. It closes after 8 seconds, but not while the pointer or the focus is on it, and has a close button. Several toasts are stacked. The same message again only restarts the time of the first one.
- **Exception**: a toast for `ROLLBACK_FAILED` stays until the user closes it, because it contains the backup path and the banner may be gone.
- **Accessibility**: the container is in the page from the start with `role="alert"`, so that screen readers read new messages.
- **Reordering**: today a failed save shows an alert and reloads the page. The reload would remove the toast, so put the items back in their previous order instead.

### 4.6 Delete Buttons
| Button | Place | Confirmation (`hx-confirm`) |
| --- | --- | --- |
| Delete project | Bottom of Project Settings, and the project error page | "Delete the project '{name}' with {n} documents and {m} subprojects? The folder is kept in .trash in the data directory for 30 days and then permanently deleted." |
| Delete subproject | Subproject page, next to **+ New Document** | "Delete the subproject '{name}' with {n} documents and {m} nested subprojects? The folder is kept in .trash in the data directory for 30 days and then permanently deleted." |

- Both use `btn-danger`, `hx-delete`, `hx-swap="none"` and `hx-disabled-elt="this"`.
- The document count includes nested subprojects. On the project error page the counts are not known, so the text leaves them out.
- The health banner has no delete button, because deleting is not a repair.

---

## 5. Implementation Order

Each step leaves the app working. Commit only when the user asks, not after each step. No new crate and no schema migration is needed (`schema_version` stays `2`).

1. **Classify database errors** (done): `error.rs`, `db/database.rs`, `discovery/health.rs`, `discovery/discovery.rs`, and the `walk_subprojects` call in `engine.rs`.
2. **Report the exact database error** (section 2.1): the new rules and the table check in `db/database.rs`, and the matching text in the Phase 1 spec.
3. **Protect unsaved editor text** (section 4.4): `frontend/src/pages/editor.ts`. This comes before the buttons, because **Rescan** already has the problem.
4. **Add the toast and the common `AlreadyExists` message** (sections 4.3 and 4.5): `frontend/src/app.ts`, `_components.scss`, `views/layout.rs`; the messages in `engine.rs` and `document/document.rs`.
5. **Add `RecoveryAction`, `HealthIssue.actions` and the path check** (sections 2.2 and 2.3): `discovery/health.rs`, `discovery/discovery.rs`.
6. **Show database errors of a loaded project** (section 3.5): `engine.rs`, and the title of the error page in `server/pages.rs`, which says "Project Not Found" for every error today.
7. **Add the recovery engine**: new `discovery/recovery.rs` with the file operations; `recovery_lock`, `scan_project`, `recover_project` and the `Weak` references in `engine.rs`; a no-overwrite write in `config/io.rs`; `RollbackFailed` in `error.rs`; the `time` feature of `tokio` in `Cargo.toml`.
8. **Add the route**: `server/api.rs`, `server/server.rs`.
9. **Add the buttons**: `views/components.rs`, `views/layout.rs`, `views/project.rs`, `_components.scss`; `hint` instead of `manual_hint` (section 2.2) in `discovery/health.rs`, `discovery/discovery.rs` and `main.rs`. The manual steps are removed only now, because the buttons replace them.
10. **Add deleting projects and subprojects** (sections 3.6 and 4.6): new `trash.rs`; `delete_project` and `delete_subproject` in `engine.rs`; the daily check in `server/server.rs`; removing a folder in `ordering.rs`; `server/api.rs`, `server/server.rs`, `views/project.rs`.
11. **Update documents**:
   - `README.md` and this file: the status.
   - Phase 1 spec: the `HealthIssue` struct and the "Manual resolution only" note (section 4.1), the banner without recovery buttons and the error box at the top of the page (section 8.3), the visible errors (section 10), the new routes (section 8.4), and `recovery.rs` and `trash.rs` in the module layout (section 2.1). Add `.trash/` to the directory layout (section 3.1).

---

## 6. Verification & Acceptance Criteria

Check these against a running server with a throwaway data directory. Following the project rules, unit tests are added only on request.

1. **Initialize config**
   - A folder with `.md` files and no `config.yaml` loads after one click. Its name is the folder name, its documents are listed, and its URL is unchanged.
   - If `config.yaml` is created on disk after the page was opened, a click loads the project and only adds the project `id` to the file.
2. **Rebuild database**
   - A `knowledge.db` filled with random bytes, and one without the `documents` table, each load after one confirmed click.
   - The old files exist under the backup name with the same data. They can differ in bytes, because opening the old database for the scan can merge its `-wal` file. A file with random bytes stays identical. All `.md` files, `config.yaml` and `_index.md` are byte-for-byte unchanged.
   - A document with a UUID in its frontmatter keeps its URL.
   - Without the `documents` table, subprojects keep their URLs. Without the `subprojects` table, documents without a frontmatter `id` keep theirs.
   - If the rebuild fails, the original files are back under their original names and the page shows the error. If they cannot be moved back, the error names the backup path, and the three files are together under the backup name.
   - If an old connection stays in use for more than 5 seconds, the request returns `503` and no file is renamed.
   - After the `documents` table of a loaded project is dropped, its page shows that the database is corrupted. After **Rescan**, the rebuild button is shown. Other projects stay usable.
3. **Unavailable database**
   - A locked database, one without read permission, a read-only one, and one with a newer `schema_version` show `database_unavailable` and no rebuild button.
   - A rebuild request sent directly to the API for these returns `503` and does not touch the file.
   - After the lock is released, **Rescan** loads the project.
   - A database with tables but without a `schema_version` shows `corrupted_database` and says that the version is missing. After the rebuild, its subprojects keep their URLs. A new project still loads without an issue.
   - Every database issue names its cause. A missing table is named, and an unknown error shows `Failed to read database` with the SQLite error and no rebuild button.
4. **Missing subproject**
   - **Create folder** creates a nested path with its parents and clears the warning. The configured display name is used.
   - **Remove from config** clears the warning, and keeps the other subprojects, the `embeddings` block and edits made to the file since the last scan.
   - With a regular file or a different letter case at the path or at one of its parents, the banner names what is in the way and offers only **Remove from config**. This stays after a page reload.
   - If the file appears after the page was opened, **Create folder** returns `ALREADY_EXISTS` with the name and the directory of that file, and changes nothing on disk.
5. **Safety**
   - A double click, or a click on an outdated page, does not repeat the repair or create a second backup.
   - After a project folder was deleted on disk, every repair button on an old page returns `404` and does not create the folder again. The same applies if the folder is deleted while a repair is running, and the project is then no longer listed.
   - Other projects stay usable during and after every repair.
   - Every issue shows its error and its buttons, without manual steps. Only `database_unavailable` also shows its hint. **Rescan** is always available.
   - The project error page shows each issue and each button once.
   - After a failed repair, a toast shows the reason and the page does not reload. The API shows the state on disk immediately, and the banner shows it after the next page load.
   - A failed **Delete**, **Rescan** or reorder, and an unreachable server, show a toast that closes by itself. A form error stays in its form. No `window.alert` is left.
   - When the original database cannot be moved back, the toast with the backup path stays until it is closed.
   - Creating a project, subproject or document whose name is taken, and renaming or moving a document to a taken name, show the message from section 4.3.
   - With unsaved text on the edit or new-document page, a repair or **Rescan** makes the browser ask before leaving, and staying keeps the text. A successful save does not ask.
6. **Delete**
   - Deleting a project moves its folder to `.trash` with identical `.md` files, opens the dashboard, and removes the project from the sidebar. This also works for a project with a corrupted database or without `config.yaml`.
   - Deleting a subproject also moves its nested subprojects, and removes their entries from `config.yaml` and `_index.md`. Other subprojects and documents keep their IDs, names and order. No missing subproject is reported.
   - After the project folder is moved back, **Rescan** loads it with the same URL.
   - If the folder cannot be moved, a toast shows the reason and the project stays usable.
   - Saving a document that was open in an editor while its project or subproject was deleted returns `404`, keeps the text and does not create the folder again.
   - In a data directory under Git, `.trash` is not listed as a change.
   - At startup, a trash folder with a timestamp older than 30 days is erased. A newer one, and a folder or file with any other name, stay. `status` erases nothing.
7. **Build**
   - `cargo test`, `cargo clippy`, `pnpm typecheck` and `pnpm build` pass.
