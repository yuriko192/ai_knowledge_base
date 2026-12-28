# Phase 6 Specification — Text & Hybrid Search

> **Source design**: [`notes.md`](../notes.md) (Section 6, and Section 10 — *Phase 6: Text & Hybrid Search*)
> **Builds on**: [`phase-1/spec.md`](../phase-1/spec.md) to [`phase-5/spec.md`](../phase-5/spec.md)
> **Status**: Implemented.

---

## 1. Objective & Scope

Today, a document can only be found through the sidebar. Phase 6 adds a search over all live documents: by words, by meaning, and by exact text. Phase 7 offers the same search to agents.

### 1.1 In Scope
- **A search index** in each `knowledge.db` that follows every change by itself (sections 2 and 3).
- **Embeddings** from a local Ollama, calculated in the background (section 4).
- **Keyword, semantic and hybrid search** with filters (section 5).
- **Exact text search** in the files (section 6).
- **A search dialog** in the Web UI, and the state of the index in the settings (section 7).
- **Two layout improvements**, independent of search: a breadcrumb that stays visible while scrolling, and a left sidebar that does not scroll with the page (sections 7.4 and 7.5).

### 1.2 Out of Scope
| Feature | Reason |
| --- | --- |
| Search for agents (`search_knowledge`, `grep_documents`) | Phase 7. The engine functions are ready for it. |
| Searching drafts, old versions and attachments | Only live documents are searched (notes, section 5.1). |
| Changing the model in the Web UI, with progress and without a gap | Phase 12. After a change in `config.yaml`, Phase 6 only offers **Reindex** (section 4.4). |
| `confluence_synced` filter | Phase 9 |
| Installing Ollama or downloading a model | The app never does this by itself. It shows the command (section 4.3). |
| Ollama behind `https://`, and other providers | Section 4.1. HTTPS arrives in Phase 9. |
| Finding single words in Chinese, Japanese or Thai text by keyword | These languages have no spaces, and SQLite then sees one long word. Semantic and exact search work. |

### 1.3 Decisions the Notes Leave Open or That Change Them
| Question | Decision |
| --- | --- |
| How does the index know what changed? | It compares the documents with what it has indexed (section 3.1). The Phase 4 spec suggested following the commits. The comparison is simpler and also covers a rebuild, lost history and changed IDs. |
| Can a search miss a change that was just saved? | No, not in keyword search. A search updates the index first (section 3.3). |
| How is a row in `chunks_fts` found? | By `rowid`, which equals `chunks.id`. The `chunk_id` column from the notes has no index, so each delete would read the whole table. |
| When is `chunks_vec` created? | With the first answer from Ollama. Only then is the number of dimensions known. |
| What if the index is damaged? | It is created again. The project is not reported as corrupted (section 2.3). |
| Does semantic search always find something? | No. Results below a minimum similarity are left out (section 5.3). |
| Where does Ollama's state appear? | In the search dialog and the settings. If Ollama is not connected, also in a banner on every page, which can be dismissed (section 4.3). |
| What happens after a change of the model? | Nothing automatically. An error asks the user to reindex (section 4.4). |

### 1.4 Measurements
Measured on the user's Mac with SQLite 3.49, Ollama 0.40 and `embeddinggemma:300m`. The sections were taken from the files in `example/plan/`.

| What | Result |
| --- | --- |
| Embedding a query | 12 ms, or 0.8 s if the model has to be loaded first |
| Embedding 338 sections (336,000 characters), 32 per request | 10 s, so 10,000 sections take about 5 minutes |
| Keyword search in 10,000 sections | Up to 6 ms |
| Adding 10,000 sections to `chunks_fts` | 0.12 s |
| `quick_check` on a database with 10,000 sections | 2 ms without the index, 73 ms with it. Every scan runs it, so scans of a very large project get slower by this time. |
| Size of the index for 10,000 sections | About 60 MB |
| Semantic search in 10,000 sections with `sqlite-vec` 0.1.9 and `rusqlite` 0.37 (768 dimensions, debug build) | About 10 ms |

