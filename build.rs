//! Embeds the Windows resources: icon, VERSIONINFO (product, version, author) and a manifest.

use winresource::VersionInfo;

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
    // Keep the upstream base and map the fork's +R<number> to the fourth Windows word.
    let revision = version.split_once("+R").map_or("0", |(_, n)| n);
    let parts = [
        env!("CARGO_PKG_VERSION_MAJOR"),
        env!("CARGO_PKG_VERSION_MINOR"),
        env!("CARGO_PKG_VERSION_PATCH"),
        revision,
    ].map(|s| s.parse::<u16>().expect("Windows version components must fit in 16 bits"));
    let packed = parts.into_iter().fold(0u64, |v, n| (v << 16) | u64::from(n));
    let file_version = parts.map(|n| n.to_string()).join(".");
    println!("cargo:rustc-env=WINSTATS_REVISION={}", parts[3]);

    let manifest = include_str!("assets/winstats.manifest").replace("@WINSTATS_VERSION@", &file_version);
    let path = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("winstats.manifest");
    std::fs::write(&path, manifest).expect("write versioned application manifest");

    // build year for the copyright line, without pulling in a date crate
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let year = 1970 + (secs as f64 / 86400.0 / 365.2425) as u64;
    let mut res = winresource::WindowsResource::new();
    // LoadImageW in the About window uses IDI_APPLICATION (32512).
    res.set_icon_with_id("assets/winstats.ico", "32512")
        .set_manifest_file(path.to_str().unwrap())
        .set("ProductName", "winstats")
        .set("FileDescription", "System resource widgets embedded in the Windows taskbar")
        .set("ProductVersion", version)
        .set("FileVersion", &file_version)
        .set_version_info(VersionInfo::FILEVERSION, packed)
        .set_version_info(VersionInfo::PRODUCTVERSION, packed)
        .set("CompanyName", "Oleksandr Zhabotynskyi")
        .set("LegalCopyright", &format!("Copyright \u{00A9} {year} Oleksandr Zhabotynskyi"))
        .set("OriginalFilename", "winstats.exe")
        .set("InternalName", "winstats");
    if let Err(e) = res.compile() {
        println!("cargo:warning=windows resources not embedded: {e}");
    }
}
