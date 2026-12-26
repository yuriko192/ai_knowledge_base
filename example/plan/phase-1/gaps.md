# Phase 1 Open Gaps

Compares the code at `a3589e9c` (branch `enhancement/phase-1-rework`) with the [Phase 1 spec](spec.md) and the [Phase 2 spec](../phase-2/spec.md), checked on 2026-12-26. Older findings, now resolved, are in [`drift.md`](drift.md).

**Every item here needs a decision from the user**: fix the code, or change the spec. Until then, do not change the code, the spec or the tests for it.

Each gap has at least one test that fails on purpose, marked `EXPECTED FAILURE`. `cargo test` therefore reports 15 failures. Any other failure is a real regression.

```sh
cargo test --no-fail-fast                 # without the flag, the CLI tests do not run
grep -rn -A1 "EXPECTED FAILURE" src       # list the marked tests
```

After a decision, remove the marker comment from the test and update the item here.

## 1. Code does not match the Phase 1 spec

Most serious first. All items are open.

| # | Spec | Expected | Actual | Test |
| --- | --- | --- | --- | --- |
| 1.1 | 6.2 | Simultaneous changes to one project are all saved | When two subprojects are renamed at the same time, the second rename overwrites the first in `config.yaml` | `simultaneous_renames_are_all_saved` |
| 1.2 | 7 | An inline event handler causes a script warning | No warning for `<!-- a --><img src=x onerror=alert(1)><!-- b -->` | `handlers_between_two_comments_are_still_reported` |
| 1.3 | 7 | An inline event handler causes a script warning | No warning for short names such as `oncut=` | `handlers_with_short_names_are_reported` |
| 1.4 | 9 | An unknown subproject ID returns `NOT_FOUND` | Listing its documents returns an empty list | `listing_an_unknown_subproject_is_an_error` |
| 1.5 | 6.2 | A case-only rename works | `École` to `école` fails with `AlreadyExists` on a case-insensitive filesystem, such as the macOS default | `a_case_only_rename_works_for_non_ascii_names` |
| 1.6 | 5.1 | Timestamps have millisecond precision, as in `.123Z` | Trailing zeros are dropped: `.120Z` is stored as `.12Z` | `timestamps_always_have_three_fraction_digits` |
| 1.7 | 4.2 | A subproject uses its display name from `config.yaml` | Creating a document in a configured but missing folder stores the folder name until the next rescan | `a_document_in_a_configured_folder_uses_its_display_name` |
| 1.8 | 3.5 | Reordering keeps all other content of `_index.md` | CRLF line endings become LF in the whole file | `reordering_keeps_windows_line_endings` |
| 1.9 | 6.1 | A frontmatter edit leaves all other lines byte for byte | If the body has any CRLF, the frontmatter fences and the edited line change from LF to CRLF | `a_field_edit_keeps_the_line_endings_of_other_lines` |

- **1.1**: the project config is read before the write lock is taken, so the second rename starts from an old copy. `create_subproject` and `rename_project` use the same pattern, but no test covers them.
- **1.2 and 1.3**: only the warning is missing. The HTML is still escaped, so no script runs.

## 2. A healthy `knowledge.db` is reported as corrupted

In each case below the database was intact: it loaded again with the same document ID once the cause was removed.

| # | Cause | Reported now | SQLite error code | Test |
| --- | --- | --- | --- | --- |
| 2.1 | Another process holds a write lock for more than 5 seconds | `corrupted_database` | `DatabaseBusy` | `a_database_with_a_write_lock_is_not_corrupted` |
| 2.2 | Another process holds an exclusive lock | `corrupted_database` | `DatabaseBusy` | `a_database_with_an_exclusive_lock_is_not_corrupted` |
| 2.3 | No permission to open the file | `corrupted_database` | `CannotOpen` | `a_database_without_permission_is_not_corrupted` |
| 2.4 | `schema_version` is newer than supported | `corrupted_database` | None (`UnsupportedSchemaVersion`) | `a_database_from_a_newer_version_is_not_corrupted` |
| 2.5 | The file is read-only and the scan has something to write | `corrupted_database` | `ReadOnly` | `a_read_only_database_with_pending_changes_is_not_corrupted` |
| 2.6 | The file is read-only and nothing changed on disk | `Healthy`, but every save fails | `ReadOnly`, only when saving | `a_read_only_database_is_reported` |

- **Risk today**: except for 2.4 and 2.6, the manual hint tells the user to inspect or remove the database, although it is healthy.
- **Risk in Phase 2**: a rebuild button on `corrupted_database` would replace a healthy database.
- **Proposed fix**: `database_unavailable` in Phase 2 spec section 2.1. The error codes above separate 2.1 to 2.5 from real damage.
- **Not covered by that fix**: 2.6, because discovery gets no error. It needs a write check when the database is opened, and the Phase 2 spec does not mention it yet.
- A file that is not a database, or one without the `documents` table, is correctly reported as corrupted (`damaged_databases_are_reported_as_corrupted`, which passes).

## 3. Specs that disagree

| Case | Phase 1 spec, section 4.1 | Phase 2 spec, section 2.1 |
| --- | --- | --- |
| No permission (2.3) | `CorruptedDatabase`, which includes "unreadable" | `DatabaseUnavailable` |
| Newer `schema_version` (2.4) | `CorruptedDatabase`, which includes "unsupported schema version" (also in 4.2 and 5.2) | `DatabaseUnavailable` |

For these two cases the code follows the Phase 1 spec, so they are not Phase 1 bugs. The tests follow the Phase 2 spec. Step 6 of the Phase 2 implementation order already plans to update sections 4.1, 4.2 and 9 of the Phase 1 spec, but not 5.2.

The Phase 1 spec does not name locked or read-only databases.
