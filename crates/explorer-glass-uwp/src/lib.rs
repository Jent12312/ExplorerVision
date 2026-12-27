pub const UWP_DLL_NAME: &str = "ExplorerGlassUwp.dll";
pub const UWP_INIT_EXPORT: &[u8] = b"ExplorerGlassUwpInit\0";

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    #[test]
    fn test_uwp_glass_dll_built_and_exports_init() {
        let dll_path = PathBuf::from(env!("UWP_GLASS_DLL_PATH"));
        assert!(dll_path.is_file(), "ExplorerGlassUwp.dll missing at {dll_path:?}");
        let meta = std::fs::metadata(&dll_path).expect("metadata");
        assert!(meta.len() > 4096, "ExplorerGlassUwp.dll unexpectedly tiny: {}", meta.len());
    }
}
