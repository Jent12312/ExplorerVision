fn main() {
    println!("cargo:rerun-if-changed=src/seh_trampoline.c");
    cc::Build::new()
        .file("src/seh_trampoline.c")
        .compile("glass_dwm_seh");
}
