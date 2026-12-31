# Phase 10 Specification — Partial Page Rendering & Sidebar Refresh

> **Source design**: [`notes.md`](../notes.md) (Section 10 — *Phase 10: Performance: Partial Page Rendering & Sidebar Refresh*)
> **Builds on**: [`phase-4/spec.md`](../phase-4/spec.md) (section 5, live pages), [`phase-5/spec.md`](../phase-5/spec.md) (sessions), [`phase-6/spec.md`](../phase-6/spec.md) (search dialog)
> **Status**: Draft of 2026-12-31, not reviewed. Nothing is implemented. The open question is in section 1.6.
> **Priority**: Performance comes first in every decision of this phase (section 1.2).

---

## 1. Objective & Scope

Every page contains the sidebar with all documents of all projects. A click on a link loads all of it again, and the browser builds it again. Phase 10 makes the sidebar cheap to build, loads it once, keeps it, and replaces only the content.

### 1.1 Why
Measured on 2026-12-31 with a release build on the same computer, and a short document. The browser is headless WebKit. The values are medians or typical values of 6 to 11 loads.

| Documents | Projects | Size of the page | Of this, sidebar | Server | Page ready in the browser |
| --- | --- | --- | --- | --- | --- |
| 20 | 1 | 46 KB | 27 KB | 1 ms | 30 ms |
| 1,000 | 5 | 611 KB | 586 KB | 4 ms | 190 ms |
| 10,000 | 10 | 5.3 MB | 5.3 MB | 35 ms | 1,500 ms |

**The browser needs the time, not the server.** Reading the 5.3 MB is not slow either: decoding them takes 10 ms. A profile of one full page load in headless Chromium, with 10,000 documents and all folders open, shows what is (about 1.1 s in total):

| Work | Time |
| --- | --- |
| Layout: position and size of every entry | 390 ms |
| Matching the CSS rules to 51,500 elements | 160 ms |
| Preparing to paint | 150 ms |
| Scripts | 90 ms |
| Turning the HTML into elements | 70 ms |

**Causes:**
1. The sidebar is built again on every page.
2. Closed folders cost as much as open ones. They only have a height of zero, for the animation, so the browser still lays out everything in them.
3. Each document has 5 nested elements. Two of them exist only for the animation, and each entry is a CSS grid of its own.
4. `restoreTreeState` closes the saved folders one by one, and `syncTreeInert` goes through the whole sidebar after each. With 100 closed folders, the page took **3.7 s instead of 1.1 s**.
5. **Every edit of any document replaces the sidebar in all open pages**, because each entry contains the hash of its document (section 3.3).

**Prototype of a cheaper sidebar** (Chromium, 10,000 documents, time to build only the sidebar). Each row includes the ones above it:

| Change | 100 folders closed | All folders open |
| --- | --- | --- |
| Today | 1,381 ms | 458 ms |
| Close the saved folders in one go | 538 ms | Same |
| `display: none` for closed folders | 100 ms | Same |
| Without the two elements for the animation | 67 ms | 239 ms |
| `content-visibility: auto` | Not measured | 48 ms |

**Prototype of a navigation** (WebKit). It replaced the content and moved the active mark in a page that keeps its sidebar, with the layout after each step:

| Documents | Content | Active mark | `inert` (no longer needed, section 3.5) |
| --- | --- | --- | --- |
| 1,000 | 2 to 4 ms | 1 ms | 1 to 3 ms |
| 10,000 | 3 to 6 ms | 2 to 3 ms | 14 to 24 ms |

### 1.2 Performance First
If two solutions conflict, the faster one wins, also over animations and over less code. It does not win over correct data, protected access, or use with a keyboard or screen reader.

- **Limits**, on the computer from section 1.1, in Chromium, with 10,000 documents:

| Action | Today | Limit |
| --- | --- | --- |
| Full page load until the text is visible | 210 to 330 ms | 100 ms |
| Full page load until the sidebar is complete, all folders open | 1,100 ms | 400 ms |
| The same with 100 closed folders | 3,700 ms | 250 ms |
| Click on a link until the new content is visible | 1,100 ms | 50 ms |
| Opening or closing a folder with 100 documents | Not measured | 50 ms |

