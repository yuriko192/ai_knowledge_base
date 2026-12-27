# Phase 4 Specification — File Watcher

> **Source design**: [`notes.md`](../notes.md) (Sections 2.2 and 5.4, and Section 10 — *Phase 4: File Watcher*)
> **Builds on**: [`phase-1/spec.md`](../phase-1/spec.md), [`phase-2/spec.md`](../phase-2/spec.md) and [`phase-3/spec.md`](../phase-3/spec.md)
> **Status**: Implemented.

---

## 1. Objective & Scope

The app can already record outside changes, but only when the user clicks **Rescan** or opens the document. Phase 4 watches the data directory, starts that scan by itself, and updates open pages.

### 1.1 In Scope
- **Watching** the whole data directory, and scanning a changed project every 5 seconds (sections 2 and 3).
- **Project folders and `config.yaml` files** that appear, change or disappear (section 3.4).
- **Better recognition of documents**: a file that comes back keeps its ID, and renames are also found by `confluence_page_id` (section 4).
- **Live pages**: sidebar, health banner and content follow the change without a reload (section 5).
- **A signal after every change** that Phase 6 uses to update the search index (section 5.1).
- **A visible notice** when watching does not work (section 6).

### 1.2 Out of Scope
| Feature | Reason |
| --- | --- |
| Recognizing a renamed subproject folder | Its documents keep their IDs and history. The folder gets a new ID, and a name set in `config.yaml` is reported as a missing subproject, as today. |
| Joining several outside edits into one commit | Changes within 5 seconds are one commit. Someone who edits for a minute can create several. Commits cannot be changed later. |
| Network drives and some container mounts | The operating system does not report changes made on another computer. **Rescan** still works. |
| Replacing `knowledge.db` while the server runs | The app has the file open. Stop the server first. |
| Following symlinks | Phase 13. Scans skip them, and so does the watcher. |
| Live updates of draft banners and draft lists | They change with the next update or reload. |
| Showing an image that was replaced under the same name | The page itself does not change, so the new image appears after a reload. The change is in the history. |

### 1.3 Decisions the Notes Leave Open
| Question | Decision |
| --- | --- |
| Update only the changed files, or scan the project? | Scan the project (section 3.1). Events are incomplete, and the scan already does everything needed. |
| `notify-debouncer-mini`, as in the notes? | No, only `notify`. The debouncer waits per file, so one `git checkout` could become several commits. The app waits per project (section 3.2). |
| How often is a project scanned? | Every 5 seconds while files change, and not at all without changes (section 3.2). |
| What happens to a draft when its file is deleted outside the app? | It is deleted too, as in Phase 3 (section 3.5). |
| Which pages update by themselves? | All except the editor, and never over something the user is doing (section 5.3). |

---

## 2. Watching

One recursive `notify` watcher on `<data_dir>`, started by `run_server`. The commands `init` and `status` do not watch.

```rust
Config::default()
    .with_event_kinds(EventKindMask::CORE)
    .with_follow_symlinks(false)
```

- **`CORE` is required.** By default, `notify` also reports when a file is opened. Every scan opens all files, so each scan would start the next one.
- **Start**: start the watcher first, then scan everything once. A change made between the scan in `KnowledgeEngine::open` and the start of the watcher would otherwise be missed.
- **Stop**: the watcher ends with the server and must not delay Ctrl+C.

This was tested on Linux with a scratch program and `notify` 9.0.1:

| Case | Result |
| --- | --- |
| Reading a file or folder | Reported by default, not with `CORE` |
| Renamed subproject or project folder | Both paths are reported, and later changes in it have the new path |
| New nested folders with a file written right away | **Only the folders are reported, not the file** |
| Change behind a symlink | Not reported |
| More events than the queue of the system can hold | One event with `need_rescan()` and no path |

### 2.1 Which Events Count
The path of an event, relative to `<data_dir>`, decides what is scanned:

| Path | Effect |
| --- | --- |
| Any part starts with `.` (`.trash/`, `.git/`, temporary files) | Ignored |
| `global.db*`, `<project>/knowledge.db*`, `<project>/knowledge.corrupt-*` | Ignored |
| `config.yaml` | Scan everything and reload the global settings |
| Any other file directly in `<data_dir>` | Ignored |
| `<project>` or anything else in it | Scan this project |
| Event with `need_rescan()` | Scan everything |

