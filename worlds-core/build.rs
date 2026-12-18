use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=include/worlds_core.h");
    if env::var_os("CARGO_FEATURE_C_ABI").is_some() {
        let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("manifest dir"));
        let out_dir = PathBuf::from(env::var("OUT_DIR").expect("out dir"));
        let src = manifest_dir.join("include").join("worlds_core.h");
        let dst = out_dir.join("worlds_core.h");
        fs::copy(&src, &dst).expect("copy worlds_core.h to OUT_DIR");
    }
}
