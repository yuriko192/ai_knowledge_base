# Phase 3 Specification — Merkle DAG History, Concurrency, Drafts & Attachments

> **Source design**: [`notes.md`](../notes.md) (Sections 3.4, 5.1 to 5.3, 5.5, 5.6 and 8, and Section 10 — *Phase 3*)
> **Builds on**: [`phase-1/spec.md`](../phase-1/spec.md) and [`phase-2/spec.md`](../phase-2/spec.md)
> **Status**: Implemented.
>
> **Where the code differs from the text below**:
> - The per-draft lock is a mutex of the draft session. A live change that races a draft is stopped by SQLite `IMMEDIATE` transactions, because the live write path does not take the draft lock.
> - Unused attachments are removed inside the write transaction, so the commit includes the removal. The files are deleted after `COMMIT`.
> - `POST /drafts/{draft_id}/changes` accepts an optional `session`, and the `reset` event carries the session.
> - Creating or moving a live document onto the path of a new-document draft fails with `ALREADY_EXISTS`.

---

## 1. Objective & Scope

Until now, a save replaces the file and the old text is gone. Phase 3 keeps every version, moves editing into drafts, and adds images and files.

### 1.1 In Scope
- **History**: every change of a live document or attachment is a commit in `knowledge.db` (section 3).
- **One write path** for all live changes, including changes to several files at once (section 4).
- **Conflict checks**: a change based on an old version is rejected (section 5).
- **Drafts**: the editor saves to a draft. **Save to Live** writes the file. While a document has a draft, the app does not change its live version in any other way (section 6).
- **Shared editing**: several editors can change the same draft at the same time (section 7).
- **Attachments**: upload, display, and cleanup of files in `_assets/` (section 8).
- **Project history, diffs and revert** in the Web UI (section 9).
- **Rebuild**: the Phase 2 repair also keeps readable history and drafts (section 10).

### 1.2 Out of Scope
| Feature | Reason |
| --- | --- |
| Agent access | Phase 7. The engine functions take an author, so MCP tools can call them directly. |
| Noticing outside edits immediately | Phase 4, which watches the files. Without it they are recorded by a scan, when the document is opened, or within 2 seconds while its draft is open in an editor. |
| Automatic merge of a draft with a live document that was changed outside the app | The editor shows a note and the difference (section 6.4). A line-based merge can report a conflict. |
| Undoing one old commit while keeping the newer ones | A revert goes back to a commit (section 9.4). A single document can be restored without changing the others (section 9.5). |
| One history for all projects | Every project has its own database. The history is per project. |
| History of `config.yaml`, `_index.md` and empty folders | Commits contain documents and attachments only. |
| Deleting old history | The database only grows. A deleted 50 MB file stays in it. |
| A form for frontmatter and tags | The frontmatter is part of the text in the editor, as today. |
| Live cursors of other users | Only the text is shared. |

From this phase on, `knowledge.db` contains history and drafts that exist nowhere else. Deleting the file by hand loses them.

### 1.3 Decisions the Notes Leave Open
| Question | Decision |
| --- | --- |
| What does reverting do? | It brings the whole project back to its state at the selected commit, however many commits ago that is. The newer commits stay in the history (section 9.4). |
| When does a draft exist? | From opening the editor, but it is invisible until the first change (section 6.1). |
| Can the live document change while it has a draft? | Not in the app, except by saving the draft or deleting the document (section 6.5). A change outside the app becomes a new version, and the editor shows a note (section 6.4). |
| What happens to a draft when its document is deleted? | It is deleted too (section 6.5). |
| When may the app delete a file in `_assets/`? | Only when no live document and no draft links to it. A scan never deletes live files (section 8.4). |

---

## 2. Database

### 2.1 Migration to Version 3
`CURRENT_SCHEMA_VERSION` becomes `3`. The migration creates `blobs`, `trees`, `commits`, `refs`, `commit_changes`, `document_drafts` and `attachments`, with the columns from `notes.md`, section 8.2, and their indexes from section 8.3. It does not read files. The first commit is made by the scan that follows (section 3.5).

### 2.2 Fix First: The Table Check Depends on the Version
`check_schema` compares every database with one fixed list of tables. If the new tables were only added to that list, every existing version 2 database would be reported as corrupted, and the Web UI would offer a rebuild. Each table in `SCHEMA_TABLES` therefore gets the version that introduced it, and only tables up to the **stored** version are checked.

Existing tests use `"3"` as the example of a version that is too new, and `"2"` as the current one. They need `CURRENT_SCHEMA_VERSION + 1` and `CURRENT_SCHEMA_VERSION`.

---

## 3. History

### 3.1 Hashes
All hashes are lowercase hex BLAKE3, as `compute_blob_hash` already returns them.

| Object | Hash of |
| --- | --- |
| Blob | The exact bytes of the file, so `documents.blob_hash` stays valid |
| Tree | `entries_json`: a JSON array of `{"name","kind","hash"}` in this key order, without spaces, sorted by the bytes of `name` |
| Commit | A JSON object with `parents`, `root_tree`, `author_type`, `author_name`, `summary`, `created_at` in this order |

- A commit has no review state. A database from before the change request keeps an unused `reviewed_at` column.
- The root tree contains the live documents and, under `_assets`, the live attachments. Folders without files are not in it.
- Phase 3 only creates commits with zero or one parent.

### 3.2 Storing Text
The newest version of a text is always a full snapshot. Older versions are stored as the difference to the next newer one:

1. A save inserts the new text `N` as a snapshot, compressed with `zstd` level 3.
2. If `N` was not in `blobs` before, the replaced text `O` is converted to a `reverse_diff` with `base_hash = N`. All of these must be true:
   - `O` is a text blob and is still a snapshot.
   - Fewer than 20 diffs lead to `O`. Otherwise it stays a snapshot, as a keyframe.
   - Applying the diff to `N` gives exactly the hash of `O`.
   - The compressed diff is smaller than the snapshot.
