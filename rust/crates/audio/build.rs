fn main() {
    println!("cargo:rustc-check-cfg=cfg(switch)");
    let target = std::env::var("TARGET").unwrap();
    if target.contains("switch") || (target.starts_with("aarch64") && target.contains("horizon")) {
        println!("cargo:rustc-cfg=switch");
        #[cfg(feature = "audren")]
        {
            use std::path::PathBuf;
            println!("cargo:rerun-if-env-changed=DEVKITPRO");
            println!("cargo:rerun-if-env-changed=ARTEMIS_ARM_BIN");
            println!("cargo:rerun-if-changed=native/audren.c");
            let devkit =
                PathBuf::from(std::env::var_os("DEVKITPRO").expect("Audren requires DEVKITPRO"));
            let default_bin = devkit.join("devkitA64/bin");
            let bin = std::env::var_os("ARTEMIS_ARM_BIN")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| default_bin.clone());
            let tool = |name: &str| {
                let base = bin.join(format!("aarch64-none-elf-{name}"));
                let exe = base.with_extension("exe");
                if exe.is_file() {
                    exe
                } else {
                    base
                }
            };
            let mut build = cc::Build::new();
            build
                .target("aarch64-unknown-none")
                .compiler(tool("gcc"))
                .archiver(tool("ar"))
                .flag("-isystem")
                .flag(devkit.join("libnx/include").as_os_str())
                .flag("-isystem")
                .flag(
                    devkit
                        .join("devkitA64/aarch64-none-elf/include")
                        .as_os_str(),
                )
                .define("__SWITCH__", None)
                .flag("-march=armv8-a+crc+crypto")
                .flag("-mtune=cortex-a57")
                .flag("-fPIE");
            if bin == default_bin {
                build.flag("-mtp=soft");
            }
            // The application links nx and the portlibs in its final linker group.
            build.file("native/audren.c").compile("artemis_audren");
        }
    }
}