- **Measure each step** of section 8 before and after, with the same data, in Chromium, Firefox and WebKit. A step that makes something slower is changed or taken back.
- **A navigation touches only two entries of the sidebar**: the old active one and the new one, with the folders around them.
- **No script reads positions or sizes while the page loads**, because this forces a layout. Work that the text does not need starts after the text is visible.
- **Nothing goes through all entries** if the sidebar has nothing for it to do (section 4.4).

### 1.3 In Scope
- **A sidebar that is cheap to build**, also with closed folders (section 3.5).
- **A cached copy of the sidebar** for full page loads (section 3.6).
- **Pages without the sidebar**, and an address of its own for the sidebar (sections 2 and 3).
- **Navigation** that replaces only the content (section 4).
- **Changes in the app** without a full page load (section 5).
- **Live updates** that load the sidebar only if it looks different (section 6).
- **A visible message** if the documents of a project cannot be listed (section 3.4).

### 1.4 Out of Scope
| Feature | Reason |
| --- | --- |
| The editor, **New Document**, login and setup | They keep full page loads, as the notes say. The editor has its own script of 1 MB and its own stream. |
| Replacing only one project in the sidebar | With section 3.5, replacing all of it is fast enough. Add it if the limits are missed after a change. |
| Loading pages before the click | The server answers in milliseconds. |
| Keeping the finished sidebar in the memory of the server | It takes at most 35 ms with 10,000 documents, and only after a full load or a change. |
| Animations between pages | Not asked for. |
| Periodic refresh of the sidebar | Phase 4 already updates open pages after every change. |

### 1.5 Decisions the Notes Leave Open or That Change Them
| Question | Decision |
| --- | --- |
| HTMX for the navigation, as in the notes? | **No, a small module of our own** (section 4). `live.ts` already loads a page in the background and replaces its parts. `hx-boost` would be a second way to do the same, with its own history. It also stores pages in `sessionStorage`, so text would stay in the browser after logout. HTMX stays for forms and buttons. |
| Another answer for `HX-Request`? | **No.** No page contains the sidebar any more, so a full visit and a navigation get the same HTML. There is one version of each page to maintain. |
| Who marks the active item? | The browser, from an address that the page contains (section 3.2). So the sidebar is the same for all pages. |
| **Settings** and **Add...** of the active project? | The sidebar contains them for every project, and CSS shows them only for the active one. |
| Styles of the pages? | They become part of `app.css`, except for the editor and the login (section 2.3). |
| Does a hidden change of a document refresh the sidebar? | No longer. The hash is read when a document is dropped (section 3.3). |
| The folding animation? | **Removed.** It is the reason why closed folders are expensive. A folder opens and closes at once, and only the arrow still turns. |
| An empty sidebar after a full page load? | The text comes first. The cached copy fills the sidebar shortly after it, and the current one replaces it if something changed (section 3.6). Without a copy, such as after a login, the sidebar is empty for a moment. Its width is reserved, so nothing moves. |
| Do folders start closed, and load their documents when opened? | **No.** Closed folders cost almost nothing with section 3.5. This is only the fallback if the limits are missed (section 3.7). |

### 1.6 Open Question for the User
**Where is the code of Phase 9?** The user says that Phase 9 is done, but on 2026-12-31 `main` ends with its spec, here and on GitHub. This phase needs nothing from it. If the code exists, it has to be here before step 3 of section 8, and this spec has to be compared with it (section 7.2).

---

## 2. Pages

### 2.1 Parts
A page has six parts with `data-live` and a hash. All pages have all six, also if a part is empty. The editor and **New Document** have them too, but are never replaced.

| Part | Content | Change |
| --- | --- | --- |
| `counters` | Errors and warnings in the top bar | None |
| `sidebar` | Empty in the page. Filled from section 3. | New |
| `main` | Notices, banners, breadcrumb, content | None |
| `toc` | Table of contents | Empty on pages without one. Today it is missing there. |
| `dialogs` | Move dialog, **New Subproject**, **New Project** | The last two are outside of the parts today. |
| `search-scope` | Scope selection and hidden fields of the search dialog | New. It depends on the project of the page. |

