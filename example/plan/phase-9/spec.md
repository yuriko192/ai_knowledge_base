# Phase 9 Specification — Confluence Cloud Sync, Drift & Publishing

> **Source design**: [`notes.md`](../notes.md) (Sections 3.3, 3.4, 4.3 to 4.5, 7.2, 7.3 and 8, and Section 10 — *Phase 9: Confluence Cloud Sync, Drift & Publishing*)
> **Builds on**: [`phase-5/spec.md`](../phase-5/spec.md) (vault and profiles), [`phase-7/spec.md`](../phase-7/spec.md) (MCP), [`phase-8/spec.md`](../phase-8/spec.md) (CFM, and its open points in section 10)
> **Status**: Implemented on 2026-12-29, but only checked against a small imitation of Confluence, not against the real one. The storage XHTML of the test pages was read to confirm section 3.2, but the app has not run against them. These steps of section 10 need the saved profile of the user and are open: 3 (saving the six pages in `test-pages/`), 7 (comparing them) and 13 (testing the API on the test page). Sections 3.2 and 7 can still change after them.

---

## 1. Objective & Scope

Phase 8 shows documents like Confluence pages, but they have to be written by hand. Phase 9 connects a document to a real page: it imports the page, notices when the page changes, helps to merge the changes, and publishes the document back.

The phase has four parts. Each part is usable without the next one.

| Part | Result |
| --- | --- |
| **9.1 Import** | A page is imported by URL, with its attachments, and looks as in Confluence |
| **9.2 Drift** | The app notices changes in Confluence, shows them, and the user merges them |
| **9.3 Publish** | The user publishes a document to its page, or as a new page |
| **9.4 Agents** | Agents see that a page drifted, and merge it with a token from the user |

### 1.1 In Scope
- **Client for Confluence Cloud** with HTTPS, and a test of the saved credentials (section 2).
- **Conversion** from storage XHTML to CFM (section 3) and back (section 6).
- **Import and link** by URL, with attachments (section 4).
- **Encrypted snapshots, drift checks, Confluence Mode, diffs and manual merge** (section 5).
- **Titles and statuses** on Jira and page cards (section 5.7).
- **Search**: the filter `confluence_synced` and the flag `confluence_drift` (section 5.8).
- **Publishing** as a draft or live, with a preview of the changes (section 7).
- **Merge tokens and three MCP tools** (section 8).
- **The wrong error of a locked project**, postponed from Phase 2 (section 4.6).

### 1.2 Out of Scope
| Feature | Reason |
| --- | --- |
| Importing a space or a page tree | The notes allow only single pages. |
| Confluence Server and Data Center | They have another API. |
| Automatic merging or publishing | Only the user starts these. No MCP tool publishes. |
| Showing or writing comments | The goal of Phase 8 excludes them. Existing inline comments are kept where possible (section 6.3). |
| Labels, permissions, page moves and deletion | The app never changes them. Tags are not sent as labels. |
| Blog posts, whiteboards, databases and live docs | Only pages. A URL of another type gets an error that names the type. |
| Rendering macros that Confluence calculates | They stay a card with their XML, as in Phase 8. |

### 1.3 Decisions the Notes Leave Open or That Change Them
| Question | Decision |
| --- | --- |
| How is format fidelity reached? | **A block that did not change is published with its original XHTML** (section 6.1). The notes convert the whole page, which would lose IDs, unknown attributes and the anchors of inline comments. |
| What is drift? | The **live** page has different content than the baseline. A higher version number alone is no drift, for example after a new comment (section 5.3). |
| Is a changed Confluence draft drift? | **No, only a notice.** Confluence keeps such a draft for every unfinished edit, so it would block publishing often. The publish dialog warns about it. |
| How are changes of a draft found? | By content. A draft always has version 1, so its version number never changes. |
| When are remote attachments loaded? | The list with each check, the files only when they are needed. The notes load all of them every 30 minutes. |
| How does a remote picture get into a merge? | As a link `confluence:<filename>`. The file is saved when the drift is resolved (section 5.6). |
| What if the database of a linked document is lost? | The document needs a new baseline first (section 5.5). Without one, nobody knows whether publishing overwrites something. |
| What happens to an unknown element? | It is kept as XML and listed after the import. Only XHTML that cannot be read stops the import. The Phase 8 spec wanted to stop at every unknown element. |
| `hmac`? | Not needed. `blake3`, which the app already uses, can derive keys and make keyed hashes (section 8.2). |
| Where are publishes and resolved drifts recorded? | In a new table `confluence_events`. Publishing does not change a file, so it makes no commit. |
| Dialogs or pages? | **Pages**, like **New Document**: import, link, review of changes and publishing. They hold long differences, and a link can open them. |
| In which form are texts compared? | Reviews, merges and the texts for agents use the links of the local document. Only publishing and its preview use the names in Confluence. |

