use std::path::PathBuf;

fn main() {
    // Build scripts are compiled for the host, so `cfg(windows)` would be wrong when
    // cross-compiling. Ask Cargo which OS the *target* uses instead.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let icon = PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is set by Cargo"),
    )
    .join("assets/icons/whim.ico");
    println!("cargo:rerun-if-changed={}", icon.display());

    let mut res = winresource::WindowsResource::new();
    res.set_icon(icon.to_str().expect("icon path is valid UTF-8"));
    res.compile()
        .expect("failed to embed the Windows application icon");
}
