use std::env;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=c/uwp_glass_dll.cpp");
    println!("cargo:rerun-if-changed=c/uwp_shared.h");

    if env::var("CARGO_CFG_TARGET_OS").unwrap_or_default() != "windows" {
        return;
    }

    let target = env::var("TARGET").unwrap_or_else(|_| "x86_64-pc-windows-msvc".to_string());
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let cpp_src = manifest_dir.join("c").join("uwp_glass_dll.cpp");
    let obj_out = out_dir.join("uwp_glass_dll.obj");
    let dll_out = out_dir.join("ExplorerGlassUwp.dll");

    let mut cl = cc::windows_registry::find(&target, "cl.exe")
        .expect("MSVC cl.exe not found for building ExplorerGlassUwp.dll");

    let status = cl
        .args([
            "/nologo",
            "/TP",
            "/O2",
            "/MT",
            "/LD",
            "/W3",
            "/D_UNICODE",
            "/DUNICODE",
        ])
        .arg(format!("/Fo{}", obj_out.display()))
        .arg(format!("/Fe{}", dll_out.display()))
        .arg(&cpp_src)
        .args([
            "/link",
            "/NOLOGO",
            "/DLL",
            "/OPT:REF",
            "/OPT:ICF",
            "kernel32.lib",
            "user32.lib",
            "dwmapi.lib",
            "ole32.lib",
            "runtimeobject.lib",
        ])
        .status()
        .expect("failed to invoke cl.exe");

    assert!(status.success(), "cl.exe failed compiling ExplorerGlassUwp.dll: {status}");

    // Copy ExplorerGlassUwp.dll into target/<profile>/ right next to ExplorerTags.dll & tray exe.
    // OUT_DIR is typically target/<profile>/build/<pkg>-<hash>/out
    if let Some(profile_dir) = out_dir
        .parent()
        .and_then(|p| p.parent())
        .and_then(|p| p.parent())
    {
        let dest = profile_dir.join("ExplorerGlassUwp.dll");
        let _ = std::fs::copy(&dll_out, &dest);
        println!("cargo:rustc-env=UWP_GLASS_DLL_PATH={}", dest.display());
    } else {
        println!("cargo:rustc-env=UWP_GLASS_DLL_PATH={}", dll_out.display());
    }
}
