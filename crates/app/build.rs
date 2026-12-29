fn main() {
    println!("cargo:rerun-if-changed=assets");
    if std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|e| e == "msvc") {
        // Take the DLLs of Windows only from its system folder: the program often stands in "Downloads", where any website can
        // put a file named like one of them.
        println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    }
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/app.ico")
            .set_manifest_file("assets/app.manifest")
            .set("ProductName", "Faster File Explorer")
            .set("FileDescription", "Faster File Explorer");
        if let Err(e) = res.compile() {
            panic!("cannot compile the Windows resources (is the Windows SDK installed?): {e}");
        }
    }
}
