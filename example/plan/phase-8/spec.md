# Phase 8 and 8.5 Specification — Confluence-Flavored Markdown (CFM) Renderer and Mermaid Diagrams

> **Source design**: [`notes.md`](../notes.md) (Section 3.2, and Section 10 — *Phase 8: Confluence-Flavored Markdown (CFM) Renderer* and *Phase 8.5: Mermaid Diagram Rendering*)
> **Builds on**: [`phase-1/spec.md`](../phase-1/spec.md) (Section 7), and the code after [`phase-7/spec.md`](../phase-7/spec.md)
> **Status**: Phase 8 (section 9, steps 1 to 8) is implemented, but not yet compared with real pages (section 11, item 13). Phase 8.5 (steps 9 to 11) and the steps for both phases (12 and 13) are implemented and were checked in Chrome on 2026-12-29, not in Firefox. Plan approved by the user on 2026-12-28. On the same day the user set the goal in section 1.0. The changes that follow from it are not reviewed yet.

---

## 1. Objective & Scope

Phase 1 renders standard GFM and shows all raw HTML as text. Phase 8 extends the same renderer, so that Local Live View, old versions and the editor preview also show the Confluence elements of CFM. Phase 8.5 draws `mermaid` code blocks as diagrams in the same places. Both phases share this spec.

### 1.0 Goal
**An imported Confluence page looks the same in this app as in Confluence** (user, 2026-12-28). Everything that is visible on a page therefore needs a CFM syntax and is rendered. Nothing visible may be dropped silently.

- Phase 8 defines and renders the syntax. Phase 9 imports the pages. So the goal can be checked with real pages only after Phase 9. Until then it is checked with documents written by hand.
- The editor keeps its three views **Code Only**, **Side by Side** and **Preview** (user, 2026-12-29). The preview shows the Markdown as Confluence would show the page. There is no WYSIWYG editing.
- The six pages from section 1.4 are the test pages. They are in `test-pages/` at the root of the repository. The folder is in `.gitignore`, because the pages are internal and the repository is public.
- "The same" means the same content, structure, colors, sizes and alignment. These differences stay:
  - Logos of Jira, Confluence, Figma and other products are replaced with a general link icon. Fonts and all other icons are the originals (section 6.4).
  - Jira and link cards show the key or address until Phase 9 loads titles and statuses. Sites without a stored profile, such as Figma, always show the address.
  - Macros of other apps, except Mermaid, and macros that Confluence calculates, such as a list of child pages, are shown as a card (section 3.6).
  - Comments are not shown.

### 1.1 In Scope
- **Panels**: `:::info`, `:::note`, `:::success`, `:::warning`, `:::error`, `:::tip` (section 3.1).
- **Expand blocks**: `:::expand` (section 3.2).
- **Inline macros**: `:status[...]`, `:jira[...]` and `:mention[...]` (sections 3.3, 3.4 and 3.7).
- **Table of contents**: `::toc`, also limited to some heading levels (section 3.5).
- **`confluence-xml` blocks** as a card with the unchanged XML (section 3.6).
- **Images** with caption, width and alignment (section 3.8).
- **Sizes** of tables, panels, expand blocks, code blocks and rules (section 3.9).
- **Link cards, dates, columns, synced blocks and text formatting** (sections 3.10 to 3.13).
- **Complex tables** written as raw HTML, with merged cells, cell shading and Markdown inside cells (section 4).
- **One rule for mistakes**: anything that is not valid CFM stays visible as it was written (section 2.4).
- **Search**: results keep opening the right heading (section 5.4).
- **Mermaid diagrams**, without internet access (section 7, Phase 8.5).
- **Instructions for agents** about CFM and Mermaid (section 8).

### 1.2 Out of Scope
| Feature | Reason |
| --- | --- |
| Converting between CFM and Confluence Storage XHTML | Phase 9. Phase 8 only keeps parsing separate from HTML output, so that Phase 9 can reuse it (section 5.1). |
| Rendering the content of `confluence-xml` blocks | Unknown macros cannot be rendered. The card shows the XML. |
| Loading the title or status of a Jira issue, or the title of any other linked page | Needs credentials (Phase 5) and a client for each site. The badge shows only the key, and other links show their text. |
| Drawing PlantUML | Real pages contain PlantUML source as plain code blocks next to an exported image. It stays a code block. |
| Editing in the rendered page (WYSIWYG) | Not planned (section 1.0) |
| Raw HTML outside tables, such as `<div>` | It stays visible as text, as in Phase 1. The only exceptions are the formatting tags in section 3.13. |
| Serving images from `_assets/` | Already added in Phase 3. |
| Toolbar buttons or autocompletion for CFM | Not planned. |
| Dark colors for panels, badges and diagrams | Phase 11. Phase 8 defines the colors of panels and badges as tokens (section 6.1). |
| Links from a diagram to documents of the app | The links are inside the drawing, which the server does not see. They are not rewritten. |
| Publishing diagrams to Confluence | Phase 9 (section 10). |

Rendering never changes a file. There is no new crate, route, database table or setting. Phase 8.5 adds one npm package, `mermaid` (section 7.2).

