#!/usr/bin/env bash
# The synthetic speech of the mic cleaning's tests: espeak-ng 1.52 (GPL-3.0-or-later), as 24 kHz mono 16-bit
# WAV, one file a voice. Debian trixie's espeak-ng and ffmpeg in a container make them; needs Docker.
#   crates/app/tests/speech/generate.sh
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
docker run --rm -v "$here:/out" -e OWNER="$(id -u):$(id -g)" debian:trixie-slim bash -euc '
  apt-get update -q >/dev/null && apt-get install -y -q --no-install-recommends espeak-ng ffmpeg >/dev/null
  say() {
    espeak-ng -v "$1" -w "/tmp/$2.wav" "$3"
    ffmpeg -v error -y -i "/tmp/$2.wav" -ar 24000 -ac 1 -c:a pcm_s16le -map_metadata -1 -fflags +bitexact "/out/$2.wav"
    chown "$OWNER" "/out/$2.wav"
  }
  say en-us en "Watch out, behind you! That was close, nice shot. Let us go to the next one."
  say de de "Pass auf, hinter dir! Das war knapp, guter Schuss. Los, weiter zum nächsten."
  say en-gb+f3 gb "The quick brown fox jumps over the lazy dog, and nobody saw it coming."
'