3. If `N` was already stored, for example after a revert, nothing is converted.

> **Rule**: a blob may only be converted to a diff against a snapshot that was inserted in the same transaction. Without it, going from `B1` to `B2` and back to `B1` would store each as a diff of the other, and both texts would be lost.

The number of diffs that lead to a blob is counted with a recursive query over `idx_blobs_base_hash`.

This was tested with a scratch program, `diffy` 0.5 and `zstd`:
- 48 real versions of `notes.md` need 1,617 KB as snapshots and 50 KB as reverse diffs.
- Creating and checking a diff of a 107 KB document takes about 1 ms, and reading through 20 diffs less than 1 ms.
- CRLF, mixed line endings, a missing newline at the end, an empty text, and text that looks like a diff are all restored exactly.

### 3.3 Storing Files
Attachments are always snapshots with `content_type = 'binary'`. PNG, JPEG, GIF, WebP, ZIP and PDF files are stored uncompressed, all others with `zstd`.

### 3.4 Reading a Blob
Follow `base_hash` to a snapshot, apply the diffs, and check the hash of the result. A mismatch, a missing base, or more than 100 steps returns `BlobIntegrityError`. Nothing is ever shown or restored from a blob whose hash does not match.

### 3.5 When a Commit Is Created
| Cause | `author_type` | `author_name` | Summary |
| --- | --- | --- | --- |
| First scan of a project | `external_fs` | `filesystem` | `Initial import` |
| A scan or opening a document finds outside changes | `external_fs` | `filesystem` | `Edit notes.md outside the app`, or `3 files changed outside the app` |
| A change in the Web UI or through `/api/*` | `user` | `user` | Made from the change, for example `Rename a.md to b.md`. A save can have its own summary. |

- A commit is created only if the root tree differs from the one of `HEAD`. Saving without a change creates none.
- `commit_changes` has one row per changed document or attachment. Rows for attachments have no `document_id`.

**Outside edits**
- **On a scan**: `reconcile_documents` creates the commit in its existing transaction, from the changes it already finds. This also repairs the history after a crash between writing a file and `COMMIT`.
- **On opening**: `sync_record_with_content` updates `documents.blob_hash` today. It now also creates a commit for this file, because every `blob_hash` must exist in `blobs`.
- **Changed `id`**: if a scan follows a new `id` in the frontmatter, it also updates `document_id` in `commit_changes`, `document_drafts` and `attachments`. Otherwise the history and the draft would be lost.

### 3.6 Two Fixes in the Scan
Both problems exist today, but correct themselves at the next scan. With history they would leave wrong commits.

- **Scan during a save**: `reconcile_documents` reads the files first and starts its transaction afterwards. A save in between makes the scan compare old text with the new row, and it would record a change back to the old text. The transaction must start **before** the files are read. Saves write their file inside their own transaction, so the scan then sees either all of a save or nothing of it.
- **Unreadable files**: a file or folder that cannot be read counts as deleted today. It must keep its rows and its place in the tree. Only a path that does not exist is a deletion.

---

## 4. One Write Path

All changes of live files go through one function. The current functions for create, update, rename, move and delete become callers of it, and so do **Save to Live** and revert. Phase 7 uses it for `batch_update_documents`. In Phase 3 there is no HTTP route for free batches.

```rust
pub enum Change {
    Create { rel_path: RelPath, content: String, id: Option<String> },
    Update { document_id: String, content: String },
    Move { document_id: String, new_rel_path: RelPath, content: String },
    Delete { document_id: String },
}

pub struct CommitInfo {
    pub author_type: AuthorType,
    pub author_name: String,
    pub summary: String,
}

pub fn apply_changes(
    project: &ProjectHandle,
    conn: &mut Connection,
    changes: Vec<Change>,
    info: &CommitInfo,
) -> Result<Commit>;
```

1. Check all paths and names. Nothing is written if one change is invalid. Paths are checked against the result of all changes together, so that a revert can swap the names of two documents.
2. Write all new contents to temporary files in their target folders.
3. Start `BEGIN IMMEDIATE`. Update `subprojects`, `documents` and `attachments`, and write the blobs, trees, commit, `commit_changes` and `HEAD`.
4. Move the temporary files into place, and rename or delete the others.
5. `COMMIT`.
6. Delete attachments that are no longer used (section 8.4). A failure here is only logged, because it leaves nothing worse than an unused file.

- **Error in step 4 or 5**: put back every file that was already changed, and roll back. The old contents were read in step 1.
- **Crash in step 4 or 5**: some files are new and the database is old. The next scan records them as an outside change, so no text is lost.
- The frontmatter rules from the Phase 1 spec, section 6.1, stay the same. Revert and restore are the exception: they write the old bytes unchanged, except for the attachment links in section 9.5.
- Saves and reverts run with `run_to_end`, so a closed browser tab cannot stop one halfway.
- `delete_subproject` still moves the folder to the trash. The scan after it creates the commit with `user` as the author and `Delete subproject 'billing'` as the summary. `discover_project` therefore takes an optional `CommitInfo`.

---

## 5. Concurrency

### 5.1 Expected Hash
| Operation | Must send | Compared with |
| --- | --- | --- |
| Update, rename, move or delete a document; restore a version | `expected_hash` | `blob_hash` of the live document |
| Save a draft | `expected_hash` | `draft_hash` |
| Revert to a commit | `expected_commit_hash` | `HEAD` |

- The live hash is compared with the **file on disk**, not only with the row. Before the check, an outside edit is recorded as its own commit (section 3.5). A save can then no longer replace an outside edit without a warning, which Phase 1 still does.
- If the hash is different, the request fails with `409 STALE_VERSION` and changes nothing.
- Live reads and writes return `hash` and `commit_hash`. `commit_hash` is the current `HEAD`.
- In the Web UI, the buttons and forms on a page send the hash that the page was rendered with.