### 1.3 Decisions
| Question | Decision |
| --- | --- |
| Install `mermaid` 13.0.0? | Yes (confirmed by the user on 2026-12-28). Install it only in its implementation step (section 9, step 10), not earlier. |
| Do agents learn about the new syntax? | Yes, the MCP instructions cover both CFM and Mermaid (confirmed by the user on 2026-12-28). They change last, once everything renders. |
| Which names do panels have? | The names of the Confluence Cloud editor, so that `:::note` is purple and `:::warning` is yellow (section 3.1). This follows from the goal in section 1.0. |
| Is a `mermaid` code block drawn? | A Mermaid app macro is drawn. A code block that Confluence shows as code stays code, and is written as ` ```mermaid source ` (section 7.1). |
| Which views does the editor have? | The existing ones: Code Only, Side by Side and Preview (decided by the user on 2026-12-29). |
| Fonts and icons of Atlassian? | Yes, the originals (asked for by the user on 2026-12-29). Their licenses allow it (section 6.4). |

### 1.4 Comparison with Real Pages
On 2026-12-28 the syntax was compared with six real Confluence Cloud pages (three technical designs and three product requirement documents). They were read as HTML through the Atlassian MCP server. That is the editor format, not the storage format, so the storage details are still open (section 10).

| Found on the pages | Count | Result for this spec |
| --- | --- | --- |
| Panels | 13: 7 `note`, 5 `info`, 1 `warning`. None has a title. | Names and colors follow the Cloud editor, and `error` is added (section 3.1). |
| Status badges | 91, in all six colors, also in headings and table cells | Already covered. Purple is confirmed. |
| Links shown as a card | 81: 63 to Jira issues, 18 to Confluence, Figma and Google Docs. No Jira macro. | `:jira[...]` stands for a Jira card. `:card[...]` stands for the others (section 3.10). |
| Mentions of people | 47, all in table cells | New `:mention[...]` (section 3.7) |
| Tables of contents | 4, all with a parameter: `style=none` or `maxLevel=3` | `::toc` has no list markers and accepts levels (section 3.5). |
| Tables | 117. 51 of them do not fit into GFM, because of shading, lists, code, images, merged cells or a missing header row. | Already covered (section 4) |
| Expand blocks | 31, none in a table cell. They contain tables, panels, images and diagram sources. | Already covered |
| Images | 68, all with a width and an alignment, 32 with a caption. No caption is in a table cell. | Caption, width and alignment (section 3.8) |
| Own widths | 116 of 117 tables, and 76 panels, expand blocks, code blocks, rules and synced blocks. 61 tables have column widths. | New sizes (section 3.9) |
| Centered paragraphs | 4, all in table cells | `style` on `p` in raw tables (section 4.2) |
| Mermaid diagrams | 6 in the "Mermaid Diagram" app, and 16 as code blocks with the language `mermaid`, inside expand blocks | Two forms, because Confluence draws only the first (section 7.1) |
| Other elements | 2 tables inside a table cell, 8 synced blocks that each hold one image, 4 inline files, and many inline comments | Nested raw tables (section 4), `:::synced` (section 3.12), links, and Phase 9 for comments (section 10) |

---

## 2. Directive Syntax

`pulldown-cmark` does not support directives, so this section defines the syntax and section 5 the parsing.

### 2.1 Containers
```markdown
:::info[Optional title]
Any Markdown, including lists, tables, code blocks and other containers.
:::
```

- **Opening line**: three or more colons, directly followed by a known name, an optional `[title]` and optional attributes `{...}` (section 2.2). Only spaces may follow. The names are lowercase.
- **Closing line**: only colons, and spaces after them. It closes the innermost open container that was opened with the same number of colons. Containers inside that one that are still open are not closed by it and stay text (section 2.4).
- **Nesting** works with the same number of colons, because an opening line always has a name. A different number is allowed, for example `::::expand` around `:::info`.
- **No blank lines needed**: both lines end the paragraph, list or table before them.
- **Inside lists and quotes**: the lines may be indented, follow `>`, or be the first line of a list item. Opening and closing line must be in the same list item, quote or table cell.
- An indentation of four or more spaces makes it a code block, as everywhere in Markdown.

### 2.2 Leaf and Inline Directives
| Directive | Form | Position |
| --- | --- | --- |
| Table of contents | `::toc` or `::toc{minLevel=2 maxLevel=3}` | Alone on its line, with the same position rules as a container line |
| Status | `:status[TEXT]` or `:status[TEXT]{color=green}` | Anywhere in text, including headings, links and table cells |
| Jira issue | `:jira[KEY-123]` | Anywhere in text |
| Mention | `:mention[@Name]{id=ACCOUNT_ID}` | Anywhere in text |
| Link card | `:card[https://...]`, or `::card[https://...]` for a large one | Anywhere in text, or alone on its line |
| Date | `:date[2026-12-28]` | Anywhere in text |
| Table size | `::table{width=1331 cols=309,1022}` | On its own line before a GFM table |
| Rule with a width | `::rule{width=1800}` | Alone on its line |

- An inline directive does not start directly after an ASCII letter, a digit, `:` or `\`. Therefore `a:status[x]` and `\:status[x]` are text.
- `{...}` contains `name=value` pairs, separated by spaces. A value may be in double quotes. Only these names are allowed, each at most once:

  | Directive | Attributes |
  | --- | --- |
  | `status` | `color` |
  | `mention` | `id` (required) |
  | `toc` | `minLevel`, `maxLevel` |
  | Panels, `expand`, `rule` | `width` |
  | `panel` | `color`, `icon`, `width` |
  | `synced` | `id` (required), `width` |
  | `table` | `width`, `cols`, `align` |
  | `column` | `width` (in percent) |

- A `{` directly after `]` or the name of a container or leaf directive always belongs to the directive, so an invalid one makes the whole directive text.

### 2.3 Titles and Labels
- They are plain text, because Confluence stores them as plain text. `:::info[**Bold**]` shows the asterisks.
- They must be on one line. Brackets inside must be balanced, or be escaped as `\[` and `\]`. A backslash before any ASCII punctuation is removed, as in Markdown.
- A `|` inside a label does not split a GFM table cell. `\|` also works, and is better for other Markdown tools.
- An empty container title counts as no title. An empty label of an inline directive is invalid.

### 2.4 Invalid Input Stays Visible
Text that looks like a directive but is not valid is shown exactly as written. Nothing is dropped, guessed or repaired. Examples:

| Input | Result |
| --- | --- |
| `:::danger`, `:::info Title`, `::: info` | Text, because the name or form is unknown |
| `:::info` without a closing line | The line is shown as a paragraph. The text after it renders normally. |
| `:::` without an open container | A paragraph with `:::` |
| `:status[X]{color=orange}` | Text, because the color is unknown |
| `:jira[abc]` | Text, because it is not an issue key |
| `:mention[@Name]` | Text, because the account ID is missing |
| `::toc{maxLevel=9}` | Text, because the level is not from 1 to 6 |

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
| `note` | Purple | Note page |
| `success` | Green | Check mark |
| `warning` | Yellow | Exclamation mark |
| `error` | Red | Cross |
| `tip` | Green | Light bulb |

- Without a title, the title element is left out. The panel type is never shown as a made-up title.
- The title is not a heading, so it is not in the table of contents.
- `info`, `note`, `success`, `warning` and `error` are the panel types of the Cloud editor and of the Atlassian Document Format. `tip` exists only as a macro of the legacy editor, and is kept for old pages.
- **Same name, different panel**: the storage format still uses the older macro names. There, the `note` macro is the yellow panel and the `warning` macro is the red one. So `:::note` is not the `note` macro. Phase 9 must translate the names (section 10).
- The Atlassian documentation does not name the colors. The table comes from general knowledge of the editor. Step 5 takes the exact colors and icons from a real page (section 6.4).
- Custom panels of the Cloud editor have their own color and emoji: `:::panel{color=#DEEBFF icon=🚀}`. Both are optional. The color follows the rules in section 4.2.
- The Cloud editor has no panel titles. The title stays optional in CFM, because the older macros have one.

### 3.2 Expand
`<details class="cfm-expand">` with the title in `<summary>`. It is closed at first and needs no JavaScript. Without a title it shows `Click here to expand...`, the default of Confluence.

- Headings inside an expand are in the table of contents. A click on such an entry must open the block.
- The preview is replaced after every change, and an open page after every new version. Both would close all blocks. Section 6.2 prevents this.

### 3.3 Status
`<span class="cfm-status cfm-status-green">TEXT</span>`. The text keeps its letter case.

- Colors: `grey` (default), `red`, `yellow`, `green`, `blue`, `purple`. `gray` means `grey`. Upper and lower case do not matter.
- These are the six colors of the Cloud editor, which calls grey `neutral`. All of them are used on real pages (section 1.4).

### 3.4 Jira
A badge with the issue key. On Cloud pages this is a link to the issue that is shown as a card, not the Jira macro (section 1.4). A valid key matches `[A-Z][A-Z0-9_]+-[1-9][0-9]*`.

- **Link**: `<site>/browse/<KEY>`, opened in a new tab like other external links. `<site>` is the `base_url` of the project's `default_confluence_profile` without a trailing `/` and `/wiki`. For example, `https://acme.atlassian.net/wiki` gives `https://acme.atlassian.net/browse/KEY-123`.
- **No link**: the badge is shown without a link if the project has no profile, the profile is unknown, or the `base_url` does not start with `http://` or `https://`. The same applies inside another link, because links cannot be nested.
- Phase 9 adds the `confluence_profile` of a document, which then wins over the project default.

### 3.5 Table of Contents
`<nav class="cfm-toc" aria-label="Table of contents">` with the same entries, order and indentation as the sidebar on the document page. The list has no bullets or numbers, like `style=none` in Confluence.

- All headings of the document are listed, including those before the directive and inside containers and table cells.
- `minLevel` and `maxLevel` limit the list to these heading levels. They are integers from 1 to 6, and `minLevel` must not be larger than `maxLevel`. The defaults are 1 and 6. The sidebar always shows all levels.
- If there is no heading to list, it shows `No headings in this document.`
- In headings, an inline directive counts as its label: `## Plan :status[DRAFT]` gives the title `Plan DRAFT` and the ID `h-plan-draft`, without the color.

### 3.6 `confluence-xml` Blocks
A fenced code block whose first info word is `confluence-xml` becomes a card:

- **Header**: `Confluence macro: <name>`, with the first `ac:name="..."` in the block. Without one it is `Confluence content`.
- **Note**: `Not rendered here. The XML is kept unchanged.`
- **Body**: the exact XML in `<pre><code>`, with a maximum height and its own scrollbar.

The XML is never parsed as HTML. As in every code block, script content in it causes no warning.

### 3.7 Mention
`<span class="cfm-mention">@Name</span>`, a badge with the label as it is written.

- `id` is the Atlassian account ID, for example `712020:0a1b2c3d-0000-0000-0000-000000000000`. It may contain only ASCII letters, digits, `:`, `-` and `_`.
- The ID is needed to publish the mention again, because Confluence stores only the ID. It is not shown and is not a link.
- A `confluence-xml` block cannot replace this directive, because it is a block and mentions are inside sentences and table cells.

### 3.8 Images
An image that is alone in its paragraph and has a Markdown title becomes a figure:

```markdown
![flow.png](./_assets/design/a1b2c3d4-flow.png "High Level Diagram")
```

```html
<figure class="cfm-figure"><img src="..." alt="flow.png"><figcaption>High Level Diagram</figcaption></figure>
```

- The caption is plain text, except for links, which Phase 9 added because captions in Confluence contain them. The image has no `title` attribute then, because it would repeat the caption.
- An image inside a sentence, a list item without its own paragraph, or a GFM table cell keeps its title as a tooltip, as in Phase 1.
- **Size and alignment** follow the image directly: `![flow.png](./_assets/design/a1b2c3d4-flow.png "High Level Diagram"){width=278 align=left}`. `width` is in pixels. `align` is `center` (default), `left`, `right`, `wide` or `full`. Text after an image that is not valid here stays visible, and so does an escaped `\{`.
- The parser delivers this `{...}` as normal text after the image. It is read from the events, without a placeholder.

### 3.9 Sizes
Confluence stores widths in pixels. They are kept, because a table of 1800 pixels looks wrong in a narrow text column.

- **Panels, expand blocks and rules**: `width`, as in `:::info{width=1800}`.
- **Code blocks**: attributes after the language, as in ` ```json {width=760 wrap=true} `. Without a language, they stand alone: ` ``` {width=760} `. Confluence wraps long lines only with `wrap=true`.
- **GFM tables**: a `::table{...}` line directly before the table, with blank lines allowed between them. `cols` lists the width of every column. Without a table after it, or with a wrong number of columns, the line is shown as text. So a simple table with a width stays a readable GFM table. `align` takes the values of images. `wide` and `full` win over `width`.
- **Raw tables**: `data-table-width` and `data-layout` on `table`, and `col` for the columns (section 4.2). The layouts `wide`, `full-width` and `align-start` have an effect. `data-table-width` wins over `wide` and `full-width`.
- **Rendering**: the width becomes the CSS property `--cfm-width`. An element that is wider than the text column extends on both sides, up to the available space. Beyond that, tables and code scroll inside their own box. Without a width, an element is as wide as the text column.
- The text column has the width of a normal Confluence page. A page set to full width in Confluence uses all the available space. Phase 9 stores this as `confluence_width: full` in the frontmatter.

### 3.10 Link Cards
`:card[https://...]` is a link that Confluence shows as a card, for example to a page, a Figma file or a Google document. `::card[https://...]` on its own line is the large form.

- It renders as a badge with an icon for the site and the address, and opens in a new tab. The address goes through `sanitize_url`, and only `http` and `https` are valid.
- Phase 9 passes known titles and statuses to the renderer, for `:jira` too. They are not written to the file, because they change without an edit.
- An embedded view, such as a video, is also shown as the large card, because the Content-Security-Policy allows no frames.

### 3.11 Dates and Columns
- `:date[2026-12-28]` becomes `<time class="cfm-date" datetime="2026-12-28">28 Dec 2026</time>`. An invalid date is text.
- Columns are containers. On a narrow screen they are placed below each other. `:::columns` may directly contain only `:::column`, otherwise both are shown as text.

```markdown
:::columns
:::column{width=50}
Left
:::
:::column{width=50}
Right
:::
:::
```

### 3.12 Synced Blocks
`:::synced{id=RESOURCE_ID}` contains the text that Confluence shows at this place. It renders only its content, without a border. The ID is needed to publish the block again.

### 3.13 Text Formatting
Markdown has no underline, colors, or raised and lowered text. These inline tags are therefore rendered everywhere, with the rules from section 4.2: `<u>`, `<sub>`, `<sup>`, `<br>`, and `<span>` with a `style` of `color` or `background-color`.

- An opening tag needs its closing tag in the same paragraph. Otherwise it is shown as text.
- Every other inline tag, and every comment, stays visible as text.

---

## 4. Raw HTML Tables

Confluence tables with merged or shaded cells do not fit into GFM, so CFM stores them as raw HTML. Besides the inline tags in section 3.13, this is the only raw HTML that is rendered.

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
| `table` | `data-table-width`, `data-layout` |
| `caption`, `thead`, `tbody`, `tfoot`, `tr` | None |
| `colgroup`, `col` | `span`, `style` |
| `th`, `td` | `colspan`, `rowspan`, `scope`, `align`, `valign`, `style`, `data-highlight-colour` |
| `p` | `style`, only with `text-align` |
| `br`, `strong`, `b`, `em`, `i`, `u`, `s`, `del`, `sub`, `sup`, `code`, `pre`, `ul`, `li`, `blockquote` | None |
| `span` | `style`, only with `color` and `background-color` |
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
    ContainerStart { kind: ContainerKind, title: Option<String>, attributes: ContainerAttributes },
    ContainerEnd(ContainerKind),
    Status { text: String, color: StatusColor },
    Jira { key: String },
    Mention { name: String, account_id: String },
    Toc { min_level: u8, max_level: u8 },
    Card { url: String, large: bool },
    Date(String),
    Rule { width: Option<u32> },
    TableSize { width: Option<u32>, cols: Vec<u32>, align: Option<Align> }, // Before the table
    ImageSize { width: Option<u32>, align: Option<Align> },                 // Before the image
    CodeAttributes { width: Option<u32>, wrap: bool },                      // Before the code block
    ConfluenceXml(String),
    Mermaid(String),
    Table(TableToken), // Checked tag or text of a raw table
    RawHtml(String),   // Shown as text
}
```

Phase 9 turns the same events into Confluence Storage XHTML, so both outputs always agree on what is a directive.

### 5.2 Placeholders Instead of a Second Markdown Parser
Splitting the text at `:::` lines would need its own detection of code blocks, and would break reference links and footnotes that are defined in another part. Looking for `:::` in the parsed events does not work either: after a list, the closing `:::` becomes part of the last list item.

Therefore directives are replaced before parsing, and the whole document is parsed once:

1. Remove the frontmatter, and choose a private-use character that does not occur in the text, starting at `U+E000`. A numeric reference such as `&#xE000;` counts as an occurrence. It is called `S` below.
2. Go through each line. Replace every valid directive with a placeholder, and remember its source text and values in a list. `N` is the index in that list.
   - Container line or `::toc`: `<?SNS?>`. The indentation, `>` and list marker before it stay. A comment as the placeholder would end a comment of the document that is around the directive.
   - Inline directive: `,SNS,`. The punctuation keeps `**` next to a directive working.
3. Parse with `pulldown-cmark` and the options from Phase 1. A `<?...?>` line is an HTML block of its own that ends on the same line, and it also ends a paragraph, list or table. This gives exactly the rules in section 2.1.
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
    pub rewrite_image: Option<&'a dyn Fn(&str) -> Option<String>>,
    pub jira_site: Option<String>, // For example https://acme.atlassian.net
}

