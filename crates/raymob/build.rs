#[cfg(windows)]
fn main() -> std::io::Result<()> {
    const ICON: &str = "../../assets/icons/raymob.ico";
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return Ok(());
    }

    println!("cargo:rerun-if-changed={ICON}");

    // GPUI's default windows-manifest feature already links the executable's ID 1 manifest.
    winresource::WindowsResource::new()
        .set_icon(ICON)
        .set("ProductName", "RayMOB")
        .set("FileDescription", "RayMOB Clipboard History")
        .compile()
}

#[cfg(not(windows))]
fn main() {}
