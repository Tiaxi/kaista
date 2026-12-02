//! Compiles res/kaista.rc (icon, manifest, settings dialog) into the exe with MinGW's windres.

use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=res");
    println!("cargo:rerun-if-env-changed=WINDRES");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let windres = env::var("WINDRES").unwrap_or_else(|_| "x86_64-w64-mingw32-windres".into());
    let out = PathBuf::from(env::var("OUT_DIR").unwrap()).join("resources.o");
    let status = Command::new(&windres)
        .args(["-O", "coff", "-I", "res", "-i", "res/kaista.rc", "-o"])
        .arg(&out)
        .status()
        .unwrap_or_else(|e| panic!("can't run {windres} (set WINDRES to override): {e}"));
    assert!(status.success(), "{windres} failed");
    println!("cargo:rustc-link-arg-bins={}", out.display());
}