---

## 2. Index

### 2.1 Tables
Migration to schema version `4`. All tables except the virtual ones also have `created_at` and `updated_at`.

| Table | Content |
| --- | --- |
| `chunks` | As in the notes, plus `heading_id`, the anchor of the heading in the rendered page. `embedding_status` can also be `failed` (section 4.3). |
| `chunks_fts` | FTS5 with `title`, `heading_path`, `tags`, `rel_path` and `content`. Tokenizer: `unicode61 remove_diacritics 2`. |
| `chunks_vec` | `chunk_id INTEGER PRIMARY KEY, embedding FLOAT[<dimensions>] distance_metric=cosine`. Not part of the migration. |
| `search_documents` | New: `document_id` (primary key), `blob_hash`, `rel_path`. What is in the index. |

- **Indexes**: the two from the notes, and `idx_chunks_content_hash` on `chunks (content_hash)`.
- **`project_parameters`**: `search_index_version`, `embedding_model`, `embedding_dim`.
- **`search_index_version`** is a number in the code. It is increased when the rules in section 2.2 change. If the stored number differs, the index is emptied and filled again.
- **No stemming**: `deploying` does not find `deployment`. A stemmer knows only one language, and semantic search covers this.
- `sqlite-vec` is registered once per process with `register_auto_extension`, before the first database is opened. This is the only `unsafe` code of this phase.

### 2.2 Sections
A document is split at its headings. The code calls a part a *chunk*.

- **Headings** come from `pulldown-cmark` with the same options as the renderer, so a `#` in a code block is not a heading. The function that assigns the anchors in `markdown.rs` is shared. Otherwise, links to a section could lead to the wrong place.
- **`heading_path`** contains all headings above, for example `Architecture > Auth > Tokens`. It is empty for text before the first heading.
- **Size**: at most 2,000 characters, about 600 tokens. A longer section is split between blocks, then between lines, and inside a line only if the line itself is too long. All parts have the same `heading_path`.
- **Lines**: `start_line` and `end_line` count from the first line of the file, including frontmatter.
- **Frontmatter** is not part of any section. The title and tags have their own columns. Other fields are found only by exact text search.
- **HTML comments** are normal text (notes, section 3.2).
- A heading followed directly by a lower one creates no section, because its text is in the `heading_path` of the next one. A document without any text gets one empty section, so that its title can be found.

`content_hash` is the BLAKE3 hash of the text that is sent to Ollama (section 4.2). It includes the title and headings, so a renamed document gets new embeddings.

### 2.3 Damage
The index can always be created again from the documents, so it must never put a project into the `Error` state.

- `quick_check` also checks `chunks_fts` and reports `malformed inverted index for FTS5 table main.chunks_fts`. Without a change, the app would offer a rebuild of the whole database. If the message names `chunks_fts`, the app instead deletes all four tables, creates them again and repeats the check.
- `check_schema` does not check the four tables. Missing ones are created.
- `quick_check` does not notice a missing table of `chunks_vec`. If one is missing when the database is opened, `chunks_vec` is deleted, and the embeddings are calculated again.
- The Phase 2 rebuild does not copy the index. It is filled again afterwards, including the embeddings.

---

## 3. Keeping the Index Up to Date

### 3.1 What Has to Be Indexed
A document has to be indexed if `search_documents` has no row with the same `document_id`, `blob_hash` and `rel_path`. A document has to be removed if it has a row there but none in `documents`.

This is one query and needs no list of changes. A crash, a missed signal, a rebuild, or the first start after the update therefore need no special handling.

### 3.2 Indexing a Document
In one transaction:

1. Read the text from `blobs`, not from the file, so that it always belongs to the `blob_hash`.
2. Split it, and compare the sections with the existing ones by `content_hash`. Matching rows keep their `id` and embedding. Only their position and lines are updated.
3. Add new sections. If another section in the project has the same `content_hash`, its embedding is copied. Otherwise, the status is `pending_embedding`.
4. Delete the remaining old sections from all three tables.
5. Write the row in `search_documents`.

Removed documents are handled last, so that their embeddings can still be copied. This matters if only the ID of a document changed.

### 3.3 When It Happens
One background task, started by `run_server`, does all the work. The commands `init` and `status` do not index.

- **Signal**: a `tokio::sync::Notify`. `publish` triggers it on every call, and so does `take_root_config`. The revision from Phase 4 is not enough, because it does not change when only the `embeddings` settings change.
- **Batches**: at most 50 documents per transaction, so that a save does not have to wait long. The task does not run on a thread that serves requests.
- **Before each keyword or hybrid search**, up to 20 documents are indexed directly. This normally covers everything that was just saved. It uses `try_write`: if the database is busy, the search continues with the index as it is.
- If more documents are waiting, for example after the first start, the result says how many are missing.

---

## 4. Embeddings

### 4.1 Settings
The `embeddings` block exists since Phase 1. The one in `<project>/config.yaml` wins over the global one.

| Setting | Rule |
| --- | --- |
| `provider` | Only `ollama`. For any other value, semantic search is off, with this reason. |
| `base_url` | Only `http://`. For `https://`, semantic search is off, with this reason. |
| `model` | Any embedding model that Ollama has |

**The text of all documents is sent to `base_url`.** A project folder from someone else can contain another address in its `config.yaml`. The settings page therefore shows the address of each project, and the log has a warning if it is not on this computer. HTTP redirects are not followed, and proxy settings of the system are ignored.

### 4.2 Requests
`POST <base_url>/api/embed` with `model`, `input` (a list) and `truncate: true`.

| Text | Format |
| --- | --- |
| Section | `title: <title> > <heading_path> \| text: <content>` |
| Query | `task: search result \| query: <query>` |

- These are the formats of EmbeddingGemma. For models whose name does not start with `embeddinggemma`, a section is sent as `<title> > <heading_path>`, a line break and the content, and a query without any addition.
- Without `truncate`, one text that is too long makes the whole request fail. None of the 338 measured sections was too long.
- **Batches**: 32 sections per request, one request at a time, with a timeout of 120 seconds. Between two batches, the task first indexes changed documents.
- **No `ProjectHandle` is held while waiting for Ollama.** A rebuild or delete waits at most 5 seconds for all handles and would fail otherwise. After the answer, the task gets the current handle and stores only embeddings of sections that still exist.
- When the server stops, a running request is cancelled.

### 4.3 When Ollama Does Not Work
Saving, indexing and keyword search never wait for Ollama.

| Problem | Behavior |
| --- | --- |
| Not reachable, or a timeout | Sections stay `pending_embedding`. The task tries again every 30 seconds. |
| Model missing (`404`) | The same. The reason contains the command: `ollama pull embeddinggemma:300m` |
| Another error for a batch | Each section is sent alone. One that fails again gets the status `failed` and is logged. It is tried again when its text changes or the server restarts. If none succeeds, a short test text is sent first. If that fails too, all stay `pending_embedding`, the reason is shown, and the task tries again after 30 seconds. |
| An answer with a wrong number of embeddings or dimensions | Like another error |

Without waiting sections, no text is sent to Ollama. An idle server therefore does not keep the model loaded.

**Banner.** While Ollama is not connected (not reachable, or a timeout), every page shows a warning banner with a close button:

`Ollama is not connected (<base_url>). Search works by keyword and exact text only.`

- **Check**: `GET <base_url>/api/version` at the start of the server and then every 30 seconds. It loads no model and sends no document text. Without it, an idle server would not notice that Ollama stopped.
- **Several addresses**: one banner lists all that are not connected.
- **Dismissing** hides the banner in this browser until Ollama has connected and disconnected again, or the server restarts.
- A change of the connection updates open pages by the revision from Phase 4. The banner disappears by itself when Ollama connects.