pub fn render_html(raw_markdown: &str) -> RenderedMarkdown; // Empty context
pub fn render_html_with(raw_markdown: &str, context: &RenderContext) -> RenderedMarkdown;
```

- This replaces today's `render_html_with_links` and `render_html_with`. `RenderedMarkdown` does not change.
- `render_document_html` in `server/links.rs` sets all three fields. Live view, old versions and the preview of a draft already use it. A new `KnowledgeEngine::jira_site(slug)` reads the project and root config.
- Order inside `render_html_with`: create the events, assign heading IDs with the labels of directives, then write the HTML. `::toc` needs all headings, so it is written last from the finished list.

### 5.4 Search
Since Phase 6, search splits documents with `headings()` and `block_starts()` from `markdown/markdown.rs`. A result links to the ID of its heading, so both sides must read directives in the same way. Otherwise `## Plan :status[DRAFT]` would have two different IDs.

- Both functions use the placeholders and events from section 5.2.
- **Offsets**: a placeholder has a different length than its directive, so the positions from the parser are mapped back to the original text. A position inside a placeholder becomes the start of its directive.
- The text of a section stays the original Markdown, including the directives.
- Every container line is a block of its own, so a long panel can be split between the blocks inside it.
- **`INDEX_VERSION` becomes 2**, because headings with directives change. Every project is indexed again on the first start. This also deletes the embeddings, so they are calculated again in the background. Until then, keyword search works, as it does for a new project.

