# Phase 8 Specification — Confluence-Flavored Markdown (CFM) Renderer

> **Source design**: [`notes.md`](../notes.md) (Section 3.2, and Section 10 — *Phase 8: Confluence-Flavored Markdown (CFM) Renderer*)
> **Builds on**: [`phase-1/spec.md`](../phase-1/spec.md) (Section 7), [`phase-2/spec.md`](../phase-2/spec.md), and the Draft Editor from Phase 3
> **Status**: Not implemented. Written against the code after Phase 2, when this was still Phase 3. Phases 3 to 7 come first and change the editor and the preview, so check sections 5.3, 6.2 and 7 against the code before you start.

---

## 1. Objective & Scope

Phase 1 renders standard GFM and shows all raw HTML as text. Phase 8 extends the same renderer, so that Local Live View and the editor preview also show the Confluence elements of CFM.

### 1.1 In Scope
- **Panels**: `:::info`, `:::note`, `:::warning`, `:::tip`, `:::success` (section 3.1).
- **Expand blocks**: `:::expand` (section 3.2).
- **Inline macros**: `:status[...]` and `:jira[...]` (sections 3.3 and 3.4).
- **Table of contents**: `::toc` (section 3.5).
- **`confluence-xml` blocks** as a card with the unchanged XML (section 3.6).
- **Complex tables** written as raw HTML, with merged cells, cell shading and Markdown inside cells (section 4).
- **One rule for mistakes**: anything that is not valid CFM stays visible as it was written (section 2.4).

### 1.2 Out of Scope
| Feature | Reason |
| --- | --- |
| Converting between CFM and Confluence Storage XHTML | Phase 9. Phase 8 only keeps parsing separate from HTML output, so that Phase 9 can reuse it (section 5.1). |
| Rendering the content of `confluence-xml` blocks | Unknown macros cannot be rendered. The card shows the XML. |
| Loading the title or status of a Jira issue | Needs credentials (Phase 5) and a Jira client. The badge shows only the key. |
| Raw HTML outside tables, such as `<br>` or `<div>` | It stays visible as text, as in Phase 1. |
| Serving images from `_assets/` | Already added in Phase 3. |
| Toolbar buttons or autocompletion for CFM | Not planned. Phase 8 changes only the rendering, not the CodeMirror editor from Phase 3. |
| Dark colors for panels and badges | Phase 11. Phase 8 defines the colors as tokens (section 6.1). |

Rendering never changes a file. There is no new crate, route, database table or setting.

---

## 2. Directive Syntax

`pulldown-cmark` does not support directives, so this section defines the syntax and section 5 the parsing.

### 2.1 Containers
```markdown
:::info[Optional title]
Any Markdown, including lists, tables, code blocks and other containers.
:::
```

- **Opening line**: three or more colons, directly followed by a known name and an optional `[title]`. Only spaces may follow. The names are lowercase.
- **Closing line**: only colons, and spaces after them. It closes the innermost open container that was opened with the same number of colons. Containers inside that one that are still open are not closed by it and stay text (section 2.4).
- **Nesting** works with the same number of colons, because an opening line always has a name. A different number is allowed, for example `::::expand` around `:::info`.
- **No blank lines needed**: both lines end the paragraph, list or table before them.
- **Inside lists and quotes**: the lines may be indented, follow `>`, or be the first line of a list item. Opening and closing line must be in the same list item, quote or table cell.
- An indentation of four or more spaces makes it a code block, as everywhere in Markdown.

### 2.2 Leaf and Inline Directives
| Directive | Form | Position |
| --- | --- | --- |
| Table of contents | `::toc` | Alone on its line, with the same position rules as a container line |
| Status | `:status[TEXT]` or `:status[TEXT]{color=green}` | Anywhere in text, including headings, links and table cells |
| Jira issue | `:jira[KEY-123]` | Anywhere in text |