- A rename has two paths, and both count. Moving a folder to `.trash/` therefore scans the project it came from.
- Ignored events still matter for a folder that is not loaded yet (section 3.2).
- The app's own saves are not filtered out. The scan after them finds nothing new and creates no commit.

---

## 3. Scanning

### 3.1 Scan the Whole Project
The scan is the one that **Rescan** uses (`discover_with`). It compares the files with the database and does not need to know what the events said. This is necessary, because events can be missing (section 2). It also makes one commit for everything that changed.

Measured with a release build:

| Project | Scan without changes | Scan after one edit |
| --- | --- | --- |
| 100 documents | 5 ms | 6 ms |
| 1,000 documents | 40 ms | 42 ms |
| 1,000 documents and 100 MB of attachments | 130 ms | 131 ms |

Attachments are read completely, and so is the database, which contains them again. A project with 1 GB of them would need about a second for each scan. Pages can still be read during that time, but saves wait. This is accepted for now.

### 3.2 When a Scan Starts
| Project | Scan |
| --- | --- |
| Loaded | 5 seconds after the first event that counts. If changes continue, every 5 seconds. |
| Not loaded, for example a new folder | After 5 seconds without **any** event in the folder, including ignored ones |

- Without events there is no scan, so an idle server does not read any files.
- Everything that changed within the 5 seconds becomes one commit. A longer `git checkout` can become more than one.
- The time starts with the first event and is not a fixed clock. A file that a program deletes and writes again while saving is therefore normally complete when the scan starts.
- **Why new folders wait for the copy to end**: while a project folder is copied, its `config.yaml` can arrive before its `knowledge.db`. A scan at that moment would create a new database, and the copy would then overwrite it while it is open.

### 3.3 Running a Scan
New engine function `scan_outside_changes(slug)`:

1. Take `recovery_lock`, then the `write_lock` if the project is loaded. This is the order from the Phase 3 spec, section 5.2. With both locks, the scan cannot run in the middle of a repair, a delete or a settings change.
2. Scan with `CommitInfo::external()`. The scan blocks its thread, so it must not run on a thread that serves requests.
3. Register the result, update the open editors (`sync_sessions`), and publish the change (section 5.1).

- **One scan at a time.** Events that arrive during a scan start another one afterwards.
- **Database busy**: a scan can fail with `DatabaseUnavailable` because another program holds the lock for a moment. **Rescan** then shows the project as broken. An automatic scan must not do this, because nobody would click **Rescan** to repair it. If the project was loaded, it stays loaded, and the scan is tried again after 5 seconds.
- **`create_project` must take `recovery_lock` too.** It does not today, so a scan could see the new folder before its `config.yaml` exists.

### 3.4 Folders and Settings
| Outside change | Result |
| --- | --- |
| New subproject folder, also an empty one | Appears in the sidebar |
| Deleted subproject folder | Disappears. If `config.yaml` lists it, the known warning with its two repair buttons is shown. |
| `<project>/config.yaml` changed | New name and settings. If it is invalid, the project is shown with the exact error, and loads again as soon as the file is fixed. |
| `_index.md` changed | New order, no commit |
| New folder in `<data_dir>` | Loaded as a project, or shown with **Initialize** if it has no `config.yaml` |
| Project folder deleted | The project disappears |
| Project folder renamed | Same project with the same UUID and URLs |
| `<data_dir>/config.yaml` changed | New settings and a scan of everything. `host` and `port` need a restart. If it is invalid, the last valid settings stay active, and the notice from section 6 shows the error. |

- **Order for renamed projects**: a folder that is gone is not scanned while a new folder is still waiting. The new folder then takes over the UUID before the old name is forgotten, even if files in it are still being written.
- **Missing data directory**: if `<data_dir>` itself cannot be read, for example because a drive was removed, nothing is scanned and no project is removed.

### 3.5 Drafts of Deleted Documents
If a file is deleted outside the app, the scan that notices it also deletes the draft of the document and the files that belong only to the draft. This is the rule from the Phase 3 spec, section 6.5, and the scan already does it.

- Open editors receive `closed` with the reason `deleted`. They become read-only and keep the text, so it can be copied.
- A renamed or moved file is not a deletion. Its draft follows it.
- **The draft cannot be restored.** This now happens without a click. If `git checkout` removes a file and brings it back after the scan, the document is there again, but its draft is gone.

---

## 4. Changes to the Scan

The two rules below apply to every scan, including **Rescan**.

