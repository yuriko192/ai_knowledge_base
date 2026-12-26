# Project Rules

## Branching

- Create a new branch off `main` at the start of every session, before making any edits. Never work directly on `main`.
- Use a short, descriptive branch name (for example, `session/<topic>` or `<type>/<topic>`).
- **This repo uses colocated Jujutsu (`jj`) + Git.** Prefer `jj` commands over `git checkout -b` (which breaks `jj`'s detached-HEAD working copy):
  1. Start from `main`: `jj new main`
  2. Name the session branch with a bookmark: `jj bookmark create <branch-name> -r @`
  3. After committing changes (`jj commit`), update the bookmark to point to the committed revision if needed (for example, `jj bookmark set <branch-name> -r @-`).
- If working in a plain Git clone without `.jj/`, run `git checkout -b <branch-name> main`.
