fn main() {
    let is_windows_gnu = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu");
    if is_windows_gnu {
        let windows = tauri_build::WindowsAttributes::new_without_app_manifest();
        tauri_build::try_build(tauri_build::Attributes::new().windows_attributes(windows))
            .expect("failed to run tauri-build");

        // Link the Common-Controls v6 + PerMonitorV2 manifest exclusively into [[bin]] targets via
        // `rustc-link-arg-bins` so MinGW `ld.exe` sees a single non-default manifest (0 warnings)
        // while binding WinSxS comctl32 v6 at runtime.
        let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
        let manifest_path = out_dir.join("instant_scan.manifest");
        let rc_path = out_dir.join("instant_scan_manifest.rc");
        let obj_path = out_dir.join("instant_scan_manifest.o");

        let manifest_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <dependency>
    <dependentAssembly>
      <assemblyIdentity
        type="win32"
        name="Microsoft.Windows.Common-Controls"
        version="6.0.0.0"
        processorArchitecture="*"
        publicKeyToken="6595b64144ccf1df"
        language="*"
      />
    </dependentAssembly>
  </dependency>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2,PerMonitor</dpiAwareness>
    </windowsSettings>
  </application>
</assembly>
"#;
        std::fs::write(&manifest_path, manifest_xml).expect("write manifest xml");
        let escaped_manifest = manifest_path.display().to_string().replace('\\', "\\\\");
        std::fs::write(&rc_path, format!("1 24 \"{escaped_manifest}\"\n"))
            .expect("write manifest rc");

        let status = std::process::Command::new("windres")
            .args([
                "-i",
                &rc_path.display().to_string(),
                "-o",
                &obj_path.display().to_string(),
            ])
            .status()
            .expect("failed to execute windres");
        assert!(status.success(), "windres failed compiling app manifest");
        println!("cargo:rustc-link-arg-bins={}", obj_path.display());
    } else {
        tauri_build::build();
    }
}
