fn main() {
    println!("cargo:rustc-check-cfg=cfg(ffplayout_decklink)");

    #[cfg(feature = "decklink-output")]
    build_decklink();
}

#[cfg(feature = "decklink-output")]
fn build_decklink() {
    use std::{env, path::PathBuf};

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap();
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap();

    let platform = match (target_os.as_str(), target_env.as_str()) {
        ("macos", _) => {
            println!("cargo:rustc-link-lib=framework=CoreFoundation");
            "Mac"
        }
        ("linux", "gnu") => {
            println!("cargo:rustc-link-lib=dl");
            "Linux"
        }
        ("windows", "msvc") => {
            println!("cargo:rustc-link-lib=ole32");
            println!("cargo:rustc-link-lib=oleaut32");
            "Win"
        }
        _ => return,
    };

    println!("cargo:rustc-cfg=ffplayout_decklink");
    println!("cargo:rerun-if-env-changed=DECKLINK_SDK_INCLUDE");
    let bridge_source = "src/decklink/bridge.cpp";
    println!("cargo:rerun-if-changed={bridge_source}");
    let include = env::var_os("DECKLINK_SDK_INCLUDE").map_or_else(
        || {
            PathBuf::from("third_party/decklink-sdk")
                .join(platform)
                .join("include")
        },
        PathBuf::from,
    );

    for entry in std::fs::read_dir(&include).expect("reading DeckLink SDK include directory") {
        let path = entry.expect("reading DeckLink SDK include entry").path();

        if path
            .extension()
            .is_some_and(|ext| ext == "h" || ext == "idl")
        {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }

    let mut bridge = cc::Build::new();
    if target_os == "windows" {
        bridge.include(decklink_midl(&include));
    }

    bridge
        .cpp(true)
        .cpp_link_stdlib_static(target_os == "linux")
        .std("c++17")
        .include(include)
        .file(bridge_source)
        .compile("ffplayout_decklink");
}

#[cfg(feature = "decklink-output")]
fn decklink_midl(include: &std::path::Path) -> std::path::PathBuf {
    use std::{env, path::PathBuf, process::Command};

    let target = env::var("TARGET").unwrap();
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let arch = match env::var("CARGO_CFG_TARGET_ARCH").unwrap().as_str() {
        "x86" => "win32",
        "x86_64" => "x64",
        "aarch64" => "arm64",
        _ => panic!("unsupported DeckLink Windows architecture"),
    };
    let mut midl = cc::windows_registry::find_tool(&target, "midl.exe")
        .map_or_else(|| Command::new("midl.exe"), |tool| tool.to_command());
    let status = midl
        .args(["/nologo", "/env", arch, "/out"])
        .arg(&out)
        .args(["/h", "DeckLinkAPI.h", "/iid", "DeckLinkAPI_i.c", "/I"])
        .arg(include)
        .arg(include.join("DeckLinkAPI.idl"))
        .status()
        .expect("run midl.exe from the Windows SDK or a Visual Studio Developer Prompt");

    assert!(
        status.success(),
        "DeckLink MIDL generation failed ({status})"
    );

    out
}