- An inline directive does not start directly after an ASCII letter, a digit, `:` or `\`. Therefore `a:status[x]` and `\:status[x]` are text.
- `{...}` is allowed only for `status`, and only with `color`. The value may be in double quotes. A `{` directly after `]` always belongs to the directive, so an invalid one makes the whole directive text.

### 2.3 Titles and Labels
- They are plain text, because Confluence stores them as plain text. `:::info[**Bold**]` shows the asterisks.
- They must be on one line. Brackets inside must be balanced, or be escaped as `\[` and `\]`. A backslash before any ASCII punctuation is removed, as in Markdown.
- A `|` inside a label does not split a GFM table cell. `\|` also works, and is better for other Markdown tools.
- An empty container title counts as no title. An empty status or Jira label is invalid.

### 2.4 Invalid Input Stays Visible
Text that looks like a directive but is not valid is shown exactly as written. Nothing is dropped, guessed or repaired. Examples:

| Input | Result |
| --- | --- |
| `:::danger`, `:::info Title`, `::: info` | Text, because the name or form is unknown |
| `:::info` without a closing line | The line is shown as a paragraph. The text after it renders normally. |
| `:::` without an open container | A paragraph with `:::` |
| `:status[X]{color=orange}` | Text, because the color is unknown |
| `:jira[abc]` | Text, because it is not an issue key |

- An unclosed container does not extend to the end of the document. Otherwise the whole preview would jump into a panel while the user types the first line.
- There is no warning banner for these cases, because the visible text already shows the mistake. The banner stays reserved for script content.

---

## 3. Rendering

All class names start with `cfm-`. Titles, labels and XML are always HTML-escaped.

### 3.1 Panels
```html
<div class="cfm-panel cfm-panel-warning" role="note" aria-label="Warning">
  <p class="cfm-panel-title">Title</p>
  <div class="cfm-panel-body">...</div>
</div>
```

| Name | Color | Icon |
| --- | --- | --- |
| `info` | Blue | i |
| `note` | Yellow | Exclamation mark |
| `warning` | Red | Cross |
| `tip` | Green | Light bulb |
| `success` | Green | Check mark |

- Without a title, the title element is left out. The panel type is never shown as a made-up title.
- The title is not a heading, so it is not in the table of contents.
- The names follow the Confluence macros `info`, `note`, `warning` and `tip`. The Atlassian documentation does not name their colors, so Phase 9 compares them with a real page (section 8).

### 3.2 Expand
`<details class="cfm-expand">` with the title in `<summary>`. It is closed at first and needs no JavaScript. Without a title it shows `Click here to expand...`, the default of Confluence.

- Headings inside an expand are in the table of contents. A click on such an entry must open the block.
- The preview is replaced after every change, which would close all blocks while the user types. Section 6.2 prevents this.

### 3.3 Status
`<span class="cfm-status cfm-status-green">TEXT</span>`. The text keeps its letter case.

- Colors: `grey` (default), `red`, `yellow`, `green`, `blue`, `purple`. `gray` means `grey`. Upper and lower case do not matter.
- Confluence documents all of these except purple for its status macro. Purple exists in the Atlassian Document Format, so it is accepted, and Phase 9 decides how to publish it (section 8).

### 3.4 Jira
A badge with the issue key. A valid key matches `[A-Z][A-Z0-9_]+-[1-9][0-9]*`.

- **Link**: `<site>/browse/<KEY>`, opened in a new tab like other external links. `<site>` is the `base_url` of the project's `default_confluence_profile` without a trailing `/` and `/wiki`. For example, `https://acme.atlassian.net/wiki` gives `https://acme.atlassian.net/browse/KEY-123`.
- **No link**: the badge is shown without a link if the project has no profile, the profile is unknown, or the `base_url` does not start with `http://` or `https://`. The same applies inside another link, because links cannot be nested.
- Phase 9 adds the `confluence_profile` of a document, which then wins over the project default.

### 3.5 Table of Contents
`<nav class="cfm-toc" aria-label="Table of contents">` with the same entries, order and indentation as the sidebar on the document page.

- All headings of the document are listed, including those before the directive and inside containers and table cells.
- Without headings it shows `No headings in this document.`
- In headings, a status or Jira directive counts as its label: `## Plan :status[DRAFT]` gives the title `Plan DRAFT` and the ID `h-plan-draft`, without the color.

### 3.6 `confluence-xml` Blocks
A fenced code block whose first info word is `confluence-xml` becomes a card:

- **Header**: `Confluence macro: <name>`, with the first `ac:name="..."` in the block. Without one it is `Confluence content`.
- **Note**: `Not rendered here. The XML is kept unchanged.`
- **Body**: the exact XML in `<pre><code>`, with a maximum height and its own scrollbar.

