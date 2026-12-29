fn main() {
    println!("cargo:rerun-if-changed=assets");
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
