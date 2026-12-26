# Project Rules

## Branching

- By default, continue on the branch the user is on. Create a new branch only when the user asks for one.
- **This repo uses colocated Jujutsu (`jj`) + Git.** Prefer `jj` commands over `git checkout -b` (which breaks `jj`'s detached-HEAD working copy):
  - After committing (`jj commit`), move the current branch's bookmark to the committed revision: `jj bookmark set <branch-name> -r @-`.
  - When asked for a new branch, start from `main` unless told otherwise: `jj new main`, then `jj bookmark create <branch-name> -r @`.
- If working in a plain Git clone without `.jj/`, create a requested branch with `git checkout -b <branch-name> main`.

## Plans and notes

- Create plans and specs in `example/plan/` (for example, `example/plan/phase-2/spec.md`).
- Design notes are in `example/plan/notes.md`.

## Testing

- Do not add unit tests unless the user asks for them.