The XML is never parsed as HTML. As in every code block, script content in it causes no warning.

---

## 4. Raw HTML Tables

Confluence tables with merged or shaded cells do not fit into GFM, so CFM stores them as raw HTML. This is the only raw HTML that is rendered.

```html
<table>
<tr><th colspan="2">Release</th></tr>
<tr>
<td data-highlight-colour="#e3fcef">Backend :status[DONE]{color=green}</td>
<td>

- Markdown works between blank lines
- `code`, links and panels too

</td>
</tr>
</table>
```

### 4.1 When a Table Is Rendered
- An HTML block that starts with `<table` is rendered if every allowed tag in it is closed in the right order, up to the matching `</table>`. The start and end must be in the same list item or quote.
- Otherwise the whole HTML is shown as text, as in Phase 1. There is no repair of missing closing tags.
- A blank line inside a table ends the HTML block in Markdown. The text up to the next HTML line is then normal Markdown. The renderer therefore matches the tags across several HTML blocks.
- After a Markdown list in a cell, `</td>` must not be indented. An indented tag belongs to the last list item, so the table would be incomplete and shown as text.
- Inline directives also work in cells without blank lines. Containers and `::toc` need blank lines around them, like all other Markdown in a cell.

### 4.2 Allowed Markup
The renderer never copies a tag from the document. It writes every tag again from this list:

| Tags | Attributes |
| --- | --- |
| `table`, `caption`, `thead`, `tbody`, `tfoot`, `tr` | None |
| `colgroup`, `col` | `span`, `style` |
| `th`, `td` | `colspan`, `rowspan`, `scope`, `align`, `valign`, `style`, `data-highlight-colour` |
| `p`, `br`, `strong`, `b`, `em`, `i`, `u`, `s`, `del`, `sub`, `sup`, `code`, `pre`, `ul`, `li`, `blockquote`, `span` | None |
| `ol` | `start` |
| `a` | `href`, `title` |

- **Other tags** in a complete table, including closing tags without a start, are shown as text at their place. Comments are shown as text too. Text directly between rows is moved above the table by the browser, but stays visible.
- **Other attributes** are left out, including `class`, `id` and all event handlers. `id` could collide with an element of the app.
- **Numbers** (`span`, `colspan`, `rowspan`, `start`) must be integers from 1 to 1000. `scope`, `align` and `valign` accept only their HTML keywords.
- **`style`** keeps only `background-color`, `color`, `text-align`, `vertical-align` and `width`. `background` is accepted if its value is a color, and written as `background-color`.
- **Colors** are a hex value, a name made of letters, or `rgb()` / `rgba()` with numbers. Widths are a number with `px` or `%`. Any other value, such as `url(...)`, drops that property.
- **`data-highlight-colour`** is how Confluence marks a shaded cell. It becomes a `background-color`, unless `style` already sets one.
- **Links** go through the same checks and rewriting as Markdown links (`sanitize_url`, `rewrite_link`, new tab for external links).
- **Entities**: text keeps entities such as `&nbsp;`. In attributes, `&amp;`, `&lt;`, `&gt;`, `&quot;` and `&#39;` are decoded before the checks. Every value is escaped again when it is written, so any other entity cannot hide an unsafe scheme.

### 4.3 Script Warning
The existing check for script content also runs on the source of raw tables, directive titles and labels. The banner then appears as in Phase 1, although the content was already made harmless by the rules above.

---

## 5. Parsing

### 5.1 Module Layout
| File | Content |
| --- | --- |
| `markdown/cfm.rs` (new) | Finds directives, parses the document, matches containers. Its result is a list of events that contains no HTML of the app. |
| `markdown/table.rs` (new) | Reads the tags of raw tables, and checks tags and attributes |
| `markdown/markdown.rs` | Heading IDs, links, script warning, HTML output |

```rust
pub enum CfmEvent<'a> {
    Markdown(Event<'a>),
    ContainerStart { kind: ContainerKind, title: Option<String> },
    ContainerEnd(ContainerKind),
    Status { text: String, color: StatusColor },
    Jira { key: String },
    Toc,
    ConfluenceXml(String),
    Table(TableToken), // Checked tag or text of a raw table
    RawHtml(String),   // Shown as text
}
```

