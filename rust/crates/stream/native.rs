use std::{env, path::PathBuf, process::Command};

fn run(command: &mut Command) {
    let status = command.status().expect("native streaming requires CMake");
    assert!(status.success(), "{command:?} failed");
}

fn main() {
    println!("cargo:rerun-if-changed=native");
    println!("cargo:rustc-check-cfg=cfg(artemis_apollo_commands)");
    if env::var_os("CARGO_FEATURE_NATIVE").is_none() {
        return;
    }
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("horizon") {
        // The Switch SDK supplies the archives and link order at final link.
        // Never mix host libraries or host headers into that build.
        println!("cargo:rerun-if-env-changed=ARTEMIS_APOLLO_COMMANDS");
        if env::var("ARTEMIS_APOLLO_COMMANDS").as_deref() == Ok("1") {
            println!("cargo:rustc-cfg=artemis_apollo_commands");
        }
        return;
    }
    for name in [
        "CMAKE",
        "ARTEMIS_MOONLIGHT_DIR",
        "ARTEMIS_MBEDTLS_DIR",
        "CMAKE_TOOLCHAIN_FILE",
    ] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    let source = env::var_os("ARTEMIS_MOONLIGHT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("../../../extern/moonlight-common-c"));
    let tls = PathBuf::from(
        env::var_os("ARTEMIS_MBEDTLS_DIR")
            .expect("set ARTEMIS_MBEDTLS_DIR to a local Mbed TLS 3.6 source tree with framework"),
    );
    // canonicalize adds a Windows verbatim path prefix MSBuild cannot parse.
    let source = std::path::absolute(source).unwrap();
    let header = std::fs::read_to_string(source.join("src/Limelight.h"))
        .expect("initialize extern/moonlight-common-c recursively");
    if header.contains("int LiSendExecServerCmd(") {
        println!("cargo:rustc-cfg=artemis_apollo_commands");
    }
    let tls = std::path::absolute(tls).unwrap();
    for path in [&source, &tls] {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    let cmake = env::var_os("CMAKE").unwrap_or_else(|| "cmake".into());
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let mut configure = Command::new(&cmake);
    if env::var_os("CARGO_FEATURE_TEST_SWITCH_RTSP").is_some() {
        println!("cargo:rerun-if-changed=../../../patches/moonlight-common-c-netbird-ports.patch");
        println!("cargo:rerun-if-changed=../../switch/remote/rtsp.pl");
        configure.arg("-DARTEMIS_TEST_SWITCH_RTSP=ON");
    } else {
        configure.arg("-DARTEMIS_TEST_SWITCH_RTSP=OFF");
    }
    configure
        .arg("-S")
        .arg("native")
        .arg("-B")
        .arg(&out)
        .arg("-DCMAKE_BUILD_TYPE=Release")
        .env("ML_SOURCE", source)
        .env("TLS_SOURCE", tls);
    if env::var("CARGO_CFG_TARGET_ENV").unwrap() == "msvc" {
        configure
            .arg("-A")
            .arg(match env::var("CARGO_CFG_TARGET_ARCH").unwrap().as_str() {
                "x86_64" => "x64",
                "aarch64" => "ARM64",
                "x86" => "Win32",
                _ => panic!("unsupported MSVC target"),
            });
    }
    run(&mut configure);
    run(Command::new(cmake).arg("--build").arg(&out).args([
        "--config",
        "Release",
        "--target",
        "stream_fixture",
        "--parallel",
        "4",
    ]));
    println!(
        "cargo:rustc-link-search=native={}",
        out.join("lib").display()
    );
    for name in [
        "moonlight-common-c",
        "enet",
        "mbedcrypto",
        "everest",
        "p256m",
    ] {
        println!("cargo:rustc-link-lib=static={name}");
    }
    if env::var("CARGO_CFG_TARGET_OS").unwrap() == "windows" {
        for name in ["ws2_32", "winmm", "bcrypt", "advapi32"] {
            println!("cargo:rustc-link-lib={name}");
        }
    }
}
