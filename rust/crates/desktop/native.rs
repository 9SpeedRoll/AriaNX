#[cfg(not(feature = "native"))]
fn main() {}

#[cfg(feature = "native")]
fn main() {
    println!("cargo:rerun-if-env-changed=ARTEMIS_EXTERNAL_DESKTOP_SHIM");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android")
        && std::env::var("ARTEMIS_EXTERNAL_DESKTOP_SHIM").as_deref() == Ok("1")
    {
        // Android's CMake target owns the lifecycle/back bridge, shim and SDL.
        return;
    }
    println!("cargo:rerun-if-changed=native/desktop.c");
    println!("cargo:rerun-if-env-changed=SDL3_INCLUDE_DIR");
    println!("cargo:rerun-if-env-changed=SDL3_LIB_DIR");
    let mut build = cc::Build::new();
    if let Some(dir) = std::env::var_os("SDL3_INCLUDE_DIR") {
        build.include(dir);
    }
    if matches!(
        std::env::var("CARGO_CFG_TARGET_OS").as_deref(),
        Ok("windows" | "linux")
    ) {
        build.define("ARTEMIS_EVENT_INPUT", None);
    }
    build.file("native/desktop.c").compile("artemis_desktop");
    if let Ok(dir) = std::env::var("SDL3_LIB_DIR") {
        println!("cargo:rustc-link-search=native={dir}");
    }
    println!("cargo:rustc-link-lib=SDL3");
}