- The button for the table of contents is always in the top bar. CSS hides it if there is no `#toc-sidebar`.
- The login, lock and search dialogs, the toasts and the top bar stay in the page during a navigation. So a search keeps its text and its results.
- **Search**: `hx-trigger` listens to the scope selection directly, and would lose it when the part is replaced. Instead, `search.ts` listens for `change` on the form and triggers `search-again`.

### 2.2 Values on `<body>`
| Attribute | Meaning |
| --- | --- |
| `data-revision`, `data-fixed-content` | As today |
| `data-active-project` | ID of the project. Missing outside of a project, or if it does not exist. |
| `data-active-link` | Address of the item to mark in the sidebar |

`data-active-link` follows the rules of today: the document for its page and its history, the draft for the editor of a new document, the subproject for its page, and otherwise the project. A navigation replaces all four attributes.

### 2.3 Styles and Scripts
- `document`, `history`, `project`, `dashboard` and `settings` move from `styles/pages/` into `app.css`, after the shared styles and in this order. Their class names were compared: only `.toc-list` is in two files, and there with different selectors. `app.css` grows from 24 KB to about 52 KB, but `document.css` is no longer loaded.
- `pages/document.ts` and `pages/settings.ts` (17 KB together) move into `app.js`. Both already listen on `document`.
- `editor.css`, `editor.js`, `auth.css` and `login.js` stay separate. `editor.css` no longer contains its own copy of `gfm` and `cfm`.

### 2.4 Data for a Page
`build_webpage` no longer lists the documents and drafts of all projects. `project_docs` and `project_drafts` leave `WebpageContext`. Three places used them:

| Place | New source |
| --- | --- |
| Drafts on the project, subproject and settings pages | The handler lists the drafts of this project |
| Number of nested documents in the delete dialog of a subproject | The handler lists the documents of this subproject |
| Subproject of a document, for the scope of the search | The handler already has the document |

`list_project_summaries` stays, because the counters, banners, dashboard and move dialog need all projects.

---

## 3. Sidebar

### 3.1 Address
`GET /sidebar` returns the HTML inside the part and its hash in the header `X-Part-Hash`. With `?hash=<hash>` and an equal hash, it returns `204` without a body.

- It is a page route: it needs the session cookie, but no signature, and sends `Cache-Control: no-store`. A signed address would first have to wait for the key.
- `sidebar` becomes a reserved first part of `mcp_path` (Phase 7 spec, section 2.4). A `config.yaml` that uses it gets the existing error at the start.
- `app.js` requests it at once, before `DOMContentLoaded`, with the hash of the cached copy if there is one (section 3.6). Editor and **New Document** load it in the same way.
- **If it fails**, the sidebar shows `The sidebar could not be loaded.` The app tries again after 5 seconds. A redirect to the login opens the login dialog, as for live updates.
- While the first request runs, the part has `aria-busy="true"`.

### 3.2 Active Item
`markActive()` runs after each navigation and each time the sidebar was replaced:

1. Remove `is-active` and `is-current-project`.
2. Find the link whose `href` is `data-active-link`. Mark it, or its row if it is a project. Without a match, for example for a document that was deleted, nothing is marked.
3. Move `has-active` from the folders around the old item to those around the new one (section 3.5).
4. Mark the project from `data-active-project` with `is-current-project`. CSS then shows its buttons.

- The buttons and the **Add...** menu are in the row of every project without an error. The ID of the menu contains the project ID.
- **New Subproject** in the menu opens the dialog of the page. This is right, because only the menu of the active project is visible.
- Collapsed folders are restored before the sidebar is shown for the first time. So the part of `INLINE_SCRIPT` that builds `tree-initial-state` is deleted, and so is the code that removes it. The policy header calculates the hash of the script by itself.
- The scroll position of the sidebar and the focus in it stay during a navigation. If the active item is outside of the visible area, the sidebar does not scroll to it, as today.

### 3.3 No Hash of the Document
`data-move-hash` is removed from the sidebar, because it changes with every edit. When a document is dropped into another folder, `moveEntry` reads the current hash with `GET /api/projects/{project_id}/documents/{id}` and sends it.

- **What changes**: the move no longer notices that the document was edited after the sidebar was loaded. This is harmless, because a move keeps the content. An edit between the two requests still returns `STALE_VERSION`.
- The table on the project page keeps the hash, because it shows the time of the last change anyway.

