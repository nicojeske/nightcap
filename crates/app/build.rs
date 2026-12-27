//! The FFmpeg shared libraries are found next to the binary, in `lib/`; a development build also
//! looks where FFMPEG_DIR says they are, so `cargo test` and `cargo run` work.
//!
//! The window's frontend (`ui/`, built by `pnpm build`) is embedded into the binary. A development build
//! without it gets a page that says so; a release build refuses.

fn main() {
    frontend();
    tauri_build::build();
    rpath();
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