Phase 9 turns the same events into Confluence Storage XHTML, so both outputs always agree on what is a directive.

### 5.2 Placeholders Instead of a Second Markdown Parser
Splitting the text at `:::` lines would need its own detection of code blocks, and would break reference links and footnotes that are defined in another part. Looking for `:::` in the parsed events does not work either: after a list, the closing `:::` becomes part of the last list item.

Therefore directives are replaced before parsing, and the whole document is parsed once:

1. Remove the frontmatter, and choose a private-use character that does not occur in the text, starting at `U+E000`. It is called `S` below.
2. Go through each line. Replace every valid directive with a placeholder, and remember its source text and values in a list. `N` is the index in that list.
   - Container line or `::toc`: `<!--SNS-->`. The indentation, `>` and list marker before it stay.
   - Inline directive: `SNS`.
3. Parse with `pulldown-cmark` and the options from Phase 1. An HTML comment is a block of its own that ends on the same line, and it also ends a paragraph, list or table. This gives exactly the rules in section 2.1.
4. Find complete raw tables (section 4.1).
5. Match containers. Every list item, quote, footnote and open tag of a raw table is a separate scope, and a container must open and close in the same one. Tables are found first, so a container that closes inside a table cell stays text.
6. Create the `CfmEvent` list:
   - An HTML block that consists of only one placeholder becomes the directive, or a paragraph with the source text if its container was not matched.
   - An inline placeholder in normal text or in the text of a raw table becomes the directive. In an image description it becomes its label.
   - Everywhere else the placeholder is replaced with its source text: code, code block info, other HTML, tag attributes, and link and image destinations and titles.

Step 2 does not need to know where code blocks are, because step 6 restores them. No placeholder may ever reach the output.

This was tested with a scratch program and `pulldown-cmark` 0.13.6, the version in `Cargo.lock`:
- Placeholders end paragraphs, lists, quotes, tables and footnotes without a blank line, and stay inside list items and quotes.
- Reference links and footnotes work across containers.
- In fenced code, indented code and inline code, the placeholders arrive complete, so the source can be restored.
- Markdown between blank lines in a raw table is parsed, and the tags before and after it arrive as HTML events on the same level. With an indented `</td>` after a list they do not (section 4.1).

`pulldown-cmark` sends one event per line of an HTML block. Collect the events of a block before checking it, because a tag can span several lines. As a side effect, raw HTML that is shown as text gets one box per block instead of one per line.

### 5.3 Interface
```rust
#[derive(Default)]
pub struct RenderContext<'a> {
    pub rewrite_link: Option<&'a dyn Fn(&str) -> Option<String>>,
    pub jira_site: Option<String>, // For example https://acme.atlassian.net
}

pub fn render_html(raw_markdown: &str) -> RenderedMarkdown; // Empty context
pub fn render_html_with(raw_markdown: &str, context: &RenderContext) -> RenderedMarkdown;
```

- `render_html_with` replaces `render_html_with_links`. `RenderedMarkdown` does not change.
- `render_document_html` in `server/links.rs` sets both fields. A new `KnowledgeEngine::jira_site(slug)` reads the project and root config.
- Order inside `render_html_with`: create the events, assign heading IDs with the labels of directives, then write the HTML. `::toc` needs all headings, so it is written last from the finished list.

---

## 6. Web UI

### 6.1 Styles
- New `frontend/styles/_cfm.scss` for everything under `.gfm-body`, loaded next to `_gfm.scss` in `pages/document.scss` and `pages/editor.scss`.
- New color tokens in `_tokens.scss` for the panels and the six status colors: background, border and text. No fixed colors in `_cfm.scss`, so that Phase 11 only has to change the tokens.
- Panel icons are CSS masks in `_cfm.scss`. The type is available to screen readers through `aria-label`, not only through color.
- The first and last element in a panel, expand block or table cell has no outer margin.
- A wide table or long XML line scrolls inside its panel or card, not the page.

### 6.2 Editor Preview
- **Open expand blocks stay open**: before htmx replaces `#preview-pane`, `editor.ts` remembers the open blocks by title and position among blocks with the same title. After the swap it opens them again.
- **New Document page**: the preview request gets `?project_id=...`, so that Jira badges are links there too. `POST /api/preview` accepts `project_id` without `doc_id`. Local links are still not rewritten, because the document has no path yet.