---

## 6. Web UI

### 6.1 Styles
- New `frontend/styles/_cfm.scss` for everything under `.gfm-body`, loaded next to `_gfm.scss` in `pages/document.scss` and `pages/editor.scss`.
- New color tokens in `_tokens.scss` for the panels, the six status colors and mentions: background, border and text. No fixed colors in `_cfm.scss`, so that Phase 11 only has to change the tokens.
- The type of a panel is available to screen readers through `aria-label`, not only through color and icon. The icons are in section 6.4.
- The first and last element in a panel, expand block or table cell has no outer margin.
- A table that is wider than the available space, or a long XML line, scrolls inside its own box, not the page (section 3.9).

### 6.2 Replaced Content
The editor sets the `innerHTML` of its preview (`refreshPreview` in `pages/editor.ts`), and `live.ts` replaces parts of an open page.

- **Open expand blocks stay open**: before the content is replaced, the open blocks are remembered by title and position among blocks with the same title. Afterwards they are opened again. This applies to the preview and to the `main` part of an open page.
- **Order of previews**: an answer that arrives after a newer request was sent is dropped.
- The shared code is in the new `frontend/src/rendered.ts`. Only `app.js` contains it, and gives it to `editor.js` through `window`, as with `akFetch`. So there is one cache of diagrams per page (section 7.3).

