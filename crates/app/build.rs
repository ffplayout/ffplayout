#[cfg(all(not(debug_assertions), feature = "embed_frontend"))]
use std::{
    io::{BufRead, BufReader},
    path::Path,
    process::{Command, Stdio},
};

#[cfg(all(not(debug_assertions), feature = "embed_frontend"))]
use build_print::info;

// Frontend build logging is compiled out in debug builds.
#[cfg(all(debug_assertions, feature = "embed_frontend"))]
use build_print as _;

#[cfg(all(not(debug_assertions), feature = "embed_frontend", windows))]
const NPM_COMMAND: &str = "npm.cmd";

#[cfg(all(not(debug_assertions), feature = "embed_frontend", not(windows)))]
const NPM_COMMAND: &str = "npm";

#[cfg(all(not(debug_assertions), feature = "embed_frontend", windows))]
const RUN_P_BIN: &str = "../../node_modules/.bin/run-p.cmd";

#[cfg(all(not(debug_assertions), feature = "embed_frontend", not(windows)))]
const RUN_P_BIN: &str = "../../node_modules/.bin/run-p";

#[cfg(all(not(debug_assertions), feature = "embed_frontend"))]
fn run_npm(args: &[&str]) {
    let output = Command::new(NPM_COMMAND)
        .args(args)
        .current_dir("../..")
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .and_then(|mut child| {
            let stdout = child.stdout.take().expect("Failed to capture stdout");
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                let line = line?;
                info!("{}", line.trim());
            }
            child.wait_with_output()
        })
        .expect("Failed to execute command");

    if !output.status.success() {
        panic!("Command executed with failing error code");
    }
}

#[cfg(all(not(debug_assertions), feature = "embed_frontend"))]
fn prepare_frontend() {
    println!("cargo:rerun-if-env-changed=FFPLAYOUT_FRONTEND_PREBUILT");

    if matches!(
        std::env::var("FFPLAYOUT_FRONTEND_PREBUILT").as_deref(),
        Ok("1")
    ) {
        assert!(
            Path::new("../../frontend/dist/index.html").is_file(),
            "FFPLAYOUT_FRONTEND_PREBUILT=1 requires a completed frontend build in frontend/dist"
        );
        println!("cargo:rerun-if-changed=../../frontend/dist");

        return;
    }

    // Watch inputs rather than dist, which the default build generates itself.
    for path in [
        "../../frontend/src",
        "../../frontend/public",
        "../../frontend/index.html",
        "../../frontend/env.d.ts",
        "../../frontend/tsconfig.app.json",
        "../../frontend/tsconfig.node.json",
        "../../tsconfig.json",
        "../../vite.config.ts",
        "../../package.json",
        "../../package-lock.json",
    ] {
        println!("cargo:rerun-if-changed={path}");
    }

    if !Path::new(RUN_P_BIN).exists() {
        info!("run-p not found, installing frontend dependencies with npm ci");
        run_npm(&["ci"]);
    }

    run_npm(&["run", "build"]);
}

#[cfg(windows)]
fn embed_windows_resources() {
    const ICON_PATH: &str = "../../frontend/public/favicon.ico";

    println!("cargo:rerun-if-changed={ICON_PATH}");
    winresource::WindowsResource::new()
        .set_icon(ICON_PATH)
        .compile()
        .expect("failed to embed Windows executable resources");
}

#[cfg(not(windows))]
fn embed_windows_resources() {}

fn main() {
    println!("cargo:rerun-if-changed=../../migrations");

    embed_windows_resources();

    #[cfg(all(not(debug_assertions), feature = "embed_frontend"))]
    prepare_frontend();

    if cfg!(feature = "ndi-output")
        && std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos")
    {
        println!("cargo:rustc-link-arg-bin=ffplayout=-Wl,-rpath,/usr/local/lib");
    }

    println!("cargo:rerun-if-env-changed=FFPLAYOUT_VAAPI_SHARED");
    if matches!(std::env::var("FFPLAYOUT_VAAPI_SHARED").as_deref(), Ok("1")) {
        println!("cargo:rustc-link-lib=dylib=va-drm");
        println!("cargo:rustc-link-lib=dylib=va");
        println!("cargo:rustc-link-lib=dylib=drm");
    }
}
