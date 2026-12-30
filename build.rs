fn main() {
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=assets/viewitall.ico");
        let mut res = winresource::WindowsResource::new();
        if std::path::Path::new("assets/viewitall.ico").exists() {
            res.set_icon("assets/viewitall.ico");
        }
        res.set("ProductName", "ViewItAll");
        res.set(
            "FileDescription",
            "ViewItAll - Photo Viewer, Video Player & Lossless Trimmer",
        );
        res.set("CompanyName", "Sogo165");
        res.set(
            "LegalCopyright",
            "Copyright (c) 2026 Sogo165; portions (c) 2026 Adys (Kibo4aa)",
        );
        if let Err(e) = res.compile() {
            println!("cargo:warning=winresource compile skipped: {}", e);
        }
    }
}