After this, the sidebar changes only with names, paths, order, health, and drafts of new documents.

### 3.4 Listing Errors
Today, a project whose documents cannot be listed looks empty, and only the log has the reason. The sidebar now shows `Documents could not be listed.` in the tree of this project. The other projects are not affected, and the log stays.

### 3.5 Cheap to Build
1. **Close all saved folders in one go.** `restoreTreeState` reads the saved keys, goes through the folders once and sets their classes and `aria-expanded`. Nothing else goes through the entries.
2. **Closed folders get `display: none`.** The browser then skips everything in them. They also cannot get the focus and are hidden from screen readers, so `syncTreeInert` and `inert` in the tree are deleted.
3. **A closed folder with the active item** still shows only the path to this item, as today. `markActive()` sets the class `has-active` on each `li` and each folder panel around the item, and the rules use it instead of `:has()`:
   - `.tree-children.is-collapsed:not(.has-active)` is hidden.
   - In `.tree-children.is-collapsed.has-active`, each `li:not(.has-active)` is hidden.
4. **Fewer elements.** `tree-item-slot`, `tree-item-slot-inner` and `tree-children-inner` are deleted. A document is only `li > a`, and the link itself shortens a long name with `…`. The folding transitions and `tree-initializing` are deleted too.
5. **`content-visibility: auto`** on the entries, so that the browser skips those outside of the visible area.
   - `contain-intrinsic-size` is the real height of a row, so that the scroll bar does not jump.
   - The focus ring and the line that shows where a dragged entry lands must not be cut off.
   - **Only if no browser gets slower.** In WebKit, it made the layout of the current elements slower (637 ms instead of 255 ms). Measure it again with the new elements. If one browser is still slower, leave it out.

Points 1 to 4 need nothing else from this phase, and point 1 can be released alone.

### 3.6 Cached Copy
After each time the sidebar was loaded, `app.js` saves its HTML, its hash and the first part of the revision (the start of the server) in IndexedDB, in a database of its own, `cowrite_cache`. `localStorage` and `sessionStorage` are too small: both refused the 5.3 MB. Reading it from IndexedDB took 13 ms.

On a full page load:

1. The text appears. Nothing waits for the sidebar.
2. `app.js` reads the copy. If it is from the same start of the server, it is shown, with the saved folders and the active item.
3. `app.js` requests `/sidebar?hash=<hash of the copy>`. **If nothing changed, the answer is `204`**: nothing is transferred, and the sidebar is not built a second time.
4. Otherwise, the new sidebar replaces the copy and is saved. The scroll position stays.

- **Not current for a moment**: a new document can be missing, and an old name can be shown. A link to a deleted document shows the `404` page. Dragging is off until step 3 or 4 is done, so that no old order is saved.
- **Deleted** on logout, on **Lock Vault**, and when the login or setup page opens, which also covers a session that ended. It contains names and paths of documents, but no text.
- **After a restart or an update of the server**, the copy is ignored, so old HTML never meets new styles.
- **Without IndexedDB**, or if it is full, the sidebar is loaded as in section 3.1. No message is shown.
- Saving starts after the sidebar is visible, and only if the hash changed.
- If the current sidebar cannot be loaded, the copy stays visible, dragging stays off, and the app tries again after 5 seconds. The message from section 3.1 is shown above it.

**Kept only if it helps**: the sidebar must be complete earlier with the copy than without it, with 1,000 and with 10,000 documents. The copy saves only the transfer (56 ms with 10,000 documents), so this has to be measured.

### 3.7 Fallback: Load Folders When They Are Opened
Only if the limits from section 1.2 are missed after sections 3.5 and 3.6. The sidebar then contains only the open folders and those around the active item, and a folder loads its entries when it is opened for the first time.

- In a prototype with 10,000 documents and one open folder, the sidebar had 0.18 MB instead of 5.3 MB, and was built in 13 ms (WebKit).
- **It costs**: folders have to start closed, the first opening needs a request, and Ctrl+F does not find entries that are not loaded. So it is not built without asking the user again.

---

## 4. Navigation

