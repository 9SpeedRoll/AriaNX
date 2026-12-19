fn main() {
    println!("cargo:rustc-check-cfg=cfg(switch)");
    let target = std::env::var("TARGET").unwrap();
    if target.contains("switch") || (target.starts_with("aarch64") && target.contains("horizon")) {
        println!("cargo:rustc-cfg=switch");
        println!("cargo:rerun-if-env-changed=DEVKITPRO");
        if let Some(path) = std::env::var_os("DEVKITPRO") {
            let path = std::path::PathBuf::from(path);
            println!(
                "cargo:rustc-link-search=native={}",
                path.join("portlibs/switch/lib").display()
            );
        }
        #[cfg(feature = "audren")]
        {
            println!("cargo:rerun-if-changed=native/audren.c");
            let devkit = std::path::PathBuf::from(
                std::env::var_os("DEVKITPRO").expect("Audren requires DEVKITPRO"),
            );
            cc::Build::new()
                .target("aarch64-unknown-none")
                .compiler(devkit.join("devkitA64/bin/aarch64-none-elf-gcc"))
                .archiver(devkit.join("devkitA64/bin/aarch64-none-elf-ar"))
                .include(devkit.join("libnx/include"))
                .define("__SWITCH__", None)
                .flag("-march=armv8-a+crc+crypto")
                .flag("-mtune=cortex-a57")
                .flag("-mtp=soft")
                .flag("-fPIE")
                .file("native/audren.c")
                .compile("artemis_audren");
            println!(
                "cargo:rustc-link-search=native={}",
                devkit.join("libnx/lib").display()
            );
            println!("cargo:rustc-link-lib=nx");
        }
    }
}
