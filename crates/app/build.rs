//! The FFmpeg shared libraries are found next to the binary, in `lib/`; a development build also
//! looks where FFMPEG_DIR says they are, so `cargo test` and `cargo run` work.

fn main() {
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