### 4.1 Which Links
New module `frontend/src/navigate.ts` with one function, `navigate(address)`. One listener for `click` on `document` calls it for links. Clickable table rows and `moveEntry` call it directly.

A link is loaded in place if **all** of this is true:

- A left click without Ctrl, Cmd, Shift or Alt, and nobody called `preventDefault`.
- Same origin, no `target` and no `download`.
- The path and query differ from the current ones. Otherwise it is a jump to an anchor, or a reload by the browser.
- Neither the current nor the new address needs a full load. These do: `…/edit`, `…/new`, `…/assets/…`, and everything outside of `/`, `/settings` and `/projects/…`.

All other links work as before.

### 4.2 Steps
1. Cancel a navigation or live update that is still running. **The last click wins.**
2. Load the address with `fetch`, `redirect: "manual"` and `cache: "no-store"`.
3. Save the scroll position of the old page, then call `pushState`.
4. Close menus and dialogs, and remove the bar for changed pages.
5. Replace `counters`, `main`, `toc`, `dialogs` and `search-scope`, whatever their hashes are. Take over the title and the attributes from section 2.2.
6. Set up the new parts with `initReplaced`, and call `markActive()`.
7. Scroll to the anchor, to the text of a search result, or to the top.
8. Move the focus to `<main>` (`tabindex="-1"`), so that keyboards and screen readers start at the new content.

- **An error page** (`404`, `500`) has the same parts and is shown in the same way.
- **Full load instead**, with `location.assign`: no connection, a redirect (for example to the login), or an answer without the part `main`.
- **After a restart of the server**, the next navigation is a full load. The first part of the revision shows this. Otherwise, an open tab would use the old `app.js` with pages of a new version.
- After 300 ms without an answer, `<main>` gets `aria-busy="true"` and is shown paler.
- A form with unsaved values is left without a question, as today.

### 4.3 Back, Forward and Reload
- `popstate` loads the page of the address again. Pages are not stored in the browser, so nothing outdated is shown and nothing remains after logout.
- `history.scrollRestoration` is `manual`, because the browser would scroll before the content is there. The position is saved in `history.state`, 200 ms after the last scrolling and before each navigation. It is restored after Back, Forward and reload. After diagrams were drawn, it is restored again, unless the user has already scrolled.
- If only the anchor differs, nothing is loaded. The saved position is restored if there is one.

### 4.4 Code That Runs Once per Page Today
| Code | Change |
| --- | --- |
| `initFloatingCrumbs` | Checks the address at every update, not only at the start. It no longer runs while the page loads: its `getBoundingClientRect` forced a layout of 160 ms. It runs on scrolling, and after a replacement only if the page is scrolled. |
| `initReplaced` for the sidebar | Only restores the folders and calls `markActive()`. HTMX, rename fields and relative times skip the sidebar, because it contains none of them. |
| `initDiagrams` and `initFlash` | Become one function that runs after the first load and after each navigation: draw, then scroll to the anchor or the search result |
| `initTocToggle` | The button always exists. The state of the aside is set in `initReplaced`, as today. |
| `initLive` | Section 6 |
| Buttons that load themselves again, such as the state of the search index | No change. HTMX stops when the element is gone. |

---

## 5. Changes in the App

Today, the server answers forms with `HX-Redirect` or `HX-Refresh`, and HTMX loads the full page. **The server does not change.** `app.js` handles `htmx:beforeOnLoad`, which runs before HTMX reads these headers, and prevents the default:

| Header | New behavior |
| --- | --- |
| `HX-Redirect` | `navigate(address)`. If a full load is needed, such as for a new draft, `location.assign`. |
| `HX-Refresh` | Load the current address in place, and keep the scroll position |

- Afterwards, the sidebar is requested again with its hash (section 3.1). It is therefore current even while the stream is reconnecting.
- If the address is the current one, for example after saving the project settings, no history entry is added.
- If the user already went to another page, the answer of the old one does not navigate.
- `window.location.reload()` in `settings.ts` and `live.ts` becomes the same function. The login, logout and editor keep full loads.
- Dragging in the sidebar already changes the order in the page. The following live update brings the same order.

---

## 6. Live Updates