---

## 7. Implementation Order

Each step leaves the app working. Commit only when the user asks, not after each step.

1. **Separate parsing from output** without changing features: `CfmEvent` with `Markdown` and `RawHtml` in the new `markdown/cfm.rs`, `RenderContext` and `render_html_with` in `markdown/markdown.rs`, and the call in `server/links.rs`. The existing tests must pass; only the test that uses `render_html_with_links` changes its call.
2. **Add containers, status, Jira without a link, and TOC** (sections 2, 3.1 to 3.5, and 5.2).
3. **Add the `confluence-xml` card** (section 3.6).
4. **Add the styles** (section 6.1).
5. **Add Jira links** (sections 3.4 and 6.2): `engine.rs`, `server/links.rs`, `server/api.rs`, `views/document.rs`.
6. **Keep expand blocks open in the preview** (section 6.2): `frontend/src/pages/editor.ts`.
7. **Add raw tables** (section 4): new `markdown/table.rs`. This comes last, because it is the only step that lets HTML from a document into the page.
8. **Update documents**:
   - `README.md` and this file: the status.
   - Phase 1 spec: the renderer (section 7) and the module layout (section 2.1).
   - `notes.md`, section 3.2: the rules for closing, nesting and escaping, invalid input, and Markdown in table cells.

---

## 8. Open Points for Phase 9

These do not affect the renderer, but the syntax must be able to answer them:

- **`success` panel**: Confluence documents only the storage macros `info`, `tip`, `note` and `warning`. Check on a real page how the success, error and purple note panels of the Cloud editor are stored, and compare the panel colors.
- **Purple status**: check whether the storage format accepts it.
- **Macros with parameters that CFM cannot express**, such as a TOC with `minLevel` or a panel with `icon=false`: import them as `confluence-xml` blocks, so that nothing is lost.

---

## 9. Verification & Acceptance Criteria

Check these against a running server with a throwaway data directory. Following the project rules, unit tests are added only on request. Every rendering check applies to both Local Live View and the editor preview.

1. **Containers**
   - All five panels and the expand block render with and without a title, and directly after a paragraph, list and table without blank lines.
   - A panel in an expand block works with the same and with a different number of colons. Panels in a list item and in a quote stay inside them.
   - A panel can contain a list, a GFM table, a code block with a `:::` line in it, and a heading that appears in the table of contents.
   - A reference link in a panel works if its definition is outside.
2. **Inline macros**
   - Every status color renders, also in headings, table cells, bold text and links.
   - With a profile, a Jira badge opens `<site>/browse/<KEY>` in a new tab. Without a profile, or with an unknown one, it is a badge without a link.
   - On the New Document page, Jira badges are links in the preview.
3. **Table of contents**
   - `::toc` lists the same entries as the sidebar, and each entry jumps to its heading. A heading in a closed expand block is opened and shown. Check this in Chrome and Firefox.
4. **`confluence-xml`**
   - The card names the macro and shows the XML character for character, including `<`, `&` and `:::`.
5. **Raw tables**
   - The example from section 4 renders with the merged header, the shaded cell, the badge and the list.
   - A table without `</td>`, and a table inside `<div>`, are shown as text. The rest of the document renders normally.
   - `</div></article>`, `<style>`, `<iframe>` and `<img onerror=...>` in a cell are shown as text and do not change the page around the table.
   - `onclick`, `javascript:` links (also with entities such as `java&#115;cript:`) and `style="background:url(...)"` have no effect. `onclick` and a plain `javascript:` link also show the script warning.
6. **Invalid input**
   - Every example from section 2.4 is shown as written.
   - All directives in fenced code, indented code and inline code are shown as written.
   - Typing `:::info` at the top of a long document in the editor does not move the rest into a panel until the closing line exists.
   - HTML comments are still visible everywhere, including in raw tables.
7. **Nothing else changes**
   - A document without CFM renders as before, except that raw HTML of several lines is one box.
   - [`notes.md`](../notes.md) and this file, which contain many examples, show them all as text. No page source contains a placeholder.
   - Opening and previewing a document does not change its file.
8. **Editor**
   - An open expand block stays open while the user types in the editor.
9. **Build**
   - `cargo test`, `cargo clippy`, `pnpm typecheck` and `pnpm build` pass.
