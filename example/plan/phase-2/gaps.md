# Phase 2 Open Gaps

Problems that the [Phase 2 spec](spec.md) does not cover yet, checked on 2026-12-26 against the code at `abba438c` (branch `enhancement/phase-1-rework`). The matching Phase 1 findings are in [`phase-1/gaps.md`](../phase-1/gaps.md), section 2.

**Every item here needs a decision from the user.** Until then, do not change the code, the spec or the tests for it.

## 1. A read-only `knowledge.db` looks healthy

**Status**: open. Reproduced with file mode `444` on macOS.

### 1.1 What happens

| Situation | Result |
| --- | --- |
| Nothing changed on disk since the last scan | The project loads as `Healthy` with no issue |
| Create, update, rename or delete a document in that project | `500 INTERNAL_ERROR`: `attempt to write a readonly database`. The `.md` files stay unchanged |
| A file was added on disk, then a scan | `corrupted_database`, although the database is intact |

The user sees a healthy project in which nothing can be saved, and gets no hint about the cause.

### 1.2 Why the planned fix is not enough
Section 2.1 of the spec sorts SQLite errors into "unavailable" and "corrupted", and `ReadOnly` is in the "unavailable" list. This fixes the third row above. In the first row there is no error to sort: SQLite opens the file read-only without complaint, and a scan that finds no changes writes nothing.

The acceptance criteria in section 6, item 3 cover a locked database, one without read permission and one with a newer version, but not a read-only one.

### 1.3 Proposed change
1. In `open_project_db`, check `conn.is_readonly("main")` after opening. If it is true, return `DatabaseUnavailable`, so the project shows `database_unavailable` and no rebuild button.
2. Do not use `BEGIN IMMEDIATE` as the check. It succeeds on a read-only file; only a real write fails.
3. Name `knowledge.db-wal` and `knowledge.db-shm` in the manual hint. SQLite creates them with the mode of the database, and they can stay behind after the app stops. When they exist, making only `knowledge.db` writable is not enough: **Rescan** and a restart both still fail until all three files are writable.
4. Add a read-only database to section 2.1 and to the acceptance criteria in section 6, item 3.

### 1.4 Decision needed
Should a read-only project be locked, or stay readable?

- **Lock it (proposed)**: matches how the spec treats every other unavailable database, and needs no new state. The documents cannot be viewed in the app until the permission is fixed.
- **Keep it readable with a warning**: documents stay visible, but saving still has to be blocked with a clear message, and a scan that finds changes still fails. This needs more work than the spec plans.

### 1.5 Tests
Both are in `src/discovery/discovery.rs`, marked `EXPECTED FAILURE`:

- `a_read_only_database_is_reported`: covers the first row in 1.1. It accepts either choice in 1.4.
- `a_read_only_database_with_pending_changes_is_not_corrupted`: covers the third row.

The failed saves and the `-wal` and `-shm` behavior were checked with a temporary test that is not in the repository.
