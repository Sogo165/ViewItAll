fn main() {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    let def_path = std::path::Path::new(&manifest_dir).join("viewitall_thumb.def");
    println!("cargo:rerun-if-changed=viewitall_thumb.def");
    // Only MSVC's link.exe understands /DEF:. On windows-gnu, rustc exports all
    // #[no_mangle] pub extern symbols from a cdylib automatically.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-cdylib-link-arg=/DEF:{}", def_path.display());
    }
}