### 5.2 Locks
Always take them in this order:

| Lock | Purpose |
| --- | --- |
| 1. `recovery_lock` (Phase 2) | Only one repair, delete or **Rescan** at a time |
| 2. File lock (new, `try_lock`) | Two changes of one document at the same moment: the second gets `409 WRITE_IN_PROGRESS` |
| 3. `write_lock` (Phase 1) | Only one live change per project at a time |
| 4. Draft lock (new) | Orders the changes of one draft |
| 5. Database connection | As today |

- File locks and drafts belong to `KnowledgeEngine`, not to `ProjectHandle`, because every scan replaces the handle.
- A file lock is identified by project and document ID, or by the path for a new document. Several are taken in sorted order.
- A change to a draft needs only locks 4 and 5, so typing never waits for a save of another document.
- A change of a live document also takes its draft lock, and checks for a draft only after that. Otherwise the first typed character could arrive between the check and the write. A revert takes the draft locks of all its documents in sorted order.

---

## 6. Drafts

### 6.1 Life of a Draft
| Step | What happens |
| --- | --- |
| Open the editor | Creates the draft from the live text with `version = 0`, or opens the existing one |
| First change | `version` becomes 1. From now on the draft is shown in the Web UI. |
| **Save to Live** | Writes the file, creates a commit, deletes the draft |
| **Discard Draft** | Deletes the draft and its files. The live document does not change. |

- A document has at most one draft, shared by everyone.
- A draft of an existing document with `version = 0` contains nothing new. It is not shown anywhere, and it is replaced with the current live text the next time the editor is opened. It therefore needs no cleanup.
- `base_blob_hash` is the live version that the draft started from. It does not change once the draft contains a change.
- Draft text uses LF. `\r\n` and a single `\r` are converted when the draft is created, because CodeMirror counts both as one line break and all positions have to match.
- Drafts are not in the history or the document lists, and they never change `documents`. A deleted draft cannot be restored.

### 6.2 New Documents
The **New Document** page asks only for location and filename. **Start Writing** creates a draft without a document and opens the editor. It fails with `ALREADY_EXISTS` if a document, a file or another draft has this path.

- Such a draft is always shown, even with `version = 0`, because the user created it on purpose.
- Location and filename can still be changed in the editor. They are sent with **Save to Live**, which checks the path again. If the location changes, the attachment links are adjusted (section 8.5).
- `POST /api/projects/{project_id}/documents` still creates a live document directly.

### 6.3 Save to Live
`POST .../drafts/{draft_id}/save` with `expected_hash`:

1. Take the locks from section 5.2 and record an outside edit of the live file.
2. If `draft_hash` differs from `expected_hash`: `409 STALE_VERSION`, reason `draft_changed`.
3. For a draft of an existing document: if the live file does not exist, return `404`. If its hash differs from `base_blob_hash`, and the request does not name this version: `409 STALE_VERSION`, reason `live_changed` (section 6.4).
4. Set the frontmatter fields as for every create or update. If the draft has the same text as the live document, only delete the draft.
5. Run `apply_changes`. In the same transaction, linked attachments become live and the draft is deleted.
6. Delete files that belonged to the draft and are not linked anywhere.
7. Tell all open editors that the draft was saved.

The browser sends its last changes and waits for their confirmation before it saves. If someone else typed in between, it shows `The draft changed while saving. Check it and save again.`

### 6.4 The Live Document Was Changed Outside the App
An outside edit is a new version of the live document and automatically gets its own commit (section 3.5). The draft stays as it is, and the editor shows a note above the text:

> The live document was changed outside the app on 27 Dec 2026, 14:05. **Save to Live** replaces that version. It stays in the history. **Show Changes** · **Open Commit**

- **When it is shown**: whenever the live hash differs from `base_blob_hash`. The note is therefore still there after a reload, and disappears if the file gets its old text back. No additional column is needed.
- **Open editors** get the note through the stream as soon as the app notices the change: after a **Rescan**, when the document or its editor is opened, or when the draft is saved. While an editor is open, the app also compares the live file every 2 seconds, so the note appears without any action of the user. A missing file is left to the scan, because only the scan can tell a rename from a deletion. Since Phase 4 the file watcher replaces this check, which runs only while watching does not work (Phase 4 spec, section 6).
- **Show Changes** compares the live document with the draft, side by side. **Open Commit** shows what was changed outside.
- **Saving**: the editor sends the live hash from the note as `base_blob_hash`. This tells the server that the user knows this version, so the draft replaces it. If the file was changed after that, or the note was not shown yet, the save returns `409 STALE_VERSION` and changes nothing. The note then appears or is updated, and the user can save again.

### 6.5 The Live Document Is Locked While It Has a Draft
A document has a draft here if the draft contains a change (`version` of 1 or more).

| Action in the app | With a draft |
| --- | --- |
| Update, rename, move, move to another project | Rejected with `409 DRAFT_EXISTS`: `'notes.md' has a draft. Save or discard it first.` |
| Restore a version | Allowed. The confirmation says that the draft is removed. A request that does not name the draft in `discard_drafts` is rejected with `409 DRAFT_EXISTS`. |
| Revert to a commit | Allowed. The confirmation lists the documents whose drafts it removes: those that it changes, moves or deletes, and drafts of new documents on a path that it fills. Drafts of other documents stay. |
| Delete the document, its subproject or its project | Allowed. The drafts are deleted too. The confirmation says so. |
| **Save to Live** and **Discard Draft** | Allowed |

- This applies to every caller, including agents in Phase 7. An agent then has to edit the draft.
- The buttons for these actions are disabled on the page, with the reason as a tooltip. The server checks it as well.
- **Draft with `version = 0`**: it does not block anything. If the live document changes, the draft gets the new text, and open editors receive it as a `reset`.

**Outside the app**, nothing can be blocked:

| Outside change | Effect on the draft |
| --- | --- |
| Edit | Section 6.4 |
| Rename or move | The draft follows to the new path. If the level changed, its attachment links are adjusted (section 8.5), as a change from the server that open editors receive. |
| Delete | The scan that notices it deletes the draft and the files that belong to it |

**Open editors when the document is deleted**: they receive `closed` with the reason `deleted`, show `This document was deleted` and become read-only. The text stays on the page until it is closed, so it can be copied. A save returns `404` and does not create the file or its folder again. If the file is missing but no scan has noticed it yet, the save also returns `404`, and the draft stays until the next scan.

---

## 7. Shared Editing

### 7.1 Protocol
The browser uses `@codemirror/collab`. A change is the JSON of a CodeMirror `ChangeSet`. For example, `[[1,"X","Y"],4,[2]]` replaces one character with `X`, a line break and `Y`, keeps four and deletes two.

**Sending**: `POST .../drafts/{draft_id}/changes`
```json
{ "version": 12, "client_id": "k3f9", "changes": [[[0, "Hello"], 240]] }
```

- The server accepts the request only if `version` is the current one. It applies the changes in order, increases the version by one for each, stores text, hash and version in one transaction, and returns `{ "version", "hash" }`.
- Otherwise it returns `409 STALE_VERSION`. The editor then receives the missing changes, and CodeMirror moves its own changes to the right place.
- Positions are UTF-16 code units, and a line break counts as one. A change that does not match the length of the text, or that splits a surrogate pair, returns `400`.
- An editor sends 300 ms after the last keystroke, at least every 2 seconds, and only one request at a time.

**Receiving**: `GET .../drafts/{draft_id}/stream?version=12&session=<id>` stays open and returns one JSON object per line:

| `type` | Content |
| --- | --- |
| `hello` | `session`, `version`, `hash`. Always the first line. |
| `changes` | `version` before the changes, `hash` after them, and `updates` with `client_id` and `changes` |
| `reset` | `content`, `version`, `hash` (section 7.2) |
| `live_changed` | `live_hash`, `commit_hash` and `changed_at` (section 6.4). Also sent after `hello` if the note applies. `live_hash` is empty if the note no longer applies. |
| `closed` | `reason` (`saved`, `discarded` or `deleted`) and `document_id` |
| Empty line | Every 15 seconds, so that both sides notice a dead connection |

An editor confirms its own changes from the response or from the stream, whichever comes first. It skips changes it already has, and reconnects if a version is missing.

This was tested with a scratch program: three editors made random changes, including emoji and line breaks, in 300 rounds against a server that worked only with the JSON. All texts were equal in the end.

### 7.2 Reconnecting
The server keeps the last 1,000 changes of a draft in memory, up to 1 MB. `session` is a random ID that is new after a restart, a rebuild, or when a draft is opened again.

- **Same session, and the missing changes are still in memory**: they are sent after `hello`.
- **Otherwise**: the server sends `reset`. The editor compares its last confirmed text with the new one, treats the difference as one change from the server, and sends its own unsent changes afterwards. Undo and the cursor are kept.

`@codemirror/collab` counts versions itself and would count a reset as one change. The editor therefore stores the difference between its version and the version of the server, and adds it to every request. This was tested too.

**Lost confirmation**: the server may have accepted a change and then restarted before the editor knew. After the `reset`, the editor would insert the same text a second time; the test showed `abcdef` becoming `abcdefdef`. So if the new text is equal to the confirmed text plus the last request, that request counts as confirmed. If others also changed the text at that moment, this cannot be known and the text can appear twice. This is accepted, because a duplicate is visible and a lost text is not.

### 7.3 Rules for the Open Connection
- **It must not hold a `ProjectHandle`.** A rebuild and a delete wait 5 seconds for all handles to be closed, and would always fail while an editor is open.
- **It must end when the server stops.** A test showed that `axum` does not shut down while a stream is open. The server ends all streams on the shutdown signal. Otherwise Ctrl+C and every restart by `make dev` would hang.
- **Hidden tabs close it.** Over HTTP/1.1, a browser opens at most 6 connections to one server, so 6 open editors would block every other page. When a tab is hidden, it sends its last changes and closes the stream. It reconnects when it is visible again.
- **Dead connections**: the editor reconnects if nothing arrived for 40 seconds, and waits 1, 2, 5 and then 10 seconds between attempts. Sending has a timeout of 10 seconds. Sending again is safe, because the version check rejects a change that was already accepted.
- An editor that is too slow for the stream is disconnected and reconnects.

### 7.4 Messages in the Editor
| State | Shown |
| --- | --- |
| All changes confirmed | `Draft saved` |
| Changes not confirmed yet | `Saving...` |
| No connection | `Not saved. Trying again...` with the reason |
| Draft saved or discarded elsewhere, nothing unsent | Notice with a link to the document. The editor becomes read-only. |
| Draft saved or discarded elsewhere, with unsent changes | The text stays, with **Start a New Draft**. It opens a new draft and adds the unsent changes in the same way as after a `reset`. |
| Live document changed outside the app | The note from section 6.4 |
| Document deleted | `This document was deleted`. The editor becomes read-only and keeps the text. |

The browser asks before leaving the page only while changes are not confirmed. This replaces the comparison of form values from the Phase 2 spec, section 4.4.

---

## 8. Attachments

### 8.1 Upload
`POST .../drafts/{draft_id}/attachments` with `multipart/form-data`. Files can only be uploaded to a draft.

