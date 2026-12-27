fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // the loader refuses a layer with a symbol nobody defines: fail the build instead
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rustc-cdylib-link-arg=-Wl,--no-undefined");
    }
}
