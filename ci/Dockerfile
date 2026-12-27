# Nightcap's CI image: Rust (Linux + the x86_64-pc-windows-gnu cross target), mingw-w64,
# the pinned FFmpeg build for both targets (ci/ffmpeg.pins), clang (bindgen) and the PipeWire
# headers, WebKitGTK (Tauri), Node + pnpm (the window's frontend, ui/), libpulse, FFmpeg (libx264 + AAC,
# for the e2e offline tests) and uv. The Vulkan layer
# and the EGL/CUDA import need nothing more: the layer links only libc, the rest is loaded at runtime.
# The 32-bit layer needs the i686 target and the 32-bit glibc and gcc libraries (multilib).
# Arch Linux, so libraries match the dev machine (CachyOS).
# Build and push by hand when it changes, then bump the tag in .woodpecker/ci.yaml:
#   tar -c ci/Dockerfile ci/ffmpeg.pins scripts/fetch-ffmpeg |
#     docker build -f ci/Dockerfile -t git.nicojeske.de/nicojeske/nightcap-ci:<yyyy.mm.dd> -
#   docker push git.nicojeske.de/nicojeske/nightcap-ci:<yyyy.mm.dd>
# and pin the pushed digest (`<tag>@sha256:...`) at the `&image` anchor.
FROM archlinux:base-devel

RUN printf '[multilib]\nInclude = /etc/pacman.d/mirrorlist\n' >>/etc/pacman.conf \
    && pacman -Syu --noconfirm --needed \
        lib32-glibc lib32-gcc-libs \
        rustup \
        git \
        pkgconf \
        libpulse \
        libpipewire \
        clang \
        unzip \
        mingw-w64-gcc \
        webkit2gtk-4.1 \
        nodejs npm \
        ffmpeg \
        uv python \
    && pacman -Scc --noconfirm

# The version ui/package.json names.
RUN npm install -g pnpm@12.11.2

# The toolchain lives in the image; pipelines point CARGO_HOME at the shared workspace
# volume so the crate cache survives between steps.
ENV RUSTUP_HOME=/usr/local/rustup
RUN rustup toolchain install 1.100.1 --profile minimal --component rustfmt,clippy \
        --target x86_64-pc-windows-gnu --target i686-unknown-linux-gnu \
    && rustup default 1.100.1

# The FFmpeg Nightcap links against, unpacked for both targets. FFMPEG_DIR is the Linux one; the
# pipeline's Windows step points it at /opt/ffmpeg/win64.
COPY ci/ffmpeg.pins /opt/ffmpeg/ffmpeg.pins
COPY scripts/fetch-ffmpeg /usr/local/bin/fetch-ffmpeg
RUN NC_FFMPEG_PINS=/opt/ffmpeg/ffmpeg.pins fetch-ffmpeg /opt/ffmpeg linux64 win64
ENV FFMPEG_DIR=/opt/ffmpeg/linux64

# uv uses the image's Python, never a downloaded one.
ENV UV_PYTHON_DOWNLOADS=never
