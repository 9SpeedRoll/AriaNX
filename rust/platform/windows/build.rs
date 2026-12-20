fn main() {
    #[cfg(feature = "ffmpeg")]
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        println!("cargo:rerun-if-env-changed=FFMPEG_INCLUDE_DIR");
        println!("cargo:rerun-if-changed=native/frame.c");
        let mut build = cc::Build::new();
        if let Some(include) = std::env::var_os("FFMPEG_INCLUDE_DIR") {
            build.include(include);
        }
        build
            .file("native/frame.c")
            .compile("artemis_windows_frame");
    }
}
