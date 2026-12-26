# Phase 1 Drift Notes

Compares the code at `120ec4f` (branch `enhancement/phase-1-rework`) with [`notes.md`](../notes.md) and [`spec.md`](spec.md), checked on 2026-12-26. All findings in sections 1 to 5 are now resolved or documented as expected behavior, and both documents were updated to match the code. Only section 6 is left.

Items marked **reproduced** were confirmed against a running server with a throwaway data directory. The others come from reading the code.

## 1. Likely unintended behavior

### 1.1 Saving a document lost or changed user frontmatter (resolved)

Every save parsed and rewrote the whole YAML block (`f23c1ba`), which dropped comments and non-string tags, reformatted numbers and overwrote the user's own `id`, `title` and `created_at`. An update now changes only the `updated_at` line. See spec section 6.1.

### 1.2 Renaming a document did not change its title (resolved)

Creating a document wrote the filename into the frontmatter as `title`, so the title no longer followed a rename. Rule: a frontmatter `title` wins (the usual case for Confluence documents); otherwise the filename is used. The app no longer writes a title taken from the filename.

Renaming a document in the Web UI now changes the frontmatter `title`, if there is one, together with the filename. This also works for documents created before this fix.

### 1.3 The frontmatter `id` did not survive a database rebuild (resolved)

Reconciliation now uses the `id` in the file, and also syncs `created_at` and `updated_at`.

### 1.4 A corrupt `global.db` stops the whole application (expected)

This is intended: `global.db` is shared by all projects, so the application must stop. Only a corrupt project `knowledge.db` is isolated, which already works. The rule is now in spec section 4.1.

### 1.5 Renaming a subproject with a non-ASCII path did not reload the page (resolved)

The subproject ID was its folder path, so the redirect URL for `café` was not ASCII and `hx_redirect` dropped the header. Subprojects now have UUIDs, which are used in URLs and the API. Old path-based subproject URLs return 404.

## 2. Bugs that already exist on `main`

- **Recursive listing matched the wrong folders (resolved)**: `?subproject=a_b&recursive=true` also returned documents from `a-b`. The query now follows subproject IDs instead of matching paths.
- **Some errors were invisible (resolved)**: when Delete or Rescan failed, the message went to a hidden form. Errors from outside a form now appear at the top of the page, and an unreachable server is reported too.

## 3. Deliberate changes missing from the documents (resolved)

| Change | Commit | Now documented in |
| --- | --- | --- |
| `<data_dir>/global.db` maps project slugs to UUIDs | `74e4e2d` | Notes 2.1 and 8.4; spec 3.1 and 5.4 |
| Project URLs and API routes take a UUID; a slug returns 404 | `74e4e2d`, `6fc53e3` | Notes 2.1; spec 8.3 and 8.4 |
| `POST /api/projects/{id}/rename` and `POST /api/projects/{id}/subprojects/rename` | `af32d9a` | Spec 4.3 and 8.4 |
| `POST /api/preview` accepts `project_id` and `doc_id` to resolve local links | `3fe50a0` | Spec 7 and 8.4 |
| Breadcrumbs are above the page title, not in the top bar | `120ec4f` | Notes 7.3; spec 8.3, item 1 |
| The document page shows the filename, not the relative path | `b9e7b7a` | Spec 8.3, item 5 |
| Styles and scripts are split per page | `8435b8d` | Notes 9; spec 2.1, 8.1 and 8.3 |
| `_index.md` ordering | `b32f50b` | Notes 2.1 and 7.3; spec 3.5 |
| New modules: `ordering.rs`, `db/global.rs`, `markdown/links.rs`, `server/links.rs`, `server/views/icons.rs` | several | Spec 2.1 |

## 4. Errors in the documents (resolved)

- `spec.md` had two sections numbered 3.5. Atomic File Persistence is now 3.6.
- `spec.md` said "Phases 2–10", but the roadmap has 12 phases.
- `spec.md` and `README.md` described Phase 1 as not yet implemented.
- `spec.md` listed the preview trigger as `load`; the code uses a custom `refresh-preview` event.
- `spec.md` described the sidebar and project page buttons differently from the current UI.

## 5. Root config in Git (resolved)

The root config, then at `data/config.yaml`, was tracked by Git (`9ffdff8`), but Phase 5 will write the wrapped vault key and the encrypted Confluence credentials to it. It is now ignored, and `example/config.yaml.template` is tracked instead.

## 6. Commits to review

`8053ac0` and `392fcea` have no description. The first only changes formatting. The second only adds a comment in `src/path.rs`.
