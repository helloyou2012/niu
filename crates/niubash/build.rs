// Minimal build script for the vendored niubash library. The upstream build.rs
// (icon/version resources, readline-ABI link args) only applies to the `niu`
// executable, which this workspace does not build.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-env=NIU_RUBASH_REV=4baeefabb85c");
}
