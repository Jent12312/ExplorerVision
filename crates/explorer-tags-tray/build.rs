fn main() {
    println!("cargo:rerun-if-changed=../../assets/brand/explorertags.ico");
    println!("cargo:rerun-if-changed=../../assets/brand/logo-64.png");
    slint_build::compile("ui/tray_app.slint").expect("Failed to compile Slint UI");
    if std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default() == "windows" {
        let mut res = winres::WindowsResource::new();
        res.set_icon("../../assets/brand/explorertags.ico");
        res.set("ProductName", "ExplorerVision");
        res.set("CompanyName", "Atabek");
        res.set("FileDescription", "ExplorerVision Tray Agent");
        res.set("ProductVersion", "2.2.0");
        res.set("FileVersion", "2.2.0.0");
        res.set("LegalCopyright", "Copyright (c) 2026 Atabek");
        if let Err(e) = res.compile() {
            eprintln!("cargo:warning=Failed to compile icon resource: {}", e);
        }
    }
}