The rules from the Phase 4 spec, section 5.3, stay: what is not replaced while the user does something, and the bar for changed pages. What changes:

- **Two requests**: the page for its parts, and `/sidebar?hash=…`. Each has its own revision. Otherwise, a navigation that already shows the newest content would hide that the sidebar is older.
- **After a navigation**, the revision of the new page counts as shown. A newer revision that the stream reported meanwhile is kept, so the page is loaded once more. Revisions of the same server start are compared by their number.
- **The stream stays open** during a navigation.
- An answer for an address that is no longer open is ignored.
- **Page is gone**: the link in the bar leads to the project if the `404` page has `data-active-project`, and otherwise to the dashboard. Today the sidebar in the page decides this.
- The comparison of styles, scripts and parts (`layout()`) is deleted, because all pages with live updates now have the same ones.
- The new dialogs in `dialogs` follow the existing rule, so an open **New Project** dialog is not replaced.

---

## 7. Modules and Dependencies

### 7.1 Files
| Path | Change |
| --- | --- |
| `src/server/pages.rs` | Section 2.4, handler for `/sidebar` |
| `src/server/server.rs` | Route `/sidebar`, existing tests |
| `src/server/history_pages.rs` | Styles, drafts, `data-active-link` |
| `src/server/views/layout.rs` | Parts, attributes of `<body>`, shorter `INLINE_SCRIPT`, sidebar as its own function |
| `src/server/views/components.rs` | Sidebar tree without the active state, the hash, and the elements for the animation |
| `src/server/views/{project,search,history}.rs` | Sections 2.1 and 2.4 |
| `src/config/config.rs` | `sidebar` as a reserved name |
| `frontend/src/navigate.ts` | New: section 4 |
| `frontend/src/sidebar.ts` | New: loading, folders, `markActive` and the cached copy (section 3). The code for the folders moves here from `app.ts`. |
| `frontend/src/live.ts` | Section 6. It shares loading and replacing with `navigate.ts`. |
| `frontend/src/app.ts` | Sections 4.4 and 5 |
| `frontend/src/auth/menu.ts`, `frontend/src/pages/login.ts` | Delete the cached copy |
| `frontend/src/{flash,rendered,search}.ts`, `frontend/src/pages/{document,settings}.ts` | Sections 2.1, 2.3, 4.4 and 5 |
| `frontend/styles/` | Sections 2.3 and 3.5, buttons of the active project, hidden button for the table of contents |

- **Packages**: none, neither in Rust nor in the frontend.
- **Database**: no migration. **Errors**: no new code. **MCP**: no change, except for the reserved name.

### 7.2 Phase 9
Phase 9 has to follow these points, whether it is built before or after this phase:
- The status badge of a document is part of `/sidebar`. It is one element, and only on documents that have a status. **Import from Confluence** is in the menu of each project, and its dialog is in `dialogs`.
- Confluence Mode (`/doc/{id}/confluence`) can be loaded in place. The files below it need a full load, like `assets`.

---

## 8. Implementation Order

The largest gains with the least change come first. Each step leaves the app working and is measured (section 1.2). Commit only when the user asks, not after each step.

1. **Close the saved folders in one go** (section 3.5, point 1), and no layout by `initFloatingCrumbs` while the page loads (section 4.4).
2. **Cheap sidebar** (section 3.5, points 2 to 5). Until step 5, the server sets `has-active`, and `INLINE_SCRIPT` hides the closed folders with the new rules.
3. **Styles and scripts** (section 2.3). Nothing should look different.
4. **Parts** (section 2.1) and the search scope. The sidebar is still in the page.
5. **Sidebar**: active state in the browser, no hash, listing errors (sections 2.2, 3.2 to 3.4).
6. **Own address** (sections 2.4, 3.1 and 6). Pages no longer contain the sidebar.
7. **Navigation** (section 4).
8. **Changes in the app** (section 5).
9. **Cached copy** (section 3.6). Take it back if it does not help.
10. **Measure everything again** as in section 1.1, and write the results there. If a limit is missed, ask the user about section 3.7.
11. **Update documents**:
   - `README.md` and this file: the status.
   - `notes.md`: the text and milestone of Phase 10 (performance first, cheap sidebar, cached copy, no `HX-Request`, no periodic refresh), and the bundles per page in section 9.
   - Phase 4 spec: the parts in section 5.3.
   - Phase 7 spec: the reserved names in section 2.4.

