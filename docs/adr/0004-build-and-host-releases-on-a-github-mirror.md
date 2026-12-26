# Build and host releases on a GitHub mirror, though the code lives on Forgejo

Nightcap's code, issues and push CI (Woodpecker) live on git.nicojeske.de. Its releases, though, are built by GitHub Actions on a public push mirror (`github.com/nicojeske/nightcap`, with issues, PRs and wiki off), and published as GitHub releases. The updater feeds (`latest.json` and the beta channel's `beta.json`) are published there too. We chose this because SteamReplay already ships this way: `release.yml` with tauri-action, a native Windows runner for the NSIS installer, minisign-signed update artifacts and the draft-then-publish routine. Nightcap reuses all of it instead of building a Windows release on Linux-only Woodpecker.

## Considered Options

- **Forgejo releases built by Woodpecker**: one forge, but the NSIS installer and the Windows FFmpeg build would have to be cross-built on Linux, and the updater feed would need a fixed URL that Forgejo's release links don't give.
- **Releases built locally by the owner** (the Windows part in the VM): no CI work, but manual for every release.

## Consequences

- Every installed copy has the GitHub feed URL built in. Moving the releases elsewhere needs a bridge release that points the updater at the new feed, and copies that skip it stay behind.
- `v*` tags must reach GitHub through the mirror before a release builds. A `vX.Y.Z` tag makes a draft the owner publishes after e2e. A `vX.Y.Z-beta.N` tag publishes a prerelease at once and updates only `beta.json`.