### 4.4 Another Model
Embeddings of two models cannot be compared. The app never replaces them by itself. The task compares the model from the settings with `embedding_model`. If they differ and `chunks_vec` exists:

- Every page shows an error banner, which cannot be dismissed, with a button: `Project <name>: the embedding model changed from <old> to <new>. Reindex to use semantic search.` **[Reindex]**
- No text of this project is sent to Ollama, and semantic search is off for it. The existing embeddings are kept.
- Keyword and exact text search work as before. Changed sections are indexed with `pending_embedding`, and `content_hash` is still calculated for the stored model.
- Changing the setting back removes the error, and the waiting sections are embedded.

**Reindex** deletes `chunks_vec`, sets all sections of the project to `pending_embedding`, calculates their `content_hash` for the new model and stores it. The embeddings then follow in the background. Until a section has its new embedding, only keyword search finds it.

Without `chunks_vec`, nothing can be lost, so the new model is stored without asking. The project is not put into the `Error` state.

---

## 5. Search

```rust
pub async fn search(&self, request: SearchRequest) -> Result<SearchResponse>
```

### 5.1 Request
| Field | Meaning |
| --- | --- |
| `query` | At most 500 characters. Empty means no results. |
| `mode` | `hybrid` (default), `keyword` or `semantic` |
| `project` | One project, otherwise all loaded projects |
| `subproject` | Needs `project`. Includes nested subprojects. |
| `tags` | The document must have all of them. Upper and lower case are the same. |
| `path_prefix` | Start of the path inside the project, for example `billing-service/` |
| `limit` | Default 20, or 5 for the MCP tool. At most 50. There are no further pages. |

If one project cannot be read, a search over all projects skips it. If it was named in the request, the known error is returned.

### 5.2 Keyword Search
FTS5 has its own query language, in which `foo(` is an error. The user's text is therefore never passed on directly:

- Each word is put in double quotes. `expected_hash` then finds exactly these two words in a row, and `v1.2.3` works too.
- Text in double quotes stays together as a phrase.
- The last word also matches the beginning of a word, unless a space follows. This makes searching while typing useful.
- First, sections with **all** words are searched. If there are fewer than `limit`, sections with **any** of the words are added after them.
- **Order**: `bm25` with the weights 8 for `title`, 4 for `heading_path` and `tags`, 2 for `rel_path` and 1 for `content`. These are starting values.

### 5.3 Semantic Search
The nearest sections by cosine distance. The filters are applied inside the search (`chunk_id IN (SELECT ...)`), not afterwards. Otherwise, a small subproject could have no results although it has matches.

- **Minimum similarity: 0.25** for EmbeddingGemma. In the measurement, the best match for five useful questions was between 0.42 and 0.59, and between 0.08 and 0.24 for three nonsense queries. The single word `invoice`, which the files use only in example names, still reached 0.30, so the limit removes only clear misses. For other models there is no minimum, because their values differ.
- The embeddings of the last 100 queries stay in memory, because the same query often comes again.
- **Loading the model**: a search waits at most 1.5 seconds for the embedding of the query. Then it answers without semantic results, and the state is `loading`. The request to Ollama continues in the background, so the next search has the result.

### 5.4 Combining
Each search returns its best 100 sections per project. In hybrid mode, they are combined with Reciprocal Rank Fusion: `score = Σ 1 / (60 + rank)`.

- **Several projects**: the lists are merged before the ranks are assigned, keyword results by `bm25` and semantic results by similarity. Ranking each project alone would put the best result of an unrelated project at the top. The `bm25` values of two databases are not exactly comparable, which is accepted.
- **Several models**: each model has its own list, because their similarities cannot be compared.
- At most 3 sections of one document are returned, so that one long document does not fill the list.

