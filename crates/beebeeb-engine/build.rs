//! Hands the build's optimisation level to the crate (`BEEBEEB_OPT_LEVEL`), so a test can tell an optimised run from a
//! plain debug one whatever `debug-assertions` says (mac-270: `--release` with debug assertions on skipped the budget).
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if let Ok(level) = std::env::var("OPT_LEVEL") {
        println!("cargo:rustc-env=BEEBEEB_OPT_LEVEL={level}");
    }
}
