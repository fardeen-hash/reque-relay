fn main() {
    // fluent: has a light and a dark palette; the app starts light and the key on Home switches (ui/app.slint).
    let config = slint_build::CompilerConfiguration::new().with_style("fluent".into());
    slint_build::compile_with_config("ui/app.slint", config).expect("slint compile");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("ProductName", "ReQue Print");
        res.set("FileDescription", "ReQue Print");
        res.set("CompanyName", "ReQue");
        res.set("LegalCopyright", "ReQue");
        res.compile().expect("windows resources (needs rc.exe from the Windows SDK)");
    }
    println!("cargo:rerun-if-changed=ui/app.slint");
    println!("cargo:rerun-if-changed=assets/icon.ico");
}
