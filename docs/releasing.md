# Releasing

GitHub Actions builds releases on the public mirror, `github.com/nicojeske/nightcap` (ADR 0004). Forgejo pushes `main` and the tags there, with a deploy key and the branch filter `main`; Forgejo's own Actions unit stays off, or it would run the release workflow too. `scripts/check-release-setup` checks the whole setup.

## A release

1. Wait for CI to be green on `main`.
2. `scripts/tag-release 0.3.0`: sets the version in `crates/app/Cargo.toml`, commits and tags `v0.3.0`.
3. `git push origin main v0.3.0`.
4. Wait for the `release` workflow on GitHub (`gh run watch --repo nicojeske/nightcap`). It leaves a **draft** release with the installer, the AppImage, their `.sig` files and `latest.json`.
5. Check the draft's build:
   - Windows: `gh release download v0.3.0 --repo nicojeske/nightcap --pattern '*-setup.exe' --dir /tmp/nc`, then `e2e/run windows --installer /tmp/nc/Nightcap_0.3.0_x64-setup.exe` at the tagged commit. This installs the draft's build and then puts an e2e binary over its `nightcap.exe`: release builds have no encoder that runs in the VM.
   - Linux: download the `*.AppImage` the same way, `chmod +x` it, then `e2e/run linux --appimage /tmp/nc/Nightcap_0.3.0_amd64.AppImage`.
6. **Publish** the draft on GitHub. Installed copies only see published releases; publishing also updates `beta.json`.

## A beta

The same with `scripts/tag-release 0.3.0-beta.1`. It is published as a prerelease as soon as both builds are done, and only `beta.json` changes.

## Update feeds

| Feed | URL | Holds |
| --- | --- | --- |
| Releases | `https://github.com/nicojeske/nightcap/releases/latest/download/latest.json` | the newest published release |
| Beta updates | `https://github.com/nicojeske/nightcap/releases/download/feeds/beta.json` | the newer of the newest beta and release |

The `feeds` release is a prerelease that only carries `beta.json`. Don't delete it or its tag. Its tag must come from Forgejo (`git tag feeds main && git push origin feeds`, once, before the first release): the mirror deletes tags and branches that exist only on GitHub. To withdraw a bad beta, delete its release and upload an older `latest.json` to `feeds` as `beta.json`.

`beta.json` is made by the `feeds` workflow when the first release or beta is published: after publishing it, check that the workflow ran and the Beta URL answers. A copy with Beta updates on that finds no `beta.json` checks `latest.json` instead.

Installed copies check their feed at each start and on "Check now", and install only on a click. To try one against a feed of your own, start Nightcap with `NIGHTCAP_UPDATE_FEEDS` set to the URL of a folder that serves `latest.json` and `beta.json`; what it downloads must still be signed with the key below and be newer than what runs. A release build takes only `https` there.

## Signing key

Updates are signed with the Tauri updater key: the repository secrets `TAURI_SIGNING_PRIVATE_KEY` and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`, the public key in `crates/app/tauri.conf.json`. **Keep a backup of the private key and its password.** If they are lost, installed copies can never be updated again; everyone would have to reinstall by hand. This is not Windows code signing: the installer is unsigned, so SmartScreen warns on first run.

## Building the packages here

`scripts/bundle linux` and `scripts/bundle windows` build the AppImage and the installer as a release does, without signatures. The Windows one is cross-built and needs `makensis` (without it, Docker: `scripts/fetch-nsis`).

## FFmpeg

Both packages ship the pinned GPL build of FFmpeg named in `ci/ffmpeg.pins` (BtbN/FFmpeg-Builds), with its licence.
