# Phase 1 Drift Notes

Compares the code at `120ec4f` (branch `enhancement/phase-1-rework`) with [`notes.md`](../notes.md) and [`spec.md`](spec.md), checked on 2026-12-26. Sections 1.1 to 1.3 and 1.5 were resolved afterwards, and 1.4 is expected behavior; the rest is still open.

Items marked **reproduced** were confirmed against a running server with a throwaway data directory. The others come from reading the code.

## 1. Likely unintended behavior

### 1.1 Saving a document lost or changed user frontmatter (resolved)

Every save parsed and rewrote the whole YAML block (`f23c1ba`), which dropped comments and non-string tags, reformatted numbers and overwrote the user's own `id`, `title` and `created_at`. An update now changes only the `updated_at` line. See spec section 6.1.

### 1.2 Renaming a document did not change its title (resolved)

Creating a document wrote the filename into the frontmatter as `title`, so the title no longer followed a rename. Rule: a frontmatter `title` wins (the usual case for Confluence documents); otherwise the filename is used. The app no longer writes a title taken from the filename.

Documents created before this fix still have that `title` line, so they keep their title when renamed until the line is removed.

### 1.3 The frontmatter `id` did not survive a database rebuild (resolved)

Reconciliation now uses the `id` in the file, and also syncs `created_at` and `updated_at`.

### 1.4 A corrupt `global.db` stops the whole application (expected)

This is intended: `global.db` is shared by all projects, so the application must stop. Only a corrupt project `knowledge.db` is isolated, which already works. The rule is now in spec section 4.1.

### 1.5 Renaming a subproject with a non-ASCII path did not reload the page (resolved)

The subproject ID was its folder path, so the redirect URL for `café` was not ASCII and `hx_redirect` dropped the header. Subprojects now have UUIDs, which are used in URLs and the API. Old path-based subproject URLs return 404.

## 2. Bugs that already exist on `main`

- **Recursive listing matched the wrong folders (resolved)**: `?subproject=a_b&recursive=true` also returned documents from `a-b`. The query now follows subproject IDs instead of matching paths.
- **Some errors are invisible**: when Delete or Rescan fails, the message goes to the first `[data-form-error]` element on the page (`frontend/src/app.ts:297`). That element is normally inside a hidden form or modal.

## 3. Deliberate changes missing from the documents

| Change | Commit | Document to update |
| --- | --- | --- |
| `<data_dir>/global.db` maps project slugs to UUIDs | `74e4e2d` | Notes 2.1 says there is "no duplicate project registry"; spec 3.1 layout |
| Project URLs and API routes take a UUID; a slug returns 404 | `74e4e2d`, `6fc53e3` | Spec 8.3 and 8.4 use `{slug}` throughout |
| `POST /api/projects/{id}/rename` and `POST /api/projects/{id}/subprojects/rename` | `af32d9a` | Spec 8.4 |
| `POST /api/preview` accepts `project_id` and `doc_id` to resolve local links | `3fe50a0` | Spec 7 and 8.4 |
| Breadcrumbs are above the page title, not in the top bar | `120ec4f` | Spec 8.3, item 1 |
| The document page shows the filename, not the relative path | `b9e7b7a` | Spec 8.3, item 5 |
| Styles and scripts are split per page; `_editor.scss` is now `pages/editor.scss` | `8435b8d` | Spec 2.1, 8.1 and 8.3 |
| `_index.md` ordering | `b32f50b` | In the spec, but missing from `notes.md` |

New modules missing from the spec 2.1 layout: `ordering.rs`, `db/global.rs`, `markdown/links.rs`, `server/links.rs` and `server/views/icons.rs`.

## 4. Errors in the documents

- `spec.md` has two sections numbered 3.5 (lines 236 and 251).
- `spec.md` line 12 says "Phases 2–10", but the roadmap now has 12 phases.
- `spec.md` line 4 and `README.md` line 5 still describe Phase 1 as not yet implemented.
- `spec.md` line 519 lists the preview trigger as `load`; the code uses a custom `refresh-preview` event.

## 5. Root config in Git (resolved)

The root config, then at `data/config.yaml`, was tracked by Git (`9ffdff8`), but Phase 5 will write the wrapped vault key and the encrypted Confluence credentials to it. It is now ignored, and `example/config.yaml.template` is tracked instead.

## 6. Commits to review

`8053ac0` and `392fcea` have no description. The first only changes formatting. The second only adds a comment in `src/path.rs`.