### 5.5 Response
| Field | Content |
| --- | --- |
| `results[]` | `project_id`, `document_id`, `title`, `rel_path`, `tags`, `heading_path`, `heading_id`, `start_line`, `end_line`, `snippet`, `score`, `matched_by` (`keyword`, `semantic`) |
| `semantic` | `state`: `used`, `off` (keyword mode), `loading` or `unavailable`, and `reason`. A project that needs a reindex makes the state `unavailable`. If other searched projects work, the state is `used`, and `reason` names the projects that were left out. While the model of any searched project is loading, the state is `loading`. |
| `waiting_documents`, `waiting_sections` | Not indexed yet, and without an embedding |

- **`snippet`** is a list of `{ text, highlight }`, not HTML. The browser and agents can then use it without a risk from the content. Keyword results use the FTS5 function `snippet`. Results found only by meaning show the beginning of the section without highlights.
- If Ollama is not available, `hybrid` returns the keyword results in their order, and `semantic` returns no results. Neither is an error. `semantic.reason` says why.

---

## 6. Exact Text Search

```rust
pub async fn grep_documents(&self, request: GrepRequest) -> Result<GrepResponse>
```

| Field | Meaning |
| --- | --- |
| `pattern` | A regular expression of the `regex` crate. It has no backtracking, so no pattern can block the server for long. |
| `project`, `subproject` | As in section 5.1 |
| `ignore_case` | Default `false` |
| `limit` | Default 100 matching lines, at most 1,000 |

- It reads the files of all rows in `documents` line by line, including frontmatter. It does not use the index and never searches drafts. It does not run on a thread that serves requests.
- Each match has `project_id`, `document_id`, `title`, `rel_path`, `line` and `text`. A line is cut to 500 characters around the match.
- `more` is `true` if the limit was reached. `skipped` counts files that could not be read.
- An invalid pattern returns `400 INVALID_SEARCH` with the message of the `regex` crate.

---

## 7. Web UI

### 7.1 Routes
| Route | Purpose |
| --- | --- |
| `GET /api/search` | Sections 5 and 6. Returns JSON, or HTML for HTMX. `mode=exact` uses `grep_documents` with the query as plain text and `ignore_case`. |
| `GET /api/search/status` | Section 7.3 |
| `POST /api/search/reindex` | Section 4.4, for one `project` |

All are inside the signed router from Phase 5. New error code: `INVALID_SEARCH` (`400`), for an invalid pattern, an unknown mode, a query that is too long, or `subproject` without `project`.

### 7.2 Search Dialog
The top bar gets a field **Search**. A click, `Cmd+K` on a Mac or `Ctrl+K` elsewhere opens the dialog on every page.

- **Search while typing**: 200 ms after the last key. A new request cancels the previous one (`hx-sync`).
- **Scope**: this subproject, this project, or all projects. The default is this project, or all projects on pages without one.
- **Mode**: Hybrid, Keyword, Semantic, Exact text. The browser remembers the last choice.
- **Filters in the query**: `tag:api` and `path:billing-service/`. A line below the field explains them. Only this route understands them, because agents have their own parameters.
- **Result**: title, path, project if all are searched, `heading_path` and the snippet. The text is shown as it is in the file, not rendered.
- **Opening**: arrow keys and Enter, or a click. The link leads to the heading: `/projects/{id}/doc/{id}#<heading_id>`. An exact match leads to the section that contains its line.
- **State**, in one line below the results, only if there is something to say:

| State | Text |
| --- | --- |
| `loading` | `Loading the model…`, followed by the `reason` if there is one. The dialog searches again after 2 seconds if the query is still the same. |
| `unavailable` | `Semantic search is not available: <reason>` |
| `used` with a `reason` | `<reason>` |
| Waiting documents | `<n> documents are not indexed yet.` |
| Waiting sections | `<n> sections are found only by keyword until their embeddings are ready.` |

The dialog is outside the parts that live pages replace, so a change does not close it.

