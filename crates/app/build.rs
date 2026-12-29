//! The FFmpeg shared libraries are found next to the binary, in `lib/`; a development build also
//! looks where FFMPEG_DIR says they are, so `cargo test` and `cargo run` work.
//!
//! The window's frontend (`ui/`, built by `pnpm build`) is embedded into the binary. A development build
//! without it gets a page that says so; a release build refuses.
//!
//! RNNoise is compiled from the sources in `rnnoise/`; its `fetch.sh` made that folder.

fn main() {
    frontend();
    tauri_build::build();
    rpath();
    rnnoise();
}

/// RNNoise, the noise removal of the mic cleaning (`src/mic_cleaner.rs`), from the sources in `rnnoise/`, with
/// whatever C compiler cargo's target uses: gcc, mingw or MSVC.
/// The units and defines here are `rnnoise/fetch.sh`'s list too, which picks the files to keep: change both.
fn rnnoise() {
    println!("cargo:rerun-if-changed=rnnoise");
    let windows = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    let src = "rnnoise/src";
    let new = || {
        let mut build = cc::Build::new();
        build.include("rnnoise/include").include(src).warnings(false);
        // optimised in a debug build too: unoptimised it is near to real time
        build.opt_level(3);
        // as upstream's configure sets it: without it RNNoise wants, and computes with, other weights
        build.define("DISABLE_DEBUG_FLOAT", None).define("RNNOISE_BUILD", None);
        // the weights come from rnnoise/weights.bin, and SSE4.1 or AVX2 code is picked at run time
        build.define("USE_WEIGHTS_FILE", None).define("RNN_ENABLE_X86_RTCD", None).define("CPU_INFO_BY_ASM", None);
        // cl.exe has SSE2 on x64 but doesn't say so: without this RNNoise takes its scalar path
        if build.get_compiler().is_like_msvc() {
            build.define("OPUS_X86_MAY_HAVE_SSE", None).define("OPUS_X86_MAY_HAVE_SSE2", None);
        }
        build
    };
    let mut scalar = new();
    let msvc = scalar.get_compiler().is_like_msvc();
    for unit in [
        "denoise",
        "rnn",
        "pitch",
        "kiss_fft",
        "celt_lpc",
        "nnet",
        "nnet_default",
        "parse_lpcnet_weights",
        "rnnoise_tables",
        "rnnoise_init",
        "x86/x86_dnn_map",
        "x86/x86cpu",
    ] {
        scalar.file(format!("{src}/{unit}.c"));
    }
    let mut sse = new();
    sse.file(format!("{src}/x86/nnet_sse4_1.c"));
    let mut avx = new();
    avx.file(format!("{src}/x86/nnet_avx2.c"));
    if msvc {
        sse.define("OPUS_X86_MAY_HAVE_SSE4_1", None);
        avx.flag("/arch:AVX2");
    } else {
        sse.flag("-msse4.1");
        avx.flag("-mavx").flag("-mfma").flag("-mavx2");
        // mingw's GCC doesn't align the stack for the AVX registers it spills there (GCC bug 54412)
        if windows {
            avx.flag("-Wa,-muse-unaligned-vector-move");
        }
    }
    // first the library that refers to the other two: GNU ld wants it before them
    scalar.compile("rnnoise");
    sse.compile("rnnoise_sse41");
    avx.compile("rnnoise_avx2");
}

fn frontend() {
    let dist = std::path::Path::new("../../ui/dist");
    println!("cargo:rerun-if-changed=../../ui/dist");
    if dist.join("index.html").exists() {
        return;
    }
    assert!(
        std::env::var("PROFILE").as_deref() == Ok("debug"),
        "the window's frontend isn't built: run `pnpm install && pnpm build` in ui/"
    );
    std::fs::create_dir_all(dist).expect("creating ui/dist");
    std::fs::write(dist.join("index.html"), "The frontend isn't built: run `pnpm build` in ui/.\n")
        .expect("writing ui/dist/index.html");
}

fn rpath() {
    println!("cargo:rerun-if-env-changed=FFMPEG_DIR");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        return;
    }
    // DT_RPATH (not RUNPATH) also covers what the FFmpeg libraries load of each other
    println!("cargo:rustc-link-arg=-Wl,--disable-new-dtags");
    println!("cargo:rustc-link-arg=-Wl,-rpath,$ORIGIN/lib");
    if std::env::var("PROFILE").as_deref() == Ok("debug")
        && let Ok(dir) = std::env::var("FFMPEG_DIR")
    {
        println!("cargo:rustc-link-arg=-Wl,-rpath,{dir}/lib");
    }
}
