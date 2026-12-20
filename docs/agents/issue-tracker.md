# Issue tracker: Forgejo

Issues for this repo live as Forgejo issues on `git.nicojeske.de`, repo `nicojeske/nightcap` (git remote `origin`). Use the `fj` CLI (forgejo-cli). It infers the repo from the git remote, so run it inside this clone; from anywhere else pass `-C ~/projects/steamrecording`, or `fj` silently targets that directory's tracker. Your username is `nicojeske` (`fj whoami` fails: the token lacks the `read:user` scope).

## Conventions

- **Create an issue**: `fj issue create "<title>" --no-template --body-file <file>` (write multi-line bodies to a temp file first; omitting the body opens an editor, so always pass `--body` or `--body-file`). It prints `created issue #N` on stderr, so capture with `2>&1`. Wayfinder tickets use `scripts/new-ticket` instead.
- **Read an issue**: `scripts/issue-body get <n> <file>` (raw body) and `scripts/issue-comments <n> [--last N]` (raw comments). `fj issue view` quotes every line with `> `.
- **List issues**: `fj issue search [query] [--state open|closed|all] [--labels a,b] [--all]`.
- **Edit an issue body**: `scripts/issue-body get <n> <file>`, edit `<file>`, then `scripts/issue-body put <n> <file>`. `put` shows the diff and refuses if someone changed the issue since `get`.
- **Comment on an issue**: `fj issue comment <number> "<body>"` (or `--body-file`).
- **Apply / remove labels**: `fj issue edit <number> labels --add "<label>"` / `--rm "<label>"`.
- **Create a label**: `fj repo labels create "<name>" <hex-color> -d "<description>"`; list with `fj repo labels nicojeske/nightcap view`.
- **Close**: `fj issue close <number> --with-msg "<comment>"`.
- **Sub-issue / parent**: Forgejo has no sub-issues; put `Part of #<parent>` at the top of the child body.
- **Blocking**: `fj issue depend add <issue> <blocker>` (native dependencies; `fj issue depend list <issue>`).

Features `fj` lacks can use the REST API (`https://git.nicojeske.de/api/v1/repos/nicojeske/nightcap/...`): the repo is public, but the scripts send fj's token on reads anyway (from `~/.local/share/forgejo-cli/keys.json`) so they survive a switch to private; writes go through `fj`.

## Pull requests as a triage surface

**PRs as a request surface: no.** _(Set to `yes` if this repo treats external PRs as feature requests; `/triage` reads this flag.)_

When `yes`, PRs run through the same labels and states as issues using `fj pr` (`view`, `comment`, `close`, ...).

## When a skill says "publish to the issue tracker"

Create a Forgejo issue.

## When a skill says "fetch the relevant ticket"

Read it as in **Read an issue** above.

## Wayfinding operations

Used by `/wayfinder`. The **map** is a single issue with **child** issues as tickets.

- **Map**: a single issue labelled `wayfinder:map`, holding the Notes / Decisions-so-far / Fog body.
- **Load the map and frontier**: `scripts/frontier --map` prints the map's raw body, then its open tickets in map order (type, assignee, open blockers), names the frontier, and warns when map checkboxes and ticket states disagree. Without `--map` it prints just the frontier.
- **Child ticket**: an issue with `Part of #<map>` and a `Blocked by: #<n>, #<n>` (or `none`) line at the top of its body, listed in the map's task list, labelled `wayfinder:<type>` (`research`/`prototype`/`grilling`/`task`), with blocking as native dependencies. A ticket is unblocked when every blocker is closed.
- **Create a ticket**: write only its `## Question` section to a file, then `n=$(scripts/new-ticket <type> "<title>" <file> [--blocked-by N,N] [--blocks N,N])`. It adds the header lines, creates, labels, wires dependencies both ways (updating each blocked ticket's `Blocked by:` line) and lists the ticket on the map above the first ticket it blocks; stdout is only the new number. `--dry-run` checks and writes nothing.
- **Claim**: `fj issue assign <n> nicojeske`, the session's first write.
- **Resolve**: commit and push any `GLOSSARY.md` / `docs/adr/` changes, then `scripts/resolve <n> <resolution-file> "<gist>"`. It refuses before writing anything if those changes aren't pushed or the gist doesn't fit, then posts the resolution, closes the ticket and runs `scripts/map-decide` (ticks the map's checkbox, appends the Decisions-so-far line). The gist is one sentence of at most 220 characters, enough to judge relevance. The map loads in full every session, so the detail stays in the resolution comment. Then:
  - **Hand inputs forward**: on each open ticket this decision feeds, comment `Input from [<closed ticket title>](<url>) (closed): <what that ticket needs from it>`. A ticket then carries its own inputs, and the session that takes it needn't open closed tickets.
- **Throwaway branches**: research, spike and prototype tickets keep their files on a `research/<name>`, `spike/<name>` or `prototype/<name>` branch of this repo, pushed but never merged (no PR); the ticket links the branch.