- **Path**: `_assets/<doc-slug>/<short-id>-<filename>`. The short ID has 8 random hex digits, because pasted images all have the same name. It must be new in `attachments` and in `commit_changes`, so that a restored version can never find another file at its path.
- **Names**: in the slug and filename, every character except letters, digits, `.`, `_` and `-` becomes `-`. Leading dots are removed, and names are cut to 100 bytes while keeping the extension. A link therefore never needs escaping. The original name is stored in `filename`.
- **Limit**: 50 MB per file, checked while receiving. Larger files return `413`. The 2 MB default limit of `axum` is raised to 50 MB for the whole `/api` router.
- **Writing**: the data goes to a hidden temporary file in the target folder and is renamed after the full file has arrived.
- **Type**: PNG, JPEG, GIF, WebP, PDF and ZIP are recognized by their first bytes, all others by their extension. Unknown types are `application/octet-stream`.
- **Response**: `id`, `rel_path`, `size_bytes`, `mime_type`, `blob_hash` and `markdown`, the finished link: `![flow](./_assets/...)` for images and `[spec.pdf](./_assets/...)` for other files. In a subproject the link starts with one `../` per level.

### 8.2 Display
`GET /projects/{project_id}/assets/{path}` returns a file. It is not under `/api/*`, because an `<img>` cannot sign its request in Phase 5. That phase has to protect this route with the session cookie.

- The renderer rewrites `_assets/` links and images to this URL. Until now it left all images unchanged. The preview and Local Live View use the same code.
- With `?commit=<hash>` the file comes from the history. Old versions of a document are shown with their old images.
- The path must be inside `_assets/`, without hidden parts or symlinks.
- **Security**: an SVG or HTML file from this address could run scripts with the rights of the Web UI. Every response has `X-Content-Type-Options: nosniff` and `Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; sandbox`. Only images are shown in the browser. All other files, including PDF, are downloaded.

### 8.3 Who Owns a File
- A file belongs to a draft (`draft_id` is set) or it is live. Only live files are in the history.
- **A file that a live document links to is live.** Every write and every scan applies this rule. Saving a draft makes its linked files live, even if they were uploaded to another draft.
- **Files added by hand**: a scan adds a file in `_assets/` to `attachments` if a live document links to it. It ignores all others.
- A scan compares the hash of every live file, and records changed and missing files in the `external_fs` commit.

### 8.4 When a File Is Deleted
The app checks files only in these cases:

| Case | Files to check |
| --- | --- |
| A document is changed, moved to another project or deleted | Files that the old text linked to and the new one does not |
| A draft is saved, discarded, or deleted with its document | Files that belong to the draft, and files that its text linked to |

- A file is deleted only if it has a row in `attachments`, and no live document and no draft links to it. For this check the app reads all documents of the project, which happens only if a link was removed.
- If a file belongs to a discarded or deleted draft but another draft links to it, it moves to that draft.
- A deleted live file stays in the history, also if discarding a draft deleted it. That deletion is a commit of its own. A deleted draft file is gone.
- If the file of a document is missing and no scan has noticed it yet, live files are kept, because the document may have been moved outside the app.
- A **scan never deletes live files**. After an outside edit removes a link, the file stays. It only deletes files that belong to a draft whose document was deleted outside the app.
- Deleting a subproject keeps its live files in `_assets/`, so that a folder moved back from the trash still has its images.

### 8.5 Moving Documents
Links to `_assets/` are relative, so moving a document to another level would break its images. A move therefore rewrites these links, and only these. Links to other documents stay as they are, as in Phase 1.

- The links are found with `pulldown-cmark`, and only the destination is replaced. A test with images, linked images, reference definitions and `<...>` destinations worked, and code blocks were not changed.
- A move to another project copies the linked files into the new project before the document is created there. If a path is taken there, the copy gets a new short ID.

### 8.6 Pasting and Dropping Files
Images are pasted from the clipboard directly into the text. The file is uploaded, its Markdown link is inserted at the cursor, and the preview shows the image. Files can also be dropped into the editor. There is no list of attachments in the editor. A file is removed by removing its links and saving.

While a file is uploading, the editor shows a placeholder at that position. The link replaces it at the end. The placeholder is only a decoration and not part of the text, so other editors do not see it.

---

## 9. Web UI

### 9.1 Document Page
- **Banner**: `Draft available` with the time of the last change. It has no buttons. **Edit** opens the draft.
- **History**: a new button next to **Edit**.
- The text for **Delete** says that the document can be restored from the history page. If there is a draft, it adds: `Its draft is deleted too and cannot be restored.`
- With a draft, **Move**, **Delete** and the rename button follow section 6.5: only **Delete** can be used.
- The confirmations for deleting a subproject or project give the number of drafts. The folder of a deleted project keeps its `knowledge.db`, so its drafts come back if it is moved back from the trash. The drafts of new documents in a deleted subproject are deleted as well.

### 9.2 Editor
- CodeMirror 6 replaces the `<textarea>`. The three view modes, the preview and the setting in `localStorage` stay. Tab still inserts two spaces.
- The buttons are **Save to Live** and **Discard Draft**. An arrow next to the title goes back to the document and keeps the draft.
- **Save to Live**, also with Ctrl+S or Cmd+S, opens a dialog with an optional field **Summary** for the commit, and **OK** and **Cancel**.
- The preview is requested with `project_id` and `draft_id`, so that links and images also work for a new document.
- CodeMirror adds about 500 KB (170 KB compressed) to `editor.js`. No other page loads it.

### 9.3 Project and Subproject Pages
- The list of documents does not show which of them have a draft. The page of the document does (section 9.1).
- A section **Unpublished Drafts** lists the drafts of new documents. Without it, they could not be found again.
- The project page has a section **Drafts by Agents** (Phase 7): every draft of the project that an agent changed last, with path, agent and time.
- The active project in the sidebar gets a **History** button next to **Settings** and **+**. The project page and every subproject page have a **History** button too. The one of a subproject filters the history to it.

### 9.4 Project History and Commits
**History** (`/projects/{project_id}/history`) lists commits, newest first, 50 per page, with summary, edit type, time and changed files. The edit type is a colored label: **UI** (`user`), **Agent** (`agent`) or **External** (`external_fs`). Filters: subproject and **Edit type**. The subproject filter compares whole folder names, so `a_b` does not match `a-b`, and it also finds files that were moved out.

