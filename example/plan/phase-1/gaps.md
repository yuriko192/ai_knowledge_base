# Phase 1 Gaps

The code was compared with the [Phase 1 spec](spec.md) and the [Phase 2 spec](../phase-2/spec.md) at `a3589e9c` on 2026-12-26. All 15 gaps found then were resolved on 2026-12-27. Each has a test, and `cargo test` must pass without failures. Two related gaps, found later, are also resolved (sections 4 and 5). No gap is open.

## 1. Code did not match the Phase 1 spec

**Status**: resolved.

| # | Spec | Problem | Now | Test |
| --- | --- | --- | --- | --- |
| 1.1 | 6.2 | Of two simultaneous subproject renames, only the second was saved in `config.yaml` | Every config change reads `config.yaml` from disk after it takes the write lock, and the lock survives a rescan | `simultaneous_renames_are_all_saved` |
| 1.2 | 7 | No script warning for an event handler between two comments | Only complete comments are skipped, not the whole line | `handlers_between_two_comments_are_still_reported` |
| 1.3 | 7 | No script warning for short names such as `oncut=` | Names with three or more letters after `on` count | `handlers_with_short_names_are_reported` |
| 1.4 | 9 | Listing the documents of an unknown subproject returned an empty list | Returns `NOT_FOUND` | `listing_an_unknown_subproject_is_an_error` |
| 1.5 | 6.2 | Renaming `École` to `école` failed on a case-insensitive filesystem | Works for all letters | `a_case_only_rename_works_for_non_ascii_names` |
| 1.6 | 5.1 | Timestamps lost trailing zeros (`.12Z`) | Always three digits (`.120Z`) | `timestamps_always_have_three_fraction_digits` |
| 1.7 | 4.2 | Creating a document in a configured but missing folder stored the folder name | Stores the display name from `config.yaml` | `a_document_in_a_configured_folder_uses_its_display_name` |
| 1.8 | 3.5 | Reordering changed CRLF to LF in `_index.md` | Spec changed: every file the app writes uses LF | `reordering_writes_unix_line_endings` |
| 1.9 | 6.1 | A frontmatter edit wrote CRLF fences into an LF file, and added a newline after a closing fence at the end of the file | Spec changed: every file the app writes uses LF. No final newline is added | `saved_documents_use_unix_line_endings`, `a_field_edit_does_not_add_a_final_newline` |

## 2. A healthy `knowledge.db` was reported as corrupted

**Status**: resolved.

These cases now report `database_unavailable`, as described in Phase 2 spec section 2.1. The hint no longer tells the user to remove a database that may be healthy.

| # | Cause | Test |
| --- | --- | --- |
| 2.1 | Another process holds a write lock for more than 5 seconds | `a_database_with_a_write_lock_is_not_corrupted` |
| 2.2 | Another process holds an exclusive lock | `a_database_with_an_exclusive_lock_is_not_corrupted` |
| 2.3 | No permission to open the file | `a_database_without_permission_is_not_corrupted` |
| 2.4 | `schema_version` is newer than supported | `a_database_from_a_newer_version_is_not_corrupted` |
| 2.5 | The file is read-only and the scan has something to write | `a_read_only_database_with_pending_changes_is_not_corrupted` |
| 2.6 | The file is read-only and nothing changed on disk | `a_read_only_database_is_reported` |

A project with a read-only database (2.5 and 2.6) is locked until the permission is fixed; see [`phase-2/gaps.md`](../phase-2/gaps.md).

## 3. Specs that disagreed

**Status**: resolved.

The Phase 1 spec counted a missing permission (2.3) and a newer `schema_version` (2.4) as corruption, and the Phase 2 spec did not. The Phase 1 spec, sections 4.1, 4.2, 5.2 and 9, now follows the Phase 2 spec.

## 4. A healthy `global.db` was reported as corrupted

**Status**: resolved on 2026-12-27. Checked with the `status` command; there is no automated test for it.

- **Problem**: `open_global_db` reported every failure to open the file as `Database corruption detected`, including a missing permission or an exclusive lock. A user who then deleted the healthy file would get new project IDs, so old URLs would return `404`.
- **Fix**: it uses `classify_db_error`, as `open_project_db` does. These cases now report `Database unavailable`. The application still stops with exit code 6. An ordinary write lock does not stop it.

## 5. A read-only `global.db` gave an unclear error

**Status**: resolved on 2026-12-27. Checked with the `status` command; there is no automated test for it.

- **Problem**: with a read-only `global.db` and a new project folder to register, the application stopped with exit code 1 and `Database error: attempt to write a readonly database`. The message did not name the file, although section 4.1 of the spec asks for that and for exit code 6.
- **Fix**: `ensure_project_id` also uses `classify_db_error`, so the error is `Database unavailable`, names the file and has exit code 6. The same applies if another process holds a write lock for more than 5 seconds.
- **Unchanged**: if nothing has to be written, the application starts with a read-only `global.db`.