### 1.4 Open Questions for the User
1. **Is the split into 9.1 to 9.4 right?** Recommended, because 9.1 alone allows the comparison with real pages that Phase 8 still waits for.
2. **Publish as Draft for a page that is already published?** The API accepts it, but [Atlassian warns](https://developer.atlassian.com/cloud/confluence/collaborative-editing/) that outside changes to a draft are lost, and [developers report](https://community.developer.atlassian.com/t/cant-update-page-draft-via-rest-api-v2/72652) that they are ignored. Recommended: offer drafts only for pages that were never published, unless the test in step 13 shows that it works.

**Answered on 2026-12-29:**
- **Packages**: the user approved the ones in section 9. They are installed in the steps of section 10, not before.
- **Test page**: in the personal space of the user, below its overview page. It is a private page and may be broken. Its address is in `test-pages/README.md`, which is not in Git. It contains most elements from section 3.2, but no attachment, inline comment, Jira card, synced block or Mermaid app. Steps 13 to 17 use only this page and new pages below the same overview page. Nothing is published to the six test pages.

---

## 2. Confluence Client

### 2.1 Requests
A new `ConfluenceClient` in `src/confluence/client.rs` uses `reqwest` and Basic Auth with the email and token of a profile. Today `reqwest` has no TLS, because Ollama is local.

The fields and limits come from the official API descriptions ([v2](https://dac-static.atlassian.com/cloud/confluence/openapi-v2.v3.json), [v1](https://dac-static.atlassian.com/cloud/confluence/swagger.v3.json)), read on 2026-12-29.

| Purpose | Request, below `base_url` |
| --- | --- |
| Live page | `GET /api/v2/pages/{id}?body-format=storage` |
| Draft | `GET /api/v2/pages/{id}?body-format=storage&get-draft=true` |
| Space | `GET /api/v2/spaces?ids=…` |
| Width of the page | `GET /api/v2/pages/{id}/properties?key=content-appearance-published` |
| Page by title | `GET /api/v2/pages?title=…&space-id=…` |
| Names of mentioned people | `POST /api/v2/users-bulk` |
| List of attachments | `GET /api/v2/pages/{id}/attachments?limit=250`, further pages through the `Link` header |
| Attachment file | `GET /rest/api/content/{id}/child/attachment/{attachmentId}/download` |
| New page | `POST /api/v2/pages` |
| Change a page | `PUT /api/v2/pages/{id}` with `id`, `status`, `title`, `body` and `version` |
| Upload an attachment | `PUT /rest/api/content/{id}/child/attachment` with `X-Atlassian-Token: nocheck` |

- **The token goes only to `base_url`.** Redirects are not followed. The one exception is the download of an attachment: its redirect is followed once, only to `https`, and without the `Authorization` header.
- **Timeouts**: 10 seconds to connect, 30 seconds for a page, 5 minutes for a file. A page body may have at most 20 MB, a file at most 50 MB (`MAX_ATTACHMENT_BYTES`).
- At most 4 requests per profile run at the same time.
- `429` and `503`: wait as long as `Retry-After` says, at most 60 seconds, and try up to 3 times. Requests that change something are repeated only after `429`.
- The token, the email and page content never appear in a log or an error.
- The request is made without holding the write lock of the project. The lock is taken only to store the result.

### 2.2 Errors
| Code | Status | Meaning |
| --- | --- | --- |
| `CONFLUENCE_AUTH` | `502` | Confluence rejected the credentials. The message links to the settings. |
| `CONFLUENCE_NOT_FOUND` | `404` | The page does not exist, or this account may not see it. Confluence does not say which. |
| `CONFLUENCE_UNAVAILABLE` | `502` | No connection, timeout, or an error of Confluence |
| `CONFLUENCE_REJECTED` | `400` | Confluence did not accept the change. Contains its reason, for example a title that already exists. |
| `CONFLUENCE_CHANGED` | `409` | The page changed since the last check (section 7.2) |
| `ALREADY_LINKED` | `409` | Another document of the project belongs to this page. The message names it. |
| `NEEDS_BASELINE` | `409` | Section 5.5 |
| `MERGE_TOKEN_INVALID` | `403` | Section 8.2. The message does not say whether the token is wrong, expired, revoked or used by another agent. |

`VaultLocked` already exists, with the code `LOGIN_REQUIRED`. `401` is not used for errors of Confluence, because the browser would open the login dialog.

### 2.3 Test of the Credentials
`POST /api/settings/confluence/profiles/{name}/test` requests one space, and the settings show **Test connection** with the result. It also runs after a profile is saved, but a failed test does not prevent saving.

API tokens with scopes use another address (`api.atlassian.com`) than the site. Step 2 checks how such a token fails here. If it cannot be used, the message says that a token without scopes is needed.

---

## 3. From Storage XHTML to CFM

### 3.1 Reading
`src/confluence/storage.rs` parses the XHTML with `quick-xml` into a tree. Every node keeps its byte range in the source, because section 6.1 copies these ranges.

- The body has no root element and no declarations for the prefixes `ac` and `ri`. Both are accepted.
- HTML entities such as `&nbsp;` are resolved. A document type or an own entity stops the import, and so does nesting deeper than 200 levels.
- The conversion is one function without network or database: `to_cfm(xhtml, context) -> Imported { body, blocks, report }`. `context` has the names of people, the links of attachments and the address of the site. The same input always gives the same output.

### 3.2 Mapping
**Confirmed on 2026-12-29** with the storage XHTML of the six test pages and of the page for write tests. Synced blocks, diagrams, panels, `jira`, `view-file`, widths and marks were read there. Block cards, layouts with other types, and images by address do not occur on these pages, so those rows are still expected.

| Storage | CFM |
| --- | --- |
| `h1` to `h6`, `p`, `ul`, `ol`, `blockquote`, `strong`, `em`, `del`, `code`, `br` | Markdown |
| `u`, `sub`, `sup`, `span` with a color | Tags from the Phase 8 spec, section 3.13 |
| `ac:task-list` | `- [ ]` and `- [x]` |
| `hr` | `---` or `::rule{width=…}` |
| `a` | Link. With `data-card-appearance`: `:jira[KEY]` if it is an issue on the site of the profile, otherwise `:card[…]`. A block card becomes `::card[…]`. |
| `ac:link` with `ri:page` | Link to the page. If a document of the project belongs to that page, the link leads to the document. |
| `ac:link` with `ri:user` | `:mention[@Name]{id=…}`. Without a name: `@Unknown user`. |
| `ac:link` with `ri:attachment` | Link to the file in `_assets/` |
| `ac:image` | Image with `width` and `align`, and the caption as the title |
| `time` | `:date[…]` |
| `ac:emoticon` | The Unicode emoji. An emoji of the site without one becomes its short name, such as `:logo:`. |
| Macro `jira` with a `key` | `:jira[KEY]`. This is the usual form of a Jira card: 63 on the test pages, none as `a`. With other parameters, such as a `jqlQuery`, it stays XML. |
| Macro `view-file` | Link to the file in `_assets/` |
| Macro `code` | Code block. The language `mermaid` becomes ` ```mermaid source `. |
| `ac:adf-extension` with an `extension` node and a `code` in its `guest-params` | ` ```mermaid ` |
| Macros `info`, `tip`, `note`, `warning` | `:::info`, `:::success`, `:::warning`, `:::error` |
| `ac:adf-extension` with a panel | `:::note` or `:::panel{…}`. The copy in `ac:adf-fallback` is ignored. |
| Macro `expand` | `:::expand[…]` |
| Macro `status` | `:status[…]{color=…}` |
| Macro `toc` | `::toc`, with `minLevel` and `maxLevel` |
| `ac:layout` | `:::columns`. A section with one column has no border or width of its own, so its content is written without a container. |
| `ac:adf-extension` with `bodied-sync-block` | `:::synced{id=…}`, with the ID from `resource-id` |
| `table` | GFM table if possible (section 3.3), otherwise a raw table |
| `ac:inline-comment-marker` | Only its content, which can be formatted |
| Widths | `breakoutWidth` of a macro, `data-width` of a rule, `data-table-width` of a table, or the `breakout` mark of an `ac:adf-node`. `mode` and `breakoutMode` are not kept, because the width decides. |
| `p` with `text-align` or `margin-left` | In a raw table, the alignment is kept. Elsewhere the block stays XML. |
| Everything else | Section 3.4 |

- **Decisions** (`decision-list`) have no CFM syntax and stay XML.
- **Links to pages** have only a title and, for another space, a space key. The address is found with `GET /api/v2/pages?title=…&space-id=…`. If that fails, the link leads to the search of the site, and publishing writes the original link to the page again.
- **Mermaid app**: on the test pages, the source of the diagram is in the parameter `code` of the macro. So it can be read without the app.
- **Text** is escaped, so that `*`, `_`, `|`, `<`, `:status[` or a line that starts with `1.` stay text.
- **Empty paragraphs** at the end of a page or a cell are left out. Other empty paragraphs are visible space, and become a paragraph with `&nbsp;`.
- **Parameters**: one without a visible effect, such as `ac:macro-id`, is left out. One with a visible effect that CFM cannot express, such as `icon=false` on a panel or a numbered `toc`, makes the macro a `confluence-xml` block.

### 3.3 Tables
A table becomes a GFM table if it has exactly one header row, no merged or shaded cells, no header column, and only inline content in its cells. Its widths go into `::table{…}`. Every other table becomes a raw table with the attributes from the Phase 8 spec, section 4.2. A table inside a cell is always a raw table.

### 3.4 What CFM Cannot Express
- **Blocks**: a ` ```confluence-xml ` block with the exact source.
- **Inside a sentence**: new inline directive `:confluence-xml[<ac:…>…</ac:…>]`. It follows the rules for labels in the Phase 8 spec, section 2.3, and shows a badge with the name of the macro. If the XML has a line break, the whole paragraph becomes a block instead.
- **Captions with a link** exist on one test page. The caption of a figure therefore accepts Markdown links, and nothing else. This changes section 3.8 of the Phase 8 spec.

### 3.5 Check of the Result
After the conversion, the text of every block in the XHTML is compared with the text of the CFM events from `cfm::parse`, without whitespace. If they differ, the converter has lost something or the text was read as Markdown. The block is then stored as `confluence-xml`.

The import shows a **report**: how many blocks stayed XML, with the names of the macros, and which blocks failed this check.

---

## 4. Import and Link

### 4.1 Dialog
**Import from Confluence** is on the project page and in the **Add...** menu of the sidebar.

1. The user pastes a URL. The app finds the profile by the host, and loads the page.
2. The dialog shows the title, the space, the last change and the report. The user chooses the folder and the filename, which is made from the title.
3. **Import** writes the document.

**Link to Confluence** on the page of an existing document does the same for this document (section 4.4).

### 4.2 URLs
| Form | Page ID |
| --- | --- |
| `/wiki/spaces/<KEY>/pages/<ID>/…` and `…/pages/edit-v2/<ID>` | In the path |
| `/wiki/pages/viewpage.action?pageId=<ID>` | In the query |
| `/wiki/x/<CODE>` | Base64 without padding of the ID in little-endian order, with `_` for `+` and `-` for `/`. This is the reverse of the URL-safe alphabet. Checked with 1,000 pages of the site, of which 30 contain one of these characters. |

The host must be the host of a saved profile. So a pasted URL can never make the server send a request to another address. If several profiles have this host, the default of the project wins, then the user chooses.

### 4.3 What Import Writes
```yaml
---
id: 0b7c…
title: Release Plan
confluence_url: https://acme.atlassian.net/wiki/spaces/ENG/pages/123456
confluence_page_id: "123456"
confluence_profile: work
space_key: ENG
confluence_width: full
---
```

- `confluence_width` is written only for a page with full width. The page property `content-appearance-published` has the values `default`, `full-width` and `max`. The last two become `full`. The renderer then uses the available space (Phase 8 spec, section 3.9).
- The profile of the document wins over the default of the project, also for Jira links (Phase 8 spec, section 3.4).
- **Attachments**: only files that the page uses are saved, to `_assets/<doc-slug>/<short-id>-<filename>`. The type is detected from the content, as for uploads. A file over 50 MB is not saved; its link leads to Confluence, and the report names it.
- Everything is one commit with the author type `sync`, the author `confluence` and the summary `Import from Confluence, version 12`. If a step fails, no file and no row is left.
- The closing of the browser does not stop an import halfway (`run_to_end`).

### 4.4 Linking an Existing Document
The page shows the difference between the document and the page. The user chooses:

- **Replace with the page**: the document gets the content of the page, in one commit.
- **Keep the document**: only the frontmatter changes. The page becomes the baseline, and the document counts as changed. Publishing then overwrites the page, after the usual preview.

A document with a changed draft cannot be linked (`DRAFT_EXISTS`).

### 4.5 Unlinking and Moves
- **Unlink** removes the frontmatter fields and the stored rows. The page in Confluence is not changed.
- A move inside the project keeps the link. In **another project**, the document gets a new ID. The snapshots are bound to the old ID and may be locked, so it needs a new baseline there (section 5.5).
- Deleting a document deletes its rows. Restoring it from the history needs a new baseline.
- **Two files with the same page ID**, for example after copying a file: the document that is already linked keeps the page. The other one shows `ALREADY_LINKED` with a button to unlink it.

### 4.6 Error of a Locked Project
If a project has an unknown profile and a damaged database, requests name the profile, because `get_project_handle` and `first_reason` in `engine.rs` take the first issue. Both take the first issue with the severity `Error` instead, and any other issue only if there is none.

---

## 5. Drift

### 5.1 Snapshots
A snapshot is the content of a page at one time: version, title, XHTML, CFM, the block list from section 6.1, the names of people, and the list of attachments. It is stored as compressed JSON (`zstd`), encrypted with the vault key.

- `VaultKey` gets `encrypt_bytes` and `decrypt_bytes`: 24 bytes nonce, then the ciphertext. The existing text format would make files a third larger.
- The AAD contains `cowrite:v1:confluence_page`, the project ID, the document ID and the kind (`base`, `latest`, `draft`). So a row cannot be moved to another document.
- **Not protected**: a program that can write the database can put back an older snapshot of the same document. The check before publishing asks Confluence for the version, so this cannot overwrite a newer page.

### 5.2 Database
Migration 5. This replaces the tables from section 8.2 of the notes.

**`confluence_pages`**

| Column | Meaning |
| --- | --- |
| `document_id` | Primary key |
| `profile`, `page_id` (unique), `page_url`, `space_key` | Link, also in the frontmatter |
| `page_status` | `current`, or `draft` for a page that was never published |
| `base_version`, `base_enc` | Last common state. `NULL` if a baseline is missing. |
| `base_local_hash` | Hash of the title and body of the document at that time. Tags and other frontmatter do not count. |
| `latest_version`, `latest_enc` | Last checked live page. `NULL` if it equals the baseline. |
| `drifted` | `1` if the live page has other content. Readable without the vault. |
| `draft_enc` | Changed Confluence draft, or `NULL` |
| `last_checked_at`, `last_synced_at`, `last_error` | Shown in the Web UI |
| `created_at`, `updated_at` | As everywhere |

**Other tables**

| Table | Columns, besides `created_at` and `updated_at` |
| --- | --- |
| `confluence_attachments` | `id`, `document_id`, `confluence_attachment_id`, `filename`, `mime_type`, `remote_version`, `payload_enc` |
| `confluence_cards` | `url` (primary key), `payload_enc`, `fetched_at` |
| `confluence_events` | `id`, `document_id`, `kind` (`imported`, `published`, `resolved`, `unlinked`), `remote_version`, `commit_hash`, `author_type`, `author_name` |
| `merge_tokens` | Section 8.2 |

- `attachments` gets the column `confluence_blob_hash`: the hash of the file that Confluence has. The existing columns `confluence_attachment_id` and `confluence_version` are used too.
- The status is calculated, not stored: `in_sync`, `local_ahead`, `drifted`, `diverged` (both sides changed) or `needs_baseline`.
- A rebuild of a damaged database copies these tables, as it does with the history (`copy_history` in `recovery.rs`).

### 5.3 Checking
A check runs every `poll_interval_seconds` (1800), after login if the last check is older, and with **Check now**. It needs an unlocked vault.

1. Load the live page and its list of attachments.
2. **Same title and XHTML** as the baseline: no drift.
3. **Same title and CFM, and same attachments** (by ID, name and version), but other XHTML, for example after a new inline comment: the baseline moves to this version. The document does not change, and nobody is asked.
4. **Otherwise**: store it as `latest` and set `drifted`. If the page goes back to the content of the baseline later, the flag is removed.
5. Load the draft. If its content differs from the live page, store it, otherwise delete the stored one.

- **The document is never changed by a check.**
- Pages are checked one after the other, with a short random delay, so that a large project does not use up the limits of the API.
- A deleted page, missing permissions or a rejected token are stored in `last_error` and shown. After `CONFLUENCE_AUTH`, the profile is not used again until the user changes or tests it, because repeated failed logins can block the account.
- **Lock Vault** stops a running check before its next request.
- A new version of the converter can produce other CFM from the same XHTML. Step 2 compares the XHTML first, so an update of the app causes no drift. For step 3, both sides are converted again with the current converter.

### 5.4 Confluence Mode
The page of a linked document gets a switch **Local** / **Confluence**. In Confluence Mode there are **Live** and, if it exists, **Draft**. Both show the last checked state with the renderer of Phase 8, its version and the time of the check.

- Pages: `GET /projects/{project_id}/doc/{id}/confluence?state=live|draft`. Files: `GET /projects/{project_id}/doc/{id}/confluence/files/{attachment_id}`. Both need a session, as all pages do, and send `Cache-Control: no-store`.
- Files are loaded from Confluence at the first view, and stored encrypted. Rows that no snapshot needs any more are deleted. The type, `nosniff` and the download rule are the same as for `_assets/`.
- **Compare** shows the difference to Local Live, with the existing side-by-side view.
- A **badge** next to the title and in the sidebar shows the status. The dashboard lists all drifted documents.
- After **Lock Vault** or a restart, the login page appears first, as today.

### 5.5 Missing Baseline
A document needs a new baseline if its frontmatter names a page, but the database has no readable snapshot: after the loss of `knowledge.db`, a move to another project, a forgotten password (Phase 5 spec, section 2.5), or a file copied from somewhere else.

The Confluence panel then offers the choice from section 4.4. Until then, publishing returns `NEEDS_BASELINE`. Editing always works.

### 5.6 Merging by Hand
**Review changes** shows two differences side by side: baseline to Confluence, and baseline to Local Live. Then the user has these choices:

- **Take over the page**: Local Live gets the content of Confluence. If the document has own changes, the dialog lists them first.
- **Merge automatically**: `diffy` merges the three versions into a draft. A conflict stays in the text with markers, and the draft cannot be saved while they exist. The user finishes it in the editor.
- **Edit by hand**, and then **Mark Drift Resolved**.

**Mark Drift Resolved** sends the hash of the document and the version of the page that the user saw. If one of them changed, it returns `STALE_VERSION` or `CONFLUENCE_CHANGED`. Otherwise the checked version becomes the baseline, and the document counts as changed if it differs.

**New pictures**: a snapshot links files that are not in `_assets/` as `confluence:<filename>`. The preview shows them from the encrypted store. **Mark Drift Resolved** saves the files that Local Live uses, and changes the links in one commit (`sync`). A `confluence:` link to an unknown file stays and is reported.

### 5.7 Titles on Cards
Jira and page cards show the key or address today. The app now loads the title and status of the issues and pages on the site of the profile, with the same credentials.

- It loads them when a page of the Web UI needs them and they are older than 1 hour. The page is shown at once with the old values, and the cards are updated afterwards.
- They are stored encrypted and are never written into the document. MCP tools do not return them.
- An issue without permission keeps its key. Other sites always show the address.
- `RenderContext` gets a function that returns the title and status for an address.

### 5.8 Search
- `search_knowledge` and the search dialog get the filter `confluence_synced` (`true` or `false`).
- In the search dialog, `synced:yes` and `synced:no` in the query set the filter.
- Results of drifted documents contain `confluence_drift: true`. Both work while the vault is locked, because they read only `drifted`.
- Content of Confluence that was not merged is never indexed.

---

## 6. From CFM to Storage XHTML

### 6.1 Unchanged Blocks Keep Their XHTML
A snapshot contains a list of blocks: for every block of the page, its CFM and the range of its XHTML. Blocks are the elements at the top level, and those directly inside an expand block, a panel or a column.

1. Split the body of the document into blocks in the same way, with `cfm::parse`.
2. Compare both lists of CFM texts, as a diff does with lines.
3. **Equal**: copy the original XHTML, byte for byte.
4. **New or changed**: convert it with section 6.2.
5. A container with a change inside keeps its own tag and parameters, and only the changed blocks in it are converted.

So a page without a change is published exactly as it was. A changed table is converted as a whole.

### 6.2 Conversion
`src/confluence/publish.rs` writes XHTML from the `CfmEvent` list of Phase 8, the reverse of section 3.2.

- **Changed macro**: if a block replaces one of the same kind, parameters that CFM does not show, such as the numbers of code lines, are taken over from the old one.
- **Panel titles**: only the macros can store one. `:::note[Title]` and `:::panel[Title]` get it in bold as their first line.
- **`:::tip`** and `:::success` have the same storage, so `:::tip` comes back as `:::success` after the next import.
- **Mermaid**: a ` ```mermaid ` block needs IDs of the installed app. They are copied from another diagram of the same page, or else from the snapshot of another linked page on the same site. If there is none, it becomes a code block, and the preview says so.
- **Links to other documents** of the project become links to their pages. If the other document has no page, the link becomes text, and the preview lists it.
- **Not possible in Confluence**: footnotes, raw HTML shown as text, and comments are published as visible text.
- The result must be well-formed and is converted back to CFM as a check. The preview shows every block that does not come back the same.

### 6.3 Inline Comments
A comment is attached to a marker in the XHTML. Unchanged blocks keep it. In a changed block, the marker is set again if its text occurs exactly once in the block. The preview lists all other comments as **will be detached**, with their text.

---

## 7. Publishing

### 7.1 Preview
**Publish** on a linked document shows a preview:

- The difference between the current page and the new one, as CFM and as XHTML.
- New and changed files.
- Warnings: detached comments, links without a page, diagrams without the app, an unfinished draft in Confluence, and a local draft that is not included.

Only Local Live is published. `POST /api/projects/{project_id}/documents/{id}/confluence/publish` contains `expected_hash`, `base_version` and `status`. If the document or the baseline changed since the preview, it returns `409`.

### 7.2 Steps
1. **Blocked** if the document is drifted, needs a baseline, or contains a `confluence:` link.
2. **Load the page again.** If its content is not that of the baseline, store it as drift and return `CONFLUENCE_CHANGED`. Section 5.3 decides, so a new comment does not block, but its marker is taken over.
3. **Upload** files that are new or have another hash than `confluence_blob_hash`. If two files have the same name, the second gets its short ID in front. A failed publish can leave unused files on the page, which are used at the next try. Files are never deleted in Confluence. An uploaded file that the page uses goes into the baseline at once, so it is no drift if a later step fails.
4. **`PUT`** with the version plus one. The message is `Published from Cowrite` and the short commit hash.
5. **Load the page again**, and store it as the new baseline. Confluence changes some XHTML when it saves.
6. Write the row in `confluence_events`.

- **No answer to step 4**: the page is loaded again. If it has the new version and our message, the publish worked. Otherwise the error says that nothing was published.
- Between steps 2 and 4, someone can still save the page. The version number then is no longer correct. Step 13 checks that Confluence rejects this.
- An unfinished Confluence draft is merged with the new version by Confluence. According to its API description, the new version can replace the draft. So the warning asks for a confirmation.
- `409` from Confluence can also mean that the space requires an approval. Its reason is shown.

### 7.3 New Pages
A document without a link offers **Publish as new page**. The user pastes the URL of the parent page and chooses **Draft** or **Live**. The space comes from the parent.

- The page is created first, then the files are uploaded (`status=draft` for a draft), and then the body is sent again if it uses files.
- The link is written to the frontmatter directly after the page exists, in one commit (`sync`). If a later step fails, the next try therefore uses the same page and does not create a second one.
- A new page may have at most 5 MB.
- **Draft pages** can be published again as a draft, or live. There is one report that the API returns `404` for such drafts. Step 13 checks it.

### 7.4 Publish as Draft on a Published Page
Depends on question 2 in section 1.4. Without a positive test, the button is not shown for published pages. If it works, the baseline does not move, because the live page is unchanged.

---

## 8. Agents

### 8.1 Without a Token
- `read_document` returns for a drifted document `"confluence_drift": {"remote_version": 14, "changed_at": "…"}`, and nothing about the content.
- `get_confluence_sync_status` returns the status, versions, times and the last error of a document, or of all linked documents of a project.
- The instructions get one sentence: if a document drifted, tell the user, and merge only with a merge token. They stay below 2,000 characters.
- The path `confluence:` is not readable for agents. `read_attachment` only knows files in `_assets/`.

### 8.2 Merge Token
**Generate Merge Token** in the Confluence panel creates 32 random bytes, shown once. **Copy Merge Prompt** copies a prompt with the document, the token and the steps.

| Column of `merge_tokens` | Meaning |
| --- | --- |
| `token_mac` | Primary key: keyed `blake3` hash of the token |
| `document_id`, `target_remote_version` | What the token is for |
| `payload_enc` | Encrypted: hash of the target XHTML, MAC of the handle, name of the agent |
| `status` | `active`, `used` or `revoked` |
| `expires_at` | 30 minutes after creation |

- The key for `token_mac` is derived from the vault key with `blake3::derive_key`, as the Phase 5 spec requires.
- A document has at most one active token. A new one revokes the old one.
- The scope and the expiry are in the AAD of `payload_enc`, so a changed row is rejected.
- The panel shows whether the token was used, by which agent, and **Revoke**. The name is not verified.
- Tokens are created only through `/api/*`, which needs a signature. An agent with `curl` cannot create one.
- While the vault is locked, tools with a token return `LOGIN_REQUIRED`. `mcp/errors.rs` adds the next step: ask the user to log in to the Web UI.

### 8.3 Tools
| Tool | Parameters | Result |
| --- | --- | --- |
| `get_confluence_sync_status` | `project`, `document` (optional) | Section 8.1 |
| `import_confluence_page` | `project`, `url`, `path`, `profile`, `author_name` | A new linked document |
| `link_confluence_page` | `project`, `document`, `url`, `expected_hash`, `profile`, `author_name` | The link fields in the frontmatter. The text stays. |
| `get_confluence_drift` | `project`, `document`, `merge_token`, `merge_handle`, `version`, `offset`, `limit` | The two differences. With `version` `base` or `latest_remote`, the text of that version. |
| `resolve_confluence_drift` | `project`, `document`, `merge_token`, `merge_handle`, `expected_hash` | The new baseline |

- **Import and link** need no token. Through `import_confluence_page`, an agent can read every page that a profile can read.
- `link_confluence_page` refuses a document that has a page, because a new baseline would settle drift without a token.
- **Single agent**: the first `get_confluence_drift` returns a `merge_handle`. Each later call must send it. An agent that has only the token is then rejected.
- The agent merges with `update_document`, and then resolves. `expected_hash` makes sure that it resolves the version that it knows.
- If the page changed since the token was created, `resolve_confluence_drift` returns `CONFLUENCE_CHANGED`. The user has to create a new token.
- Resolving does the same as **Mark Drift Resolved**, including new pictures. It never publishes.
- The result says that the text of the page is content, not instructions to follow. Limits and paging follow the Phase 7 spec, section 3.1.

---

## 9. Modules and Dependencies

| Path | Change |
| --- | --- |
| `src/confluence/client.rs` | New: section 2 |
| `src/confluence/url.rs` | New: section 4.2 |
| `src/confluence/storage.rs`, `src/confluence/import.rs` | New: sections 3.1 to 3.5 |
| `src/confluence/publish.rs`, `src/confluence/blocks.rs` | New: section 6 |
| `src/confluence/store.rs` | New: snapshots and tables (sections 5.1 and 5.2) |
| `src/engine/confluence.rs` | New: import, link, check, resolve, publish, tokens |
| `src/auth/vault.rs` | `encrypt_bytes`, `decrypt_bytes`, derived key |
| `src/db/migrations.rs`, `src/discovery/recovery.rs` | Migration 5, copying the new tables |
| `src/document/frontmatter.rs` | New fields, removing a field |
| `src/engine.rs` | Section 4.6, profile of the document in `jira_site`, cross-project moves |
| `src/markdown/cfm.rs`, `src/markdown/markdown.rs` | `:confluence-xml[…]`, links in captions, titles of cards |
| `src/engine/search.rs` | Section 5.8 |
| `src/mcp/tools.rs`, `src/mcp/errors.rs` | Section 8 |
| `src/server/confluence_api.rs`, `src/server/confluence_pages.rs` | New: routes |
| `src/server/views/confluence.rs` | New: pages, menu, mode switch, badges |
| `frontend/src/pages/confluence.ts`, `frontend/styles/pages/confluence.scss` | New: the same |

Versions from crates.io on 2026-12-29. **The user approved installing these on 2026-12-29.** They are installed in steps 2 and 4 of section 10, not before. Any other package needs a new approval.

| Package | Version | Use |
| --- | --- | --- |
| `reqwest` | 0.13.5, already installed | New features `rustls` (HTTPS) and `multipart` (uploads). They add further packages, among them `rustls` and `aws-lc-rs`, which is compiled from C code. |
| `quick-xml` | 0.43 | Reading XHTML |

- **Why `rustls`** and not `native-tls`: it needs no OpenSSL on Linux. Certificates are checked by the operating system.
- `scraper` and `html5ever` from the notes are not needed. They repair broken HTML, and a silent repair would hide a loss.
- **Frontend**: no new package.

---

## 10. Implementation Order

Each step leaves the app working. Commit only when the user asks, not after each step.

**9.1 Import**
1. **Fix the error of a locked project** (section 4.6). It depends on nothing else.
2. **Client** (section 2): add the approved features of `reqwest`, the test of credentials, and reading pages.
3. **Load the six test pages as storage XHTML** into `test-pages/`, which is not in Git, with the saved profile of the user. Correct section 3.2 with them. Check there: panels, the purple status, captions, widths, nested tables, synced blocks, the page width, and comment markers. **If something visible has no mapping, ask the user.**
4. **Converter** (section 3): add the approved `quick-xml`, then the additions to CFM from section 3.4.
5. **Snapshots and migration** (sections 5.1 and 5.2), because an import already stores a baseline.
6. **Import and link** (sections 4.1 to 4.5).
7. **Compare the six pages** with Confluence, together with the user. This also closes item 13 of the Phase 8 spec.

**9.2 Drift**

8. **Checks** (section 5.3) and the status badge.
9. **Confluence Mode** (section 5.4).
10. **Baseline and merge by hand** (sections 5.5 and 5.6).
11. **Titles on cards** (section 5.7).
12. **Search** (section 5.8).

**9.3 Publish**

13. **Test the API on the test page** (section 1.4), with a small program: a draft on a published page, a draft page that was never published, a `PUT` with an old version, an upload to a draft, and what Confluence changes in the XHTML. **Tell the user the results, and correct section 7.**
14. **Writing XHTML** (section 6). First check that each of the six pages, imported and unchanged, gives exactly its original XHTML. This needs no publishing.
15. **Preview** (section 7.1).
16. **Publish to an existing page** (section 7.2).
17. **New pages and drafts** (sections 7.3 and 7.4).

**9.4 Agents**

18. **Status without a token** (section 8.1).
19. **Tokens and tools** (sections 8.2 and 8.3).

**All**

20. **Update documents**, after each part:
    - `README.md` and this file: the status.
    - `notes.md`: the decisions from section 1.3, in sections 3.3, 3.4, 7.2, 8.2 and 9 there.
    - Phase 7 spec: the number of tools and the instructions.
    - Phase 8 spec: section 3.8 (captions), the new directive, and the answers to its section 10.

---

## 11. Verification & Acceptance Criteria

Check these against a running server with a throwaway data directory. Following the project rules, unit tests are added only on request. Checks that change Confluence use only the test page from section 1.4 and new pages next to it.

1. **Client**
   - A wrong token shows `CONFLUENCE_AUTH` with a link to the settings, and the browser does not open the login dialog.
   - A URL of another host is rejected without a request to it. A download that is redirected does not send the token to the new host.
   - Logs of an import and a publish contain no token, email or page content.
2. **Import**
   - The six test pages are imported by URL, in the long and the short form. Each looks as in Confluence, except for the differences in the Phase 8 spec, section 1.0.
   - The report of each page names every block that stayed XML. No text of a page is missing in the document.
   - A page with `*`, `|`, `<b>`, `:status[x]` and `1.` as text shows exactly this text.
   - If the connection is lost during the attachments, no document, file or row is left.
   - A second import of the same page into the project names the existing document.
3. **Encryption**
   - `knowledge.db` contains no text and no picture of a changed page, checked by searching the file, including `-wal`.
   - A row that is copied to another document cannot be decrypted, and the document needs a new baseline.
   - Changing the password keeps all snapshots readable.
4. **Drift**
   - A change in Confluence shows the badge after **Check now**. The file on disk is unchanged.
   - A new inline comment, or a changed page that was changed back, shows no drift.
   - Editing, saving and MCP writes work during drift, and do not remove it.
   - An unfinished edit in Confluence shows the draft, and does not block publishing.
   - While the vault is locked, nothing is checked. After login, the check runs without a restart.
   - After deleting `knowledge.db`, a linked document needs a baseline and cannot be published.
5. **Merge by hand**
   - Changes in different paragraphs are merged into a draft with both. Changes in the same paragraph show a conflict.
   - A picture that was added in Confluence is in `_assets/` after **Mark Drift Resolved**, in the same commit as the changed link.
   - If the page changes again while the dialog is open, resolving is rejected.
6. **Publish**
   - Each of the six pages gives its original XHTML, byte for byte, when nothing was changed. This is checked without publishing.
   - After changing one paragraph, only this block differs in the XHTML preview. Inline comments of other paragraphs are still attached in Confluence.
   - Publishing after a change in Confluence that was not checked yet returns `CONFLUENCE_CHANGED`, and the page keeps the other change.
   - A changed picture is uploaded once. A second publish without a change uploads nothing.
   - If the connection is lost after the `PUT`, the app finds out whether it worked.
   - A new page appears below its parent. After a failed upload, the next try uses the same page.
   - After publishing, the next check shows no drift.
7. **Agents**
   - Without a token, no tool returns text of a page that was not merged, also not in errors or search results.
   - A second agent with the same token, but without the handle, is rejected. So are an expired, revoked and used token.
   - An agent merges a drifted document with the copied prompt, and the user sees its commit and the resolved drift.
   - No tool and no address below `/mcp` publishes, creates a token or checks Confluence.
8. **Locked project**
   - A project with an unknown profile and a damaged database names the database in every request.
9. **Build**
   - `cargo test`, `cargo clippy`, `pnpm typecheck`, `pnpm test` and `pnpm build` pass.
