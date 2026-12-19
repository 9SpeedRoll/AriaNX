fn main() {
    // Switch links the shim in the same C++ target as the existing provider.
    #[cfg(feature = "native-provider")]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("horizon") {
        let src = "../../../app/src/remote_access";
        println!("cargo:rerun-if-changed=native");
        println!("cargo:rerun-if-changed={src}");
        cc::Build::new()
            .cpp(true)
            .std("c++20")
            .flag_if_supported("/EHsc")
            .include(src)
            .file("native/bridge.cpp")
            .file("native/fixture.cpp")
            .file(format!("{src}/tailscale/TailscalePeerDirectory.cpp"))
            .file(format!("{src}/tailscale/TailscaleWgxRoute.cpp"))
            .compile("artemis_ts_bridge");
    }
}