---

## 9. Verification & Acceptance Criteria

Check these in a browser against a running server with a throwaway data directory. Following the project rules, unit tests are added only on request. Existing tests that read the sidebar from a page are changed to use `/sidebar`, among them `only_the_parts_of_a_page_that_changed_get_a_new_hash` and `the_page_of_something_deleted_still_lists_what_is_left`.

1. **Speed**, with the data from section 1.1
   - All limits from section 1.2 are met in Chromium. In Firefox and WebKit, nothing is slower than before this phase.
   - Closing or opening one folder does not go through the other folders.
   - With an unchanged cached copy, a full page load gets `204` for the sidebar and builds it once.
   - A navigation makes one request for the page and none for `/sidebar`. The page of a short document is smaller than 50 KB with 10,000 documents.
   - An agent that edits a document does not replace the sidebar in an open page. The request for it returns `204`.
2. **Navigation**
   - Links in the sidebar, breadcrumb, content, table rows, search results and history work in place. The title, address, active item, table of contents and buttons of the project are right on each page.
   - The scroll position, collapsed folders and an open search text stay.
   - Ctrl+click and the middle button open a new tab. Links to files, to the editor and to other websites work as before.
   - Clicking three links quickly shows only the last page, and Back leads to the page before the first click.
   - Diagrams are drawn, relative times are shown, and renaming, moving and deleting work on a page that was opened in place.
   - **Scope of the search**: after going from one project to another, **This project** searches the new one.
   - With the keyboard, Tab after a navigation leads into the new content.
3. **Back, forward and reload**
   - Each returns to the old scroll position, also on a page with diagrams, and after returning from the editor.
   - Back between two anchors of one document does not load the page.
   - After logout, Back shows the login page. `sessionStorage` and `localStorage` contain no text of a document.
4. **Sidebar**
   - Opening an address directly shows the content and then the sidebar, without moving the content and without folders that open and close.
   - A closed folder with the active document shows only the path to it, also with folders inside of folders. After going to another document, the old path is hidden.
   - Tab and a screen reader skip the entries of closed folders. Ctrl+F finds entries of open folders, also outside of the visible area.
   - The scroll bar does not jump while scrolling through 10,000 entries. The focus ring and the line for dropping are complete.
   - **Cached copy**: after a document was added while the app was closed, the old sidebar appears first and then the current one. Until then, dragging does nothing.
   - After logout, **Lock Vault** and an ended session, `cowrite_cache` is gone once the login page is open. After a restart of the server, the old copy is not shown.
   - With IndexedDB turned off, the sidebar loads as without a copy.
   - The sidebar is current after creating, renaming, moving, deleting and reordering, after **Rescan**, and after a change outside the app. This also works while the event stream is blocked, except for the outside change.
   - Dragging a document into another folder works directly after an agent edited it.
   - If the documents of one project cannot be read, its tree shows the message, and the other projects are listed.
   - If `/sidebar` fails once, the message appears, and the sidebar follows after 5 seconds. With a cached copy, the copy stays visible below the message.
5. **Changes in the app**
   - Creating a project, subproject and document, saving settings, restoring and reverting show the right page without a full load, except for the editor. No dialog or menu stays open.
   - An error in a form is still shown in the form.
   - Saving a slow form and going to another page meanwhile does not lead back.
6. **Live updates**
   - All checks from the Phase 4 spec, section 9, item 5, still work, also on a page that was opened in place.
   - A change that happens during a navigation is shown afterwards.
   - After a restart of the server, open pages reconnect, and the next click loads the full page.
   - Deleting the open document outside the app shows the bar with a link to the project. Deleting its project shows a link to the dashboard.
7. **Access**
   - Without a session, `/sidebar` redirects to the login. A navigation after logging out in another tab leads to the login, and then to the wanted page.
   - `mcp_path: /sidebar` stops the start with a clear error.
   - The browser console shows no violation of the content security policy.
8. **Build**
   - `cargo test`, `cargo clippy`, `pnpm typecheck`, `pnpm test` and `pnpm build` pass.
