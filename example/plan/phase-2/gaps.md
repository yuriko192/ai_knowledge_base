# Phase 2 Gaps

Problems that the [Phase 2 spec](spec.md) did not cover, checked on 2026-12-26 against the code at `abba438c`. No gap is open.

## 1. A read-only `knowledge.db` looked healthy

**Status**: resolved on 2026-12-27, together with the [Phase 1 gaps](../phase-1/gaps.md), section 2.

- **Problem**: SQLite opens a read-only file without an error. The project loaded as `Healthy`, but every save failed with `500 INTERNAL_ERROR`. If a scan had something to write, the project was reported as `corrupted_database`.
- **Decision**: lock the project, like any other with an unavailable database. The alternative was to keep the documents readable with a warning, but then saving and scanning need extra handling.
- **Fix**: `open_project_db` checks `is_readonly` and returns `DatabaseUnavailable`. `BEGIN IMMEDIATE` is not a usable check, because it succeeds on a read-only file.
- **Hint**: it also names `knowledge.db-wal` and `knowledge.db-shm`. SQLite creates them with the mode of the database, and the project stays locked until all three files are writable.
- **Tests**: `a_read_only_database_is_reported` and `a_read_only_database_with_pending_changes_is_not_corrupted` in `src/discovery/discovery.rs`.