### 7.3 Settings
`/settings` gets the section **Search** with one row per project: model, address, indexed documents, sections with an embedding (`812 of 1,204`), failed sections, and the current problem with Ollama. A project that needs a reindex has a **Reindex** button.

The table refreshes every 5 seconds while sections are waiting. It does not use the revision from Phase 4, because each batch would then reload all open pages.

### 7.4 Breadcrumb While Scrolling
On a document, subproject or project page, a second breadcrumb appears directly below the top bar as soon as both the title and the breadcrumb are scrolled out of view.

- Same entries and links as the breadcrumb of the page. It disappears when the title or the breadcrumb is visible again.
- One line. It covers only the main column, not the sidebars, and does not move the content when it appears.
- It still works after a live update has replaced the page content.
- A heading opened by a link is not hidden behind it.

### 7.5 Left Sidebar
The left sidebar stays below the top bar while the page scrolls, like the right sidebar. A tree that is longer than the window scrolls inside the sidebar. Collapsing works as before. On narrow screens, where the sidebar is above the content, nothing changes.

---

## 8. Modules and Dependencies

| Path | Change |
| --- | --- |
| `src/search/chunks.rs` | New: splitting (section 2.2) |
| `src/search/index.rs` | New: sections 2.3 and 3 |
| `src/search/ollama.rs` | New: requests to Ollama |
| `src/search/query.rs` | New: FTS5 query, semantic search, combining |
| `src/search/grep.rs` | New: section 6 |
| `src/engine/search.rs` | New: `search`, `grep_documents`, status, background task |
| `src/engine/live.rs`, `src/engine/settings.rs` | Signal for the task |
| `src/db/migrations.rs`, `src/db/database.rs` | Version `4`, registering `sqlite-vec`, section 2.3 |
| `src/markdown/markdown.rs` | Headings with position and anchor, shared with the renderer |
| `src/server/search_api.rs`, `src/server/views/search.rs` | New: routes, dialog, results |
| `src/server/views/layout.rs`, `src/server/views/settings.rs` | Search field, section **Search**, banners, second breadcrumb |
| `frontend/styles/_layout.scss` | Sections 7.4 and 7.5 |
| `src/error.rs` | `INVALID_SEARCH` |
| `frontend/src/search.ts` | New, part of `app.js`: shortcut, arrow keys, filters |
| `frontend/src/app.ts` | Dismissing the banner, showing the second breadcrumb |

Newest stable versions on 2026-12-28, from crates.io. **The user approved installing these three on 2026-12-28.** They are installed in step 1 of section 9. Any other package needs a new approval.

| Package | Version | Use |
| --- | --- | --- |
| `sqlite-vec` | `=0.1.9` | Semantic search. It contains C code that is compiled with the app. 0.1.10 exists only as an alpha. |
| `reqwest` | 0.13.5 | Requests to Ollama. `default-features = false` with `json`, so without TLS until Phase 9. |
| `regex` | 1.13.2 | Exact text search |

FTS5 is already part of the bundled SQLite. The frontend needs no new package.

---

## 9. Implementation Order

Each step leaves the app working. Commit only when the user asks, not after each step.

1. **Dependencies**: add the three approved packages from section 8 to `Cargo.toml`. First check with a small program that `sqlite-vec` works with `rusqlite` 0.37: create the table, search with `chunk_id IN (SELECT ...)`, delete rows, run `quick_check`, and measure a search in 10,000 sections (target: below 50 ms). **If it does not work, stop and ask the user.** The alternative is to store the embeddings in a normal table and compare them in Rust.
2. **Index** (sections 2 and 3), with embeddings left as `pending_embedding`.
3. **Keyword and exact text search** (sections 5.2, 5.5 and 6), with the routes.
4. **Search dialog** (section 7.2) with the modes Keyword and Exact text.
5. **Embeddings** (section 4), then semantic and hybrid search (sections 5.3 and 5.4) and their modes in the dialog.
6. **Settings** (section 7.3), the two banners (sections 4.3 and 4.4) and **Reindex**.
7. **Layout** (sections 7.4 and 7.5). It does not depend on the steps before.
8. **Update documents**: the status in `README.md` and in this file, and in the Phase 4 spec the note for Phase 6 (section 5.1). `notes.md` is already updated.

