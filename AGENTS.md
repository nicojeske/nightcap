# Nightcap

Replaces Steam's background recording (Steam Game Recording) for our user group. It records in the background and saves clips that are ready for our Fireshare library: enriched with context, with normalized audio, and so on.

Related projects:

- **Fireshare** (`~/projects/fireshare`, GitHub `nicojeske/fireshare`): the clip library, clip Enrichment and Clip Context. Library and Enrichment terms are Fireshare's (its `GLOSSARY.md`).
- **SteamReplay** (`~/projects/steamreplay`, GitHub `nicojeske/steamreplay`): finds the good moments in Steam's existing background recordings and exports them as clips.
- **fireshare-highlights** (`~/projects/fireshare-highlights`): builds Highlight Compilations from the clips in Fireshare.

## Status: MVP built

The recorder for Windows and Linux (Rust + Tauri, `crates/`, `ui/`) is built; `e2e/README.md` says how it is validated and `docs/manual-checks.md` what the owner checks by hand. `docs/format.md` is the on-disk format readers rely on.

## Format contract

[`docs/format.md`](docs/format.md) is the contract for what Nightcap writes and SteamReplay reads. Change it in the same commit as the writer or the e2e checks, and bump the format version when it says to.

## Agent skills

### Asking the user

When a skill needs an answer from the user (grilling sessions, `/grill-me`, `/grill-with-docs`, `/triage`, `/to-spec`, and the mattpocock skills generally), ask with the `AskUserQuestion` tool, not in plain text. Lead with the recommended option, marked "(Recommended)". Fall back to plain text only for open-ended answers. See `docs/agents/grilling.md`.

### Issue tracker

Issues live in Forgejo at git.nicojeske.de (`nicojeske/nightcap`, public), accessed with the `fj` CLI and the helpers in `scripts/`. Pass `-C ~/projects/steamrecording` when running `fj` outside this clone. See `docs/agents/issue-tracker.md`.

### Triage labels

Default five-label vocabulary (`needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`). See `docs/agents/triage-labels.md`.

### Domain docs

Single-context: `GLOSSARY.md` + `docs/adr/` at the repo root, created lazily; library and Enrichment terms are Fireshare's (its `GLOSSARY.md`). See `docs/agents/domain.md`.
