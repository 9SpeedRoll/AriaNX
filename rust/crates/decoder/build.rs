#[cfg(not(feature = "ffmpeg"))]
fn main() {}

#[cfg(feature = "ffmpeg")]
fn main() {
    use std::{env, path::PathBuf};

    for key in ["FFMPEG_INCLUDE_DIR", "FFMPEG_LIB_DIR"] {
        println!("cargo:rerun-if-env-changed={key}");
    }
    println!("cargo:rerun-if-changed=native/decoder.c");
    let switch = env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("horizon")
        && env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("aarch64");
    let root =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("../../../lib/switch");
    let mut build = cc::Build::new();
    if switch {
        build.define("ARTEMIS_NVTEGRA", None);
    }
    if let Some(include) = env::var_os("FFMPEG_INCLUDE_DIR")
        .map(PathBuf::from)
        .or_else(|| switch.then(|| root.join("include")))
    {
        build.include(&include);
        for subdir in ["libavcodec", "libavutil"] {
            println!("cargo:rerun-if-changed={}", include.join(subdir).display());
        }
    }
    build
        .file("native/decoder.c")
        .compile("artemis_decoder_abi");
    if let Some(lib) = env::var_os("FFMPEG_LIB_DIR")
        .map(PathBuf::from)
        .or_else(|| switch.then_some(root))
    {
        println!("cargo:rustc-link-search=native={}", lib.display());
    }
    if switch {
        for name in ["avcodec", "swresample", "avutil", "dav1d", "z"] {
            println!("cargo:rustc-link-lib=static={name}");
        }
    } else {
        println!("cargo:rustc-link-lib=avcodec");
        println!("cargo:rustc-link-lib=avutil");
    }
}