---

## 10. Verification & Acceptance Criteria

Check these against a running server with a throwaway data directory. Following the project rules, new unit tests are added only on request. Existing tests that list the tables or the schema version are updated.

1. **Index**
   - After the update, an existing project with 1,000 documents can be searched by keyword within 10 seconds, without a click. Pages and saves work meanwhile.
   - Creating, editing, renaming, moving, deleting and reverting a document in the app changes the next search immediately. A change outside the app does so within 7 seconds.
   - Changing one section of a long document sends only this section to Ollama. Moving a file with a `title` in its frontmatter sends nothing.
   - The text of a draft is never found before **Save to Live**.
   - A `#` in a code block does not start a section. The line numbers match the file, also with frontmatter.
   - Killing the server during the first indexing and starting it again leads to a complete index.
2. **Damage**
   - Changing a row in `chunks_fts_content` by hand, or deleting `chunks`, does not show an error. The index is complete again after the next scan.
   - The Phase 2 rebuild of a damaged database leads to a complete index.
3. **Keyword search**
   - `foo(`, `"`, `---`, `AND`, `*`, `NEAR(a b)` and `title:x` cause no error.
   - `expected_hash`, `v1.2.3` and `Café` written as `cafe` are found. `deplo` finds `deployment`.
   - A document whose title matches comes before one that only mentions the word.
4. **Semantic and hybrid search**
   - In a copy of `example/plan/`, `what happens if I forget my password` returns the section *Forgotten Password* first, although it is not worded this way.
   - `best pizza recipe with mozzarella` has no semantic results.
   - A search in a small subproject finds its sections, even if other projects have many better ones.
   - Tags, `path_prefix`, subproject and project limit the results in all three modes.
5. **Ollama**
   - Without Ollama, saving is not slower, and hybrid search returns keyword results within the normal time. The dialog and the settings show the reason.
   - After starting Ollama, all sections have embeddings without a click. After stopping it in the middle, the rest follows later.
   - With a missing model, the reason contains the `ollama pull` command.
   - The first search after loading takes at most 2 seconds and gets the semantic results by itself afterwards.
   - Changing `model`, globally or in one project, shows the error only for the affected projects and sends none of their text to Ollama. After **Reindex**, they have new embeddings. Results never mix two models.
   - Changing `model` back before **Reindex** removes the error, and the old embeddings are used again.
   - Stopping Ollama shows the banner within 1 minute, also without any change to a document. A dismissed banner stays hidden on other pages and after a reload. It comes back after Ollama connected and stopped again.
   - Rebuilding or deleting a project while Ollama is working does not fail with `still in use`.
   - Without changes, no request to `/api/embed` is sent for one minute.
6. **Exact text search**
   - A config key in the frontmatter is found with the right line. Upper and lower case follow `ignore_case`.
   - The pattern `(a+)+$` on a line with 100,000 characters does not block other requests.
7. **Web UI**
   - The dialog opens with the shortcut on every page, also in the editor, and can be used only with the keyboard.
   - Fast typing never shows results of an older query.
   - A result opens the document at the right heading, also if two headings have the same text.
   - A document with `<script>` or `<b>` shows it as text in the snippet.
   - All three routes return `401` without a session and `403` without a signature.
   - On a long document, project and subproject page, the second breadcrumb appears only after the title and breadcrumb are out of view, also after a live update.
   - While the page scrolls, the left sidebar stays in place. A long tree can be scrolled to its last entry.
8. **Build**
   - `cargo test`, `cargo clippy`, `pnpm typecheck`, `pnpm test` and `pnpm build` pass.
