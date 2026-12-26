fn main() -> std::io::Result<()> {
    const ICON: &str = "../../assets/icons/snapmob.ico";
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return Ok(());
    }

    println!("cargo::rerun-if-changed={ICON}");

    // GPUI links manifest ID 1; mt.exe replaces it on the post-link copy.
    winresource::WindowsResource::new()
        .set_icon(ICON)
        .set("CompanyName", "MOB")
        .set("ProductName", "SnapMOB")
        .set("FileDescription", "SnapMOB Clipboard History")
        .set("InternalName", "snapmob")
        .set("OriginalFilename", "snapmob.exe")
        .set("LegalCopyright", "Copyright 2026 MOB")
        .compile()
}