**Commit page** (`/projects/{project_id}/commits/{hash}`):
- Side-by-side diff of every changed document. Changed images are shown next to each other. For other files only the size is shown.
- `?base=<hash>` compares with any other commit. Folders with the same `tree_hash` are skipped.
- The first 50 files are shown directly, the others open on click. The first import lists only file names.

**Revert to This Commit** brings all documents and attachments back to their state at that commit. The commit can be any number of commits back. The result is one new commit `Revert to <short hash>: <summary>`, and nothing is removed from the history. The user can therefore go back further, or return to a newer commit in the same way.

| Document | Effect |
| --- | --- |
| Changed since the commit | Gets its old text |
| Renamed or moved since | Moves back and gets its old text, with the same ID |
| Deleted since | Is created again with its old ID, or a new one if another document uses it |
| Created since | Is deleted. It stays in the history. |

- **Steps**: take the project lock, scan the project so that outside edits get their own commit, and compare `HEAD` with `expected_commit_hash`. If they differ, return `409 STALE_VERSION` with the reason `project_changed`. Then compare the two trees and run `apply_changes` once.
- **IDs**: trees contain only names and hashes. The document ID of a path at the commit comes from the newest row for this path in `commit_changes`, up to that commit. If the row was lost in a rebuild, the document with the same path is used, then the `id` in the old text, then a new ID.
- **Attachments** are written again with the bytes from the commit. Newer ones are deleted by the rules in section 8.4, so a file that a draft links to stays.
- **Drafts**: the drafts of the affected documents are removed with the revert (section 6.5). The revert page names them. The request sends these paths in `discard_drafts`, one per line. If an affected draft is not in it, the revert is rejected and nothing changes.
- **All or nothing**: if a blob that has to be written cannot be read, or something that is not a document is in the way, nothing changes and the error names the path.
- **Not changed**: `config.yaml`, `_index.md` and folders. A subproject created since then stays as an empty folder.
- **Confirmation**: the button opens a page (`/projects/{project_id}/commits/{hash}/revert`) that shows the number of documents that will be changed, moved, created again and deleted, and the changes of every file.
- The button is on every commit except `HEAD`. Reverting to `Initial import` is allowed.
- If the project already has the same state, no commit is created.

**Restore This File** next to a document on the commit page changes only this document, as in section 9.5. If the commit deleted the document, the button restores its last version before that.

### 9.5 Document History
`/projects/{project_id}/doc/{id}/history` lists all versions of a document, including those before a rename, with their edit type. Each can be opened as a rendered page. **Compare History** adds the columns **From** and **To**, and is replaced by **Cancel** and **Compare**. **Compare** shows the two versions side by side, or an error if **From** is newer than **To** or both are the same.

**Restore This Version** writes the old text into the live document, with a new commit `Restore a.md from <short hash>`. Any version can be selected. The path and the other documents stay unchanged, and the current version stays in the history. It is always possible. A draft of the document is removed, after the confirmation says so (section 6.5).

- Attachments that the old text needs are written again from the history. An existing file is not replaced. If the document has moved to another level since then, its attachment links are adjusted (section 8.5).
- A deleted document is created again at its old path, with its old ID if no other document uses it. If the path is taken, the request fails with `ALREADY_EXISTS`.

---

## 10. Rebuild
`RebuildProjectDb` (Phase 2 spec, section 3.3) also copies history, drafts and attachments. After the new database has been created, it opens the backup read-only and copies row by row, because blobs can be too large for memory:

1. **Trees and commits** whose hash matches their content.
2. **Blobs** that can be read completely with a matching hash (section 3.4). A damaged snapshot also loses the older versions that depend on it.
3. **`commit_changes`** of the copied commits. Commits are inserted from old to new.
4. **`HEAD`**: the old one if its commit was copied and its trees are complete, otherwise the newest commit for which this is true.
5. **Drafts** with a valid ID and path. The text is kept even if its hash does not match, and the hash is calculated again. Documents can get a new ID in a rebuild, so a draft whose document ID is unknown after the scan is connected to the document with the same path. If there is none, it is deleted. Drafts of new documents have no document ID and are always kept.
6. **Attachments** with a valid ID and path.

- Before the scan, a document of the `HEAD` commit that has no row gets one back, with its ID from `commit_changes`, so that a document without an `id` in its file keeps its history. The scan then matches it by path, `id` or content like any known document. This is skipped where the file at the path has its own `id`, or where a file declares the ID of the row. Deleted documents are not in `HEAD`, so their IDs are not used again.
- If nothing can be read, the scan starts a new history with `Initial import`. Otherwise it adds a commit if the files differ from `HEAD`.
- If a parent commit is missing, the history page ends with `Older history was lost in a database repair.`
- A version whose blob is missing stays in the list, but cannot be opened or restored.
- Open editors get a new `session` and continue with a `reset`.

**New confirmation text**: "Rebuild the database of '{slug}'? The old file is kept as knowledge.corrupt-<time>.db. Documents are not changed. History, drafts and IDs that can still be read are kept, everything else in the database is lost."

---

## 11. HTTP Surface

### 11.1 Pages
| Method & Path | Purpose |
| --- | --- |
| `GET /projects/{project_id}/doc/{id}/edit` | Editor. Opens or creates the draft |
| `GET /projects/{project_id}/drafts/{draft_id}/edit` | Editor for a new document |
| `GET /projects/{project_id}/doc/{id}/history` | Versions. `?compare=true` shows **From** and **To**, `?from=&to=` compares two |
| `GET /projects/{project_id}/doc/{id}/history/{commit_hash}` | One old version, rendered |
| `GET /projects/{project_id}/history` | Project history |
| `GET /projects/{project_id}/commits/{commit_hash}` | One commit |
| `GET /projects/{project_id}/commits/{commit_hash}/revert` | What a revert to this commit changes, and the button that confirms it |
| `GET /projects/{project_id}/assets/{*path}` | One file |

