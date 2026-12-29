#!/usr/bin/env bash
# RNNoise's sources and model, at the pinned versions, as they are in this folder. The build downloads
# nothing: run this only to move to another version, and change the pins here and the checksum below.
# Linux only (upstream's dump tool writes in text mode). Needs git, curl, tar, python3 and gcc.
#   crates/app/rnnoise/fetch.sh
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
commit=70f1d256acd4b34a572f999a05c87bf00b67730d
model=0a8755f8e2d834eff6a54714ecc7d75f9932e845df35f8b59bc52a7cfe6e8b37
weights=1ad07b428be34c74d9678d05b3c387b73ccf0e6203a1a5f9ce58689b30b303c8
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
src=$work/rnnoise
git init -q "$src"
git -C "$src" fetch -q --depth 1 https://github.com/xiph/rnnoise "$commit"
git -C "$src" checkout -q FETCH_HEAD
curl -sSfL --retry 3 -o "$work/model.tar.gz" "https://media.xiph.org/rnnoise/models/rnnoise_data-$model.tar.gz"
echo "$model  $work/model.tar.gz" | sha256sum -c -
tar -xzf "$work/model.tar.gz" -C "$src" --no-same-owner src/rnnoise_data.c src/rnnoise_data.h
# What is left of rnnoise_data.c with USE_WEIGHTS_FILE: init_rnnoise(), a few lines instead of 78 MB.
python3 -I - "$src" <<'P'
import sys
out, skip = [], False
for line in open(sys.argv[1] + "/src/rnnoise_data.c"):
    if line.startswith("#ifndef USE_WEIGHTS_FILE"):
        skip = True
    if not skip:
        out.append(line)
    if line.startswith("#endif /* USE_WEIGHTS_FILE */"):
        skip = False
open(sys.argv[1] + "/src/rnnoise_init.c", "w", newline="\n").writelines(out)
P
# The weights as one file. DISABLE_DEBUG_FLOAT as upstream's configure sets it: without it the file also holds
# the float weights (14.8 MB), and RNNoise then computes with those instead of the int8 ones.
gcc -O1 -w -DDISABLE_DEBUG_FLOAT -DDUMP_BINARY_WEIGHTS -I"$src/include" -I"$src/src" \
  "$src/src/write_weights.c" -o "$work/dump" -lm
(cd "$work" && ./dump)
echo "$weights  $work/weights_blob.bin" | sha256sum -c -

# The files build.rs compiles and what they include. The units and defines here are build.rs's list too
# (`rnnoise()`): change both.
rm -rf "$here/src" "$here/include"
mkdir -p "$here/include"
cp "$src/include/rnnoise.h" "$here/include/"
cp "$src/COPYING" "$here/COPYING"
cp "$work/weights_blob.bin" "$here/weights.bin"
units=(denoise rnn pitch kiss_fft celt_lpc nnet nnet_default parse_lpcnet_weights rnnoise_tables rnnoise_init
  x86/x86_dnn_map x86/x86cpu x86/nnet_sse4_1 x86/nnet_avx2)
flags=(-DDISABLE_DEBUG_FLOAT -DRNNOISE_BUILD -DUSE_WEIGHTS_FILE -DRNN_ENABLE_X86_RTCD -DCPU_INFO_BY_ASM
  -I"$src/include" -I"$src/src" -msse4.1 -mavx -mavx2 -mfma)
for unit in "${units[@]}"; do
  gcc "${flags[@]}" -MM "$src/src/$unit.c"
done | tr ' \\' '\n\n' | grep -F "$src/src/" | sort -u | while read -r file; do
  file=$(realpath --relative-to="$src" "$file")
  install -D -m 644 "$src/$file" "$here/$file"
done
du -sb "$here/src" "$here/weights.bin"