### 4.1 Keep the ID of a File That Comes Back
A document without an `id` in its file gets a new ID when it comes back. Its URL and history would be lost.

When a scan finds a new file without an `id`, it looks at the newest `commit_changes` row for this path. If that row deleted a document with **exactly the same content**, and no other document uses its ID, the file gets this ID again. If the content is different, it counts as a new document.

### 4.2 Renames by `confluence_page_id`
The scan recognizes a rename by the `id` in the file and by identical content. The notes add a third sign, the `confluence_page_id` in the frontmatter. It is checked last, and only for documents that are still unmatched:

- The old value is read from the last text of the deleted document in `blobs`, so no new column is needed.
- A value that appears in more than one deleted or more than one added file is ignored.

---

## 5. Live Pages

### 5.1 Signal After Every Change
The engine keeps a revision: a random ID of this server start and a counter, for example `k3f9-42`. It is published with `tokio::sync::watch`, so a slow receiver only misses intermediate numbers.

`publish(slug)` is called at the end of every scan and of every engine function that changes live files, folders, settings or the order. It is also called when opening a document has recorded an outside edit. It increases the counter only if one of these differs from the last call for this project: the hash of `HEAD`, name, health, issues, subprojects, or order.

**For Phase 6**: the search index subscribes to the same signal. It does not say what changed. The index stores the last commit that it processed for each project and works through the newer ones. A missed signal or a crash therefore loses nothing.

### 5.2 Stream
`GET /api/events?revision=k3f9-42` stays open and returns one JSON object per line: `{ "revision": "k3f9-43" }`.

- Every page contains the revision from **before** its data was read. If the current one differs when the stream opens, it is sent immediately. This covers changes during loading, while a tab was hidden, and after a restart.
- The rules for open connections from the Phase 3 spec, section 7.3, apply here too: no `ProjectHandle`, end on shutdown, close in hidden tabs, an empty line every 15 seconds, and the same waiting times for reconnecting.
- The editor does not open this stream. It already has one, and a browser opens at most 6 connections to a server.
- It uses `fetch`, because `EventSource` cannot send the signature headers of Phase 5.

### 5.3 Updating a Page
After a new revision, the browser loads its own address again in the background and replaces only the parts that changed. No additional HTML routes are needed.

The server marks five parts with `data-live` and a hash of their HTML: the issue counters in the top bar, the sidebar, the main content, the table of contents, and the dialogs of a document page. A part with the same hash is not touched. This means that a change in another project does not disturb the reader.

| Part | Not replaced while |
| --- | --- |
| Sidebar | An item is being dragged or a menu in it is open. It is replaced afterwards. |
| Main content | A dialog or rename field is open, a form has changed values, or text is selected |
| Dialogs | A dialog or rename field is open. They are replaced afterwards. |

If the main content cannot be replaced, a bar appears above it: `This page has changed.` **Reload**. The user decides when.

- Scroll position and collapsed folders stay. Relative times, the move dialog and the rename field are set up again after the replacement.
- **Different kind of page**: if the new page needs other styles, scripts or parts, for example because a broken project was fixed, the browser reloads it completely. The conditions for replacing the main content apply here too.
- Only one request runs at a time. If a newer revision arrives meanwhile, the page is loaded once more.
- **Page is gone** (`404`): the content stays readable, and the bar says `This document was deleted.` or `This page no longer exists.` with a link to the project, or to the dashboard if the project is gone.
- Changes in the app are shown in other tabs in the same way.
- Old versions and commits never change, so their content is never replaced.

---

## 6. When Watching Does Not Work

The watcher can fail to start or stop later, for example when the system limit for watched folders is reached (`MaxFilesWatch`).

- The server keeps running. Every page shows a notice: `Changes made outside the app are not noticed automatically: <reason>. Click Rescan after you change files.`
- A single folder that cannot be watched, for example without permission to read it, is only logged. The other folders are still watched.
- For `MaxFilesWatch`, the notice names the setting `fs.inotify.max_user_watches`.
- The app tries again every 60 seconds. After a successful start it scans everything, and the notice disappears.
- The check of open drafts every 2 seconds (`check_open_drafts`, Phase 3 spec, section 6.4) runs only during this time. Otherwise the watcher replaces it. The note then appears after about 5 seconds instead of 2. **Save to Live** still compares the file first, so it cannot replace an unseen version.

---

## 7. Modules and Dependencies