### 11.2 API
All paths start with `/api/projects/{project_id}`.

| Method & Path | Body or query | Response |
| --- | --- | --- |
| `PUT /documents/{id}` | `content`, `expected_hash`, `summary` (optional) | As today, plus `commit_hash` |
| `POST /documents/{id}/rename`, `POST /documents/{id}/move` | As today, plus `expected_hash` | As today, plus `commit_hash` |
| `DELETE /documents/{id}` | `?expected_hash=` | As today, plus `commit_hash` |
| `GET /documents/{id}/history` | `?limit=&cursor=` | `{ "commits", "next_cursor" }` |
| `POST /documents/{id}/restore` | `commit_hash`, `expected_hash` (left out if the document is deleted), `discard_drafts` | The document |
| `POST /drafts` | `document_id`, or `subproject_id` and `filename` | `201 Created` with the draft, or `200 OK` if it exists |
| `GET /drafts` | | Visible drafts without their text |
| `GET /drafts/{draft_id}` | | Text, `version`, `hash`, `base_blob_hash`, `session` |
| `GET /drafts/{draft_id}/diff` | | Difference between the live document and the draft |
| `DELETE /drafts/{draft_id}` | | `200 OK` |
| `POST /drafts/{draft_id}/changes` | Section 7.1 | `{ "version", "hash" }` |
| `GET /drafts/{draft_id}/stream` | `?version=&session=` | `application/x-ndjson` |
| `POST /drafts/{draft_id}/save` | `expected_hash`; optional `base_blob_hash`, `subproject_id`, `filename`, `summary` | The document, or `HX-Redirect` to it |
| `GET /drafts/{draft_id}/attachments` | | Files that belong to the draft or are linked in its text |
| `POST /drafts/{draft_id}/attachments` | `multipart/form-data` | `201 Created` (section 8.1) |
| `DELETE /drafts/{draft_id}/attachments/{attachment_id}` | | `200 OK`. Only for files of the draft |
| `GET /commits` | `?subproject=&author=&limit=&cursor=` | `{ "commits", "next_cursor" }` |
| `GET /commits/{commit_hash}` | `?path=` returns the diff of one file | The commit and its changes |
| `POST /commits/{commit_hash}/revert` | `expected_commit_hash`, `discard_drafts` | The new commit, or `HEAD` if nothing changed |

`POST /api/preview` also accepts `draft_id` instead of `doc_id`. A cursor is the last commit hash, so new commits do not move the pages.

### 11.3 Errors
| Variant | Code | HTTP | CLI exit code |
| --- | --- | --- | --- |
| `StaleVersion` | `STALE_VERSION` | `409` | `4` |
| `WriteInProgress` | `WRITE_IN_PROGRESS` | `409` | `4` |
| `DraftExists` | `DRAFT_EXISTS` | `409` | `4` |
| `CommitNotFound`, `DraftNotFound`, `AttachmentNotFound` | `NOT_FOUND` | `404` | `3` |
| `AttachmentTooLarge` | `PAYLOAD_TOO_LARGE` | `413` | `2` |
| `BlobIntegrityError` | `STORAGE_CORRUPTION` | `500` | `6` |

`STALE_VERSION` has an additional `details` object, because the Web UI reacts differently to each reason:

```json
{ "error": { "code": "STALE_VERSION", "message": "...", "details": { "reason": "live_changed", "current_hash": "..." } } }
```

The reasons are `document_changed`, `draft_changed`, `live_changed` and `project_changed`.

---

## 12. Modules and Dependencies

| Path | Content |
| --- | --- |
| `src/history/history.rs` | Commits, `HEAD`, project history, document history, revert |
| `src/history/blobs.rs` | Snapshots, reverse diffs, integrity check |
| `src/history/trees.rs` | Trees and comparing two of them |
| `src/history/diff.rs` | Lines for the side-by-side view |
| `src/document/changes.rs` | `apply_changes` (section 4) |
| `src/draft/draft.rs` | Create, save and discard drafts |
| `src/draft/changeset.rs` | Checks and applies a `ChangeSet` |
| `src/draft/session.rs` | Recent changes and open streams of each draft |
| `src/attachment/attachment.rs` | Upload, file types, ownership, cleanup |
| `src/attachment/links.rs` | Finds and rewrites `_assets/` links |
| `src/server/history_pages.rs`, `src/server/draft_api.rs` | New handlers |
| `src/server/views/history.rs` | Project history, commit, versions, diff |
| `frontend/src/pages/editor.ts`, `frontend/src/editor/*.ts` | CodeMirror, connection, uploads |
| `frontend/styles/pages/history.scss` | Styles of the new pages |

- **Rust**: `zstd`, `diffy` (creates and applies diffs, and its hunks are enough for the side-by-side view, so `similar` is not needed), `tokio-stream` with `sync`, and the `multipart` feature of `axum`.
- **Frontend**: `@codemirror/state`, `view`, `commands`, `lang-markdown` and `collab`.

---

## 13. Implementation Order

Each step leaves the app working. Commit only when the user asks, not after each step.