### 6.3 Jumps into Closed Blocks
A jump to a heading opens every closed expand block around it, and then scrolls to it. This applies to `::toc`, the sidebar, links in the text, and an address with an anchor, such as one from a search result.

### 6.4 Fonts and Icons
The rendered document uses the fonts and icons of Confluence. The rest of the app keeps its own.

| What | Source | License |
| --- | --- | --- |
| Atlassian Sans (text), Atlassian Mono (code) | Font files (`woff2`) that Atlassian publishes for its own products | SIL Open Font License 1.1, as written inside both font files |
| Icons for panels, expand blocks and links | SVG code in the npm package `@atlaskit/icon` 38.5.1 | Apache License 2.0 (`LICENSE` in the package) |

- **Copied, not installed**: only the needed files are copied into `frontend/fonts/` and `frontend/icons/`. No package is added, and the page never loads anything from Atlassian. The license texts are copied next to them.
- The font files are not changed, because the license has rules for changed versions and for the names.
- The Latin files have 70 KB (Sans) and 21 KB (Mono). The files for italics, extended Latin and other scripts are added too. With `unicode-range`, the browser loads only what a page needs.
- The build copies the fonts to `static/dist/fonts/`. The Content-Security-Policy already allows them (`default-src 'self'`).
- The icons are CSS masks, so the tokens color them.
- **Text sizes, line heights, spacing and colors** are taken from a real page with the developer tools of the browser, not guessed. The values become tokens in `_tokens.scss`.
- The license page of the Atlassian Design System is stricter than these two licenses, but it excepts parts that have their own open source license. The names and logos of Atlassian are trademarks and are not used.