| Path | Change |
| --- | --- |
| `src/watcher/watcher.rs` | New: `notify`, waiting times, restart after a failure |
| `src/watcher/events.rs` | New: path to effect (section 2.1) |
| `src/engine.rs` | `scan_outside_changes`, `publish`, revision, lock in `create_project` |
| `src/discovery/reconcile.rs` | Section 4 |
| `src/server/server.rs`, `src/server/api.rs` | Start of the watcher, `GET /api/events`, end of the streams |
| `src/server/views/layout.rs` | `data-live` parts, revision, notice |
| `frontend/src/stream.ts` | New: reading and reconnecting, moved out of `editor/connection.ts` and used by both |
| `frontend/src/live.ts` | New: section 5.3, part of `app.js` |

- **Rust**: `notify` 9. It needs Rust 1.91 or newer.
- **Database**: no migration. The schema version stays `3`.
- **Errors**: no new error codes.

---

## 8. Implementation Order

Each step leaves the app working. Commit only when the user asks, not after each step.

1. **Recognizing documents** (section 4).
2. **Engine** (sections 3.3 and 5.1): `scan_outside_changes`, `publish`, and the lock in `create_project`.
3. **Watcher** (sections 2, 3 and 6), without the notice.
4. **Stream and live pages** (sections 5.2 and 5.3), and the notice.
5. **Update documents**:
   - `README.md` and this file: the status. `README.md` also names the debouncer in its technology table.
   - `notes.md`: in Phase 10, the periodic refresh of the sidebar is no longer needed, because of section 5.3. The waiting time, the draft rule and the use of `notify` are already updated.
   - Phase 3 spec: the check every 2 seconds (section 6.4).

---

## 9. Verification & Acceptance Criteria

Check these against a running server with a throwaway data directory. Following the project rules, unit tests are added only on request.

1. **Documents**
   - Creating, editing, renaming and deleting a `.md` file outside the app each create one `external_fs` commit within 7 seconds, without a click.
   - A renamed file keeps its ID, URL and history. This also works if it was edited at the same time and has an `id`, or a `confluence_page_id`.
   - `mkdir -p a/b/c` followed immediately by writing `a/b/c/x.md` records the file.
   - Changing 200 files with one `git checkout` that takes less than 5 seconds creates one commit.
   - A file that is written every 100 ms is recorded about every 5 seconds.
2. **No endless scans**
   - Without changes, the server does not scan again. Check this with a log line for each scan, for one minute with a page and an editor open.
   - Saving in the app creates exactly one commit, with `user` as the author.
   - Typing in a draft starts no scan.
3. **Projects and settings**
   - Every row of the table in section 3.4 works without **Rescan**.
   - Copying a project folder with a `knowledge.db` of 100 MB or more into the data directory keeps its complete history.
   - Moving a project back from `.trash/` loads it with its old URL.
   - Creating projects in the app in a loop never shows a missing `config.yaml`.
   - While another program holds a write lock on `knowledge.db` for 20 seconds, the project stays usable for reading. The outside change is recorded afterwards.
4. **Drafts**
   - Deleting a file outside the app deletes its draft and the files that belong only to it. The open editor says so, becomes read-only and keeps the text.
   - Renaming a file outside the app keeps its draft.
   - A file without an `id` that is deleted and restored with the same content keeps its ID and history.
   - An outside edit shows the note in an open editor within 7 seconds, without the check every 2 seconds.
5. **Live pages**
   - Sidebar, project page, document page, history and health banner show an outside change within 7 seconds. Scroll position and collapsed folders stay.
   - An open dialog, a started rename, a half-filled form and selected text are not lost. The bar appears instead.
   - Reading a document while another project changes does not touch the content.
   - A tab that was hidden during a change shows it when it is visible again. After a server restart, open pages reconnect.
   - Deleting the open document outside the app keeps the text on the page and shows the bar.
   - Eight open tabs do not block other pages, and Ctrl+C stops the server immediately.
6. **Failures**
   - With a very low `fs.inotify.max_user_watches`, the server starts and shows the notice. After raising the limit, the notice disappears within about a minute, and missed changes are recorded.
   - After more events than `fs.inotify.max_queued_events` at once, all files are recorded.
   - An invalid `<data_dir>/config.yaml` shows the notice, and the app keeps working.
7. **Build**
   - `cargo test`, `cargo clippy`, `pnpm typecheck` and `pnpm build` pass.
