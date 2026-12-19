#[cfg(not(feature = "ffmpeg"))]
fn main() {}

#[cfg(feature = "ffmpeg")]
fn main() {
    use std::{env, path::PathBuf};

    // The Horizon packaging toolchain compiles the shim with devkitA64 and
    // links the Switch archives once, alongside the rest of the native code.
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("horizon") {
        return;
    }

    for key in ["FFMPEG_INCLUDE_DIR", "FFMPEG_LIB_DIR"] {
        println!("cargo:rerun-if-env-changed={key}");
    }
    println!("cargo:rerun-if-changed=native/decoder.c");
    let mut build = cc::Build::new();
    if let Some(include) = env::var_os("FFMPEG_INCLUDE_DIR").map(PathBuf::from) {
        build.include(&include);
        for subdir in ["libavcodec", "libavutil"] {
            println!("cargo:rerun-if-changed={}", include.join(subdir).display());
        }
    }
    build
        .file("native/decoder.c")
        .compile("artemis_decoder_abi");
    if let Some(lib) = env::var_os("FFMPEG_LIB_DIR").map(PathBuf::from) {
        println!("cargo:rustc-link-search=native={}", lib.display());
    }
    println!("cargo:rustc-link-lib=avcodec");
    println!("cargo:rustc-link-lib=avutil");
}
