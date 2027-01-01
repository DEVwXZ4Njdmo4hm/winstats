//! Embeds the Windows resources: icon, VERSIONINFO (product, version, author) and a manifest.

fn main() {
    assert_eq!(
        std::env::var("TARGET").unwrap(),
        "x86_64-pc-windows-msvc",
        "This build of winstats supports only Windows x64 (MSVC)"
    );
    println!("cargo:rerun-if-changed=assets/winstats.ico");
    println!("cargo:rerun-if-changed=assets/winstats.manifest");
    println!("cargo:rerun-if-changed=build.rs");

    let version = env!("CARGO_PKG_VERSION");
    // build year for the copyright line, without pulling in a date crate
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let year = 1970 + (secs as f64 / 86400.0 / 365.2425) as u64;
    let mut res = winresource::WindowsResource::new();
    // LoadImageW in the About window uses IDI_APPLICATION (32512).
    res.set_icon_with_id("assets/winstats.ico", "32512")
        .set_manifest_file("assets/winstats.manifest")
        .set("ProductName", "winstats")
        .set("FileDescription", "System resource widgets embedded in the Windows taskbar")
        .set("ProductVersion", version)
        .set("FileVersion", version)
        .set("CompanyName", "Oleksandr Zhabotynskyi")
        .set("LegalCopyright", &format!("Copyright \u{00A9} {year} Oleksandr Zhabotynskyi"))
        .set("OriginalFilename", "winstats.exe")
        .set("InternalName", "winstats");
    if let Err(e) = res.compile() {
        println!("cargo:warning=windows resources not embedded: {e}");
    }
}
