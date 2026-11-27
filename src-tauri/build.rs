fn main() {
    // Windows: raw disk access needs admin, so the whole app asks for it via UAC at launch.
    let windows = tauri_build::WindowsAttributes::new().app_manifest(include_str!("windows-app-manifest.xml"));
    tauri_build::try_build(tauri_build::Attributes::new().windows_attributes(windows)).expect("failed to run build script")
}