---

## 7. Mermaid Diagrams (Phase 8.5)

### 7.1 Server
A fenced code block whose first info word is `mermaid` becomes a diagram. The only exception is the second info word `source`: ` ```mermaid source ` is a normal code block. Confluence draws only the macro of the Mermaid app and shows a code block with the language `mermaid` as code, so an import must be able to say which one it was.

```html
<div class="cfm-mermaid"><pre><code class="language-mermaid">...</code></pre></div>
```

The server does not check or draw the diagram. Without JavaScript, the source stays readable. As in every code block, script content in it causes no warning. Directives in it are restored to their source text (section 5.2).

### 7.2 Package and Bundle
`mermaid` 13.0.0 (npm, MIT) is pinned to this exact version in `frontend/package.json`. It brings about 35 `@mermaid-js/*` packages and their dependencies.

- **Own file**: a new `frontend/src/mermaid.ts` only exports the package. `esbuild` builds it with `--format=esm` into `static/dist/mermaid.js`. It needs its own `build:` and `dev:` script, because the other bundles have a different format.
- **Loaded only when needed**: `rendered.ts` calls `import()` when the page contains a diagram. The address must be in a variable, or `esbuild` puts the whole package into `app.js`.
- **No `<script>` tag**: `live.ts` compares the scripts of a page before and after a change, and would reload the page instead of updating it.
- **Size**: the ready-made bundle of the package has 2.7 MB, so the binary grows by about that much.
- **Caching**: files in `/static` are sent with `no-cache` and without an `ETag`, so the browser loads them again on every page. `serve_static` in `server/assets.rs` gets an `ETag` from the hash that `rust-embed` provides, and answers a matching `If-None-Match` with `304`.

### 7.3 Drawing
- **When**: after the page loads, after `live.ts` replaced the content, and for each preview.
- **Preview**: diagrams are drawn in the new content before it replaces the old one, so nothing flickers while the user types or an agent changes the draft.
- **Cache**: a drawing is kept by its source and its number among equal diagrams on the page. Equal diagrams need their own drawing, because the IDs inside an SVG must be unique. Drawings that the page no longer shows are removed from the cache.
- **IDs** start with `mermaid-`, so they cannot collide with headings (`h-`).
- **Size**: a diagram is at most as wide as the text. A larger one keeps its size and scrolls inside its own box. A Gantt chart is drawn for the width of the text (`gantt.useWidth`), because Mermaid would otherwise take the width of the window.
- **Hidden diagrams**: `render(id, text)` takes no element of the page, so a diagram in a closed expand block should be drawn correctly too. If step 10 shows that this is wrong, draw it when the block opens.

### 7.4 Errors
- An invalid diagram shows the message of Mermaid as text above its source. The other diagrams are still drawn.
- If `mermaid.js` cannot be loaded, every diagram shows its source and `The diagram could not be drawn.` The next change tries again.

### 7.5 Security
- `initialize({ startOnLoad: false, securityLevel: "strict" })`. A diagram cannot change this itself, because `securityLevel` is in the `secure` list of Mermaid.
- The Content-Security-Policy does not change. It allows `mermaid.js` (`script-src 'self'`) and the styles inside an SVG (`style-src 'unsafe-inline'`).
- The policy blocks scripts, fonts and requests to other servers. Images are allowed from everywhere, as in Markdown.

### 7.6 What Is Known About Version 13
Checked by reading the published package and its documentation, not by running it:
- The bundle contains no `eval`, `new Function`, web worker or CDN address, so it should work with the policy.
- HTML in labels needs a separate plugin, which is not installed.

---

## 8. Instructions for Agents

`INSTRUCTIONS` in `src/mcp/tools.rs` gets this text before the last paragraph:

````text
Documents are GitHub-Flavored Markdown. The Web UI also renders:
- Panels: :::info[Title] (blue), :::note (purple), :::success (green), :::warning (yellow), \
:::error (red). Collapsible: :::expand[Title]. Titles are optional. Close each with ::: on its own line.
- Badges: :status[DONE]{color=green} (grey, red, yellow, green, blue, purple) and :jira[KEY-123].
- Table of contents: ::toc or ::toc{maxLevel=3} on its own line.
- Images: ![alt](path "Caption"){width=600}, alone in the paragraph.
- Link shown as a card: :card[https://...]. Date: :date[2026-12-28]. Underline and color: <u>, <span style="color: red">.
- Diagrams: a code block with the language mermaid. With "mermaid source" it stays code.
- Tables with merged or shaded cells: raw HTML <table>. Other raw HTML is shown as text.
Keep confluence-xml blocks, :::synced, ::table{...}, {width=...} and :mention[@Name]{id=...} unchanged. Never invent an id.
````

The instructions stay below the 2,000 characters from the [Phase 7 spec](../phase-7/spec.md), section 2.5.

---

## 9. Implementation Order

Each step leaves the app working. Commit only when the user asks, not after each step.

**Phase 8**
1. **Separate parsing from output** without changing features: `CfmEvent` with `Markdown` and `RawHtml` in the new `markdown/cfm.rs`, `RenderContext` and `render_html_with` in `markdown/markdown.rs`, and the call in `server/links.rs`. The existing tests must pass; only the test that uses `render_html_with_links` changes its call.
2. **Add containers, status, Jira without a link, mentions, and TOC** (sections 2, 3.1 to 3.5, 3.7 and 5.2).
3. **Use the same parsing for search** (section 5.4). Do this together with step 2, so that the heading IDs never differ.
4. **Add the `confluence-xml` card, images and sizes** (sections 3.6, 3.8 and 3.9), then **cards, dates, columns and synced blocks** (sections 3.10 to 3.12).
5. **Add the styles, fonts and icons** (sections 6.1 and 6.4). Read the sizes and colors from a real page, together with the user.
6. **Add Jira links** (section 3.4): `engine.rs`, `server/links.rs`.
7. **Keep expand blocks open, and open them on jumps** (sections 6.2 and 6.3): new `frontend/src/rendered.ts`, and `app.ts`, `live.ts`, `pages/editor.ts`, `types.d.ts`.
8. **Add raw tables and the inline formatting tags** (sections 4 and 3.13): new `markdown/table.rs`, which checks the tags for both. This is the last rendering step on the server, because it is the only one that lets HTML from a document into the page.

**Phase 8.5**

9. **Mark `mermaid` blocks** (section 7.1), and add the `ETag` (section 7.2).
10. **Install `mermaid` 13.0.0 and build the bundle** (section 7.2). First check in the browser that a flowchart is drawn with the network off, without errors from the Content-Security-Policy, and in a closed expand block. If not, stop and ask the user.
11. **Draw the diagrams** in all three places, with cache and errors (sections 7.3 to 7.5).

**Both**

12. **Extend the instructions for agents** (section 8).
13. **Update documents**:
    - `README.md` and this file: the status. `README.md` has no row for Phase 8.5 yet.
    - Phase 1 spec: the renderer (section 7) and the module layout (section 2.1).
    - Phase 7 spec: the instructions (section 2.5).
    - `notes.md`, section 3.2: the rules for closing, nesting and escaping, invalid input, Markdown in table cells, and Mermaid.

---

## 10. Open Points for Phase 9

> **Answered in the [Phase 9 spec](../phase-9/spec.md)**, sections 3 and 6. In short: `success` is the name that an import writes for the macro `tip`. A title that a panel cannot store becomes a bold first line. An unknown macro inside a sentence is kept as the new inline directive `:confluence-xml[…]`. An element without a mapping is kept as XML and listed, and does not stop the import. Comment markers of unchanged blocks are kept. A new Mermaid diagram takes the IDs of the app from another linked page, or else becomes a code block. The storage of the six pages is still to be checked.

These do not affect the renderer, but the syntax must be able to answer them:

- **Storage format of real pages**: the comparison in section 1.4 used the editor format. Read the same pages with `body-format=storage` before writing the converter.
- **Panels**: the expected storage is below. Only the first row is confirmed, by a [bug report with a sample](https://github.com/pchuri/confluence-cli/issues/306). Check the others on a real page.

  | CFM | Expected storage |
  | --- | --- |
  | `note` | `ac:adf-extension` with `panel-type` `note`, and a copy of the text in `ac:adf-fallback` that must be ignored |
  | `info` | Macro `info` |
  | `success`, `tip` | Macro `tip`. Both have the same storage, so decide which name an import writes. |
  | `warning` | Macro `note` |
  | `error` | Macro `warning` |

- **Panel titles**: decide what happens to a title when the panel type cannot store one, for example putting it in bold in the first line.
- **Purple status**: check how the storage format writes it.
- **Link cards**: a Jira card on the site of the profile becomes `:jira[...]`, any other card `:card[...]`. Load the titles and statuses of Jira issues and Confluence pages with the credentials of the profile, keep them encrypted in the database, and pass them to the renderer.
- **Table of contents**: import `style=none` as `::toc`. Decide how to keep a TOC with another style, or without one.
- **Macros with parameters that CFM cannot express**, such as a panel with `icon=false`: import them as `confluence-xml` blocks, so that nothing is lost.
- **Unknown inline elements**: `confluence-xml` works only as a block. Decide how to keep an unknown macro inside a sentence. Inline files become links to their attachment.
- **Coverage**: map every element of the Confluence editor to CFM before writing the converter, not only those on the six pages. Decision lists, tabs and block-level macros become `confluence-xml`. An element without a mapping stops the import with a message, so that nothing disappears.
- **Calculated macros**, such as child pages or an included page: check whether the HTML that Confluence renders for them can be stored and shown instead of the card.
- **Tables inside a table cell**: the editor format wraps them in a migration macro. Check whether the storage format contains a plain nested table.
- **Sizes**: check the names of the width attributes in the storage format, and how the page width is stored.
- **Inline comments**: they are anchored to text in the page. Publishing without the anchors would detach the comments, so take them from the latest remote version or warn the user.
- **Captions** can contain links and formatting in Confluence, but only plain text in CFM. One of the captions on the pages ends in `(Link)`, so check this first.
- **Mermaid**: the app macro is imported as ` ```mermaid ` and a code block as ` ```mermaid source `, and each is published in its old form. The app macro contains IDs of the installed app, which must be copied from an existing page. Decide what a new diagram becomes on a site without the app.

---

## 11. Verification & Acceptance Criteria

Check these against a running server with a throwaway data directory. Following the project rules, unit tests are added only on request. Every rendering check applies to both Local Live View and the editor preview.

1. **Containers**
   - All six panels and the expand block render with and without a title, and directly after a paragraph, list and table without blank lines.
   - A panel in an expand block works with the same and with a different number of colons. Panels in a list item and in a quote stay inside them.
   - A panel can contain a list, a GFM table, a code block with a `:::` line in it, and a heading that appears in the table of contents.
   - A reference link in a panel works if its definition is outside.
2. **Inline macros**
   - Every status color renders, also in headings, table cells, bold text and links.
   - With a profile, a Jira badge opens `<site>/browse/<KEY>` in a new tab. Without a profile, or with an unknown one, it is a badge without a link.
   - Jira badges are also links in the draft of a new document and in old versions.
   - A mention shows the name but not the account ID, also in a raw table cell.
3. **Table of contents**
   - `::toc` lists the same entries as the sidebar, and each entry jumps to its heading. For a heading in a closed expand block, the block opens. The same works for an address with an anchor. Check this in Chrome and Firefox.
   - `::toc{maxLevel=2}` leaves out deeper headings, and the sidebar still shows them.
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
8. **Replaced content**
   - An open expand block stays open while the user types in the editor, and when an open page is updated after a change by an agent.
9. **Search**
   - A result for a heading with a status badge, and for a heading in a panel, opens the page at this heading.
   - The line numbers of a result are correct in a document with directives before it.
   - A data directory from Phase 7 is indexed again on the first start, and its embeddings return.
10. **Mermaid**
    - Flowchart, sequence, class, state, ER and Gantt diagrams are drawn with the network off. The console shows no error from the Content-Security-Policy.
    - Two equal diagrams on one page, and a diagram in a closed expand block, look right.
    - An invalid diagram shows its error and source, and the others are still drawn. While the user types text outside a diagram, it does not flicker.
    - A diagram with a `javascript:` link, a click callback or its own `securityLevel` runs no script.
    - A link to a heading below a diagram ends at this heading.
    - A page without a diagram does not load `mermaid.js`. A second visit gets `304` for it.
    - An open page with a diagram is updated without a reload.
11. **Agents**
    - A new MCP connection receives the extended instructions, which are shorter than 2,000 characters.
12. **Images**
   - An image with a title, alone in its paragraph, shows the caption below it. An image in a sentence shows none.
   - An image with `{width=278 align=left}` has this size and position, also in a raw table cell.
13. **Real pages**
   - Parts of each test page are rebuilt by hand in CFM and compared side by side with the page in Confluence. Together they contain every element from section 1.4. Content, structure, fonts, icons, colors, widths and alignment match, except for the differences in section 1.0.
   - The other elements from section 3 are compared with a Confluence page that has the same content.
   - The browser loads the fonts from this app only, checked in its network view.
   - This includes a header table without a header row, with a shaded first column, Jira badges and mentions, and a table that is wider than the text.
   - ` ```mermaid source ` shows code, and ` ```mermaid ` shows a diagram.
   - `<u>`, `<sub>` and colored text render in a normal paragraph. `<div>`, a `<u>` without an end, and comments are shown as text.
14. **Build**
   - `cargo test`, `cargo clippy`, `pnpm typecheck`, `pnpm test` and `pnpm build` pass.
