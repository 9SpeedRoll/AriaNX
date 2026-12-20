use std::{env, path::PathBuf};

fn main() {
    println!("cargo:rustc-check-cfg=cfg(switch)");
    if !env::var("TARGET").unwrap().contains("switch") {
        return;
    }
    println!("cargo:rustc-cfg=switch");
    println!("cargo:rerun-if-env-changed=DEVKITPRO");
    println!("cargo:rerun-if-env-changed=ARTEMIS_ARM_BIN");
    println!("cargo:rerun-if-changed=native/display.c");
    let sdk = PathBuf::from(env::var_os("DEVKITPRO").expect("Switch requires DEVKITPRO"));
    let default = sdk.join("devkitA64/bin");
    let bin = env::var_os("ARTEMIS_ARM_BIN")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| default.clone());
    let tool = |name: &str| {
        let path = bin.join(format!("aarch64-none-elf-{name}"));
        let exe = path.with_extension("exe");
        if exe.exists() {
            exe
        } else {
            path
        }
    };
    let mut build = cc::Build::new();
    build
        .target("aarch64-unknown-none")
        .compiler(tool("gcc"))
        .archiver(tool("ar"))
        .flag("-isystem")
        .flag(sdk.join("libnx/include").as_os_str())
        .flag("-isystem")
        .flag(sdk.join("devkitA64/aarch64-none-elf/include").as_os_str())
        .define("__SWITCH__", None)
        .flag("-march=armv8-a+crc+crypto")
        .flag("-mtune=cortex-a57")
        .flag("-fPIE");
    if bin == default {
        build.flag("-mtp=soft");
    }
    build.file("native/display.c").compile("artemis_display_nx");
}