1. **Migration and table check** (section 2): `db/database.rs`, `db/migrations.rs`.
2. **History storage** (sections 3.1 to 3.4): new `history/`.
3. **Fix the scan and create commits for outside changes** (sections 3.5 and 3.6): `discovery/reconcile.rs`, `document/document.rs`.
4. **One write path** (section 4): `document/changes.rs`, `document/document.rs`, `engine.rs`.
5. **Expected hashes and file locks** (section 5): `engine.rs`, `error.rs`, `server/api.rs`, and the hash in all forms and buttons of `views/`. The current editor sends it too.
6. **Rebuild with history** (section 10): `discovery/recovery.rs`. This comes early, so that there is no version of the app that loses history in a repair.
7. **Attachments without upload** (sections 8.2 to 8.5): new `attachment/`, `markdown/markdown.rs`, `server/links.rs`. Files added by hand are displayed and are in the history.
8. **Project history, commits, document history and revert** (sections 9.4 and 9.5).
9. **Drafts and shared editing on the server** (sections 6 and 7): new `draft/`, `server/draft_api.rs`, and ending the streams in `server/server.rs`. Extend the rebuild to drafts.
10. **New editor** (sections 6.2, 7.4, 9.1 to 9.3): `editor.ts`, `views/document.rs`, `views/project.rs`.
11. **Upload, paste and drop** (sections 8.1 and 8.6).
12. **Update documents**:
    - `README.md` and this file: the status.
    - `notes.md`: the decisions from section 1.3, that live edits are rejected while a draft exists (sections 5.1, 5.6 and 7.2 there, which let agents edit the live document at any time), the length of the short ID, and that a file linked by a live document is always live (section 3.4 there). Also the statement in section 2.1 that `knowledge.db` can always be rebuilt from the files, which is no longer true for history and drafts.
    - Phase 1 spec: schema version, document API, routes, errors, editor and module layout.
    - Phase 2 spec: the rebuild (section 3.3), the confirmation text (section 4.1), and the unsaved text (section 4.4).

---

## 14. Verification & Acceptance Criteria

Check these against a running server with a throwaway data directory. Following the project rules, unit tests are added only on request.

1. **Upgrade**
   - A project from Phase 2 loads without an issue and has one commit `Initial import`. No file is changed, and all IDs stay the same. A second scan creates no commit.
2. **History**
   - Create, save, rename, move and delete each create one commit with the right files. Saving without a change creates none.
   - After 50 saves of one document, every version can be opened, and its hash matches.
   - After changing a document from A to B and back to A several times, both versions can still be read.
   - An outside edit is one `external_fs` commit after **Rescan**, and also after opening the document. An outside rename keeps the history.
   - Saving documents in a loop while clicking **Rescan** creates no `external_fs` commit.
   - A file without read permission is not shown as deleted after **Rescan**.
   - A blob that was changed by hand in the database returns `STORAGE_CORRUPTION` and is not displayed.
3. **Conflicts**
   - Updating, renaming, moving or deleting with an old hash returns `409 STALE_VERSION` and changes nothing.
   - If the file was edited outside the app after the page was opened, a save is rejected, and the outside text is in the history.
   - Of two simultaneous updates with the same hash, exactly one succeeds.
   - If one file of a change to several files cannot be written, all files and the database are as before.
4. **Drafts**
   - Opening and closing the editor without typing leaves no badge, banner or commit.
   - Typed text is still there after closing the tab and after restarting the server. The file and the document page do not change until **Save to Live**.
   - With a changed draft, updating, renaming or moving the document, or restoring it without the confirmed path, returns `409 DRAFT_EXISTS` and changes nothing. After saving or discarding, it works. An open editor without changes blocks nothing and shows the new live text.
   - A revert that would change a document with a draft names it in the confirmation and removes the draft. Without the confirmed path, the request changes nothing. Drafts of unaffected documents stay.
   - After an outside edit and a **Rescan**, there is one `external_fs` commit, the draft is unchanged, and the open editor shows the note. It is still shown after a reload. Saving replaces the outside version, which stays in the history.
   - If the outside edit was not noticed before the save, the first save returns `409`, writes nothing and shows the note. The second save works.
   - After an outside rename, the draft belongs to the renamed document.
   - Deleting a document in the app, or outside with a **Rescan**, deletes its draft and the uploaded files of the draft. An editor that was still open says so and keeps the text. Saving there returns `404` and creates no file or folder.
   - A new document can be written, closed, found on the project page, continued and saved.
5. **Shared editing**
   - Two browser windows with the same draft show each other's text within a second, also with emoji and line breaks. Undo removes only the user's own text.
   - After stopping the server for a minute while typing in both, both windows show the same text again and no text is lost.
   - Eight open editor tabs do not block other pages.
   - With an open editor, Ctrl+C stops the server immediately, and the database can be rebuilt and the project deleted without a `503`.
   - Saving in one window shows a notice in the other. Unsent text there can be continued in a new draft.
6. **Attachments**
   - Dropped and pasted images appear in the preview, and after saving on the document page. In a nested subproject this works too.
   - A file that was uploaded but not linked is deleted on save. **Discard Draft** deletes all files of the draft, and a live file that its text linked to only if no document and no other draft links to it.
   - An image linked by two documents stays until the second link is removed. An image that a draft still links to also stays.
   - Removing an image link outside the app and clicking **Rescan** does not delete the image.
   - Moving a document into a subproject, and into another project, keeps its images.
   - An old version of a document shows its deleted image. Restoring that version creates the file again with identical bytes.
   - An uploaded SVG with a script does not run it, also when opened directly. An HTML file is downloaded.
   - A file of more than 50 MB returns `413` and leaves no temporary file.
7. **History and revert**
   - The filters work alone and together.
   - **Compare** with **From** newer than **To**, or equal to it, shows an error.
   - After ten commits that create, change, rename, move and delete documents, reverting to the first of them restores exactly the old bytes, paths, IDs and images, and creates one commit. Documents created later are gone.
   - Reverting to a commit further back works after that. Reverting to the commit from before the first revert brings everything back.
   - Two documents that swapped their names are swapped back.
   - An outside edit that was not scanned yet is in the history after a revert attempt. That attempt returns `409 STALE_VERSION` and changes no file.
   - If one old blob is damaged, nothing is reverted and the message names the file.
   - Restoring one file changes no other document. A deleted document can be restored from the commit that deleted it.
8. **Rebuild**
   - After `DROP TABLE documents`, a rebuild keeps all history, drafts and attachments.
   - After one page of the database file is overwritten, the project loads, and every version that is still listed can be opened or says that it cannot be read.
   - With a file of random bytes, the project loads with a new history.
9. **Build**
   - `cargo test`, `cargo clippy`, `pnpm typecheck` and `pnpm build` pass.
