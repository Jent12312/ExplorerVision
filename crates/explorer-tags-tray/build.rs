use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=../../assets/brand/explorertags.ico");
    println!("cargo:rerun-if-changed=../../assets/brand/logo-64.png");
    println!("cargo:rerun-if-changed=../../ui/kit/tokens.slint");
    println!("cargo:rerun-if-changed=../../ui/kit/icons.slint");
    println!("cargo:rerun-if-changed=../../ui/kit/controls.slint");
    println!("cargo:rerun-if-changed=../../ui/kit/window_frame.slint");
    println!("cargo:rerun-if-changed=../../ui/kit/glass_stage.slint");
    println!("cargo:rerun-if-changed=../../ui/kit/color_picker.slint");
    println!("cargo:rerun-if-changed=ui/tray_app.slint");
    println!("cargo:rerun-if-changed=ui/views/objects_view.slint");
    println!("cargo:rerun-if-changed=ui/views/tags_palette_view.slint");
    println!("cargo:rerun-if-changed=ui/views/glass_studio_view.slint");
    println!("cargo:rerun-if-changed=ui/views/explorer_view.slint");
    println!("cargo:rerun-if-changed=ui/views/system_view.slint");
    println!("cargo:rerun-if-changed=ui/views/quicklook_view.slint");
    let cfg = slint_build::CompilerConfiguration::new()
        .with_include_paths(vec![PathBuf::from("../../ui")]);
    slint_build::compile_with_config("ui/tray_app.slint", cfg).expect("Failed to compile Slint UI");
    if std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default() == "windows" {
        let mut res = winres::WindowsResource::new();
        res.set_icon("../../assets/brand/explorertags.ico");
        res.set("ProductName", "ExplorerVision");
        res.set("CompanyName", "Atabek");
        res.set("FileDescription", "ExplorerVision Tray Agent");
        res.set("ProductVersion", "2.3.0");
        res.set("FileVersion", "2.3.0.0");
        res.set("LegalCopyright", "Copyright (c) 2026 Atabek");
        if let Err(e) = res.compile() {
            eprintln!("cargo:warning=Failed to compile icon resource: {}", e);
        }
    }
}
