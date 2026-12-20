# Nightcap's CI image: Rust (Linux + the x86_64-pc-windows-gnu cross target), mingw-w64,
# libpulse, FFmpeg (libx264 + AAC, for the e2e offline tests) and uv.
# Arch Linux, so libraries match the dev machine (CachyOS).
# Build and push by hand when it changes, then bump the tag in .woodpecker/ci.yaml:
#   docker build -t git.nicojeske.de/nicojeske/nightcap-ci:<yyyy.mm.dd> ci
#   docker push git.nicojeske.de/nicojeske/nightcap-ci:<yyyy.mm.dd>
# and pin the pushed digest (`<tag>@sha256:...`) at the `&image` anchor.
# Not here yet, added when the app joins the workspace: WebKitGTK, Node + pnpm (Tauri),
# the i686 target (32-bit Vulkan layer), the pinned FFmpeg dev libraries for both targets.
FROM archlinux:base-devel

RUN pacman -Syu --noconfirm --needed \
        rustup \
        git \
        pkgconf \
        libpulse \
        mingw-w64-gcc \
        ffmpeg \
        uv python \
    && pacman -Scc --noconfirm

# The toolchain lives in the image; pipelines point CARGO_HOME at the shared workspace
# volume so the crate cache survives between steps.
ENV RUSTUP_HOME=/usr/local/rustup
RUN rustup toolchain install 1.100.1 --profile minimal --component rustfmt,clippy \
        --target x86_64-pc-windows-gnu \
    && rustup default 1.100.1

# uv uses the image's Python, never a downloaded one.
ENV UV_PYTHON_DOWNLOADS=never
