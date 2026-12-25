// ------------ Installer Build Script ------------
// Gives setup.exe its icon, version info and manifest.

#[path = "../helpers/version_info.rs"]
mod version_info;

use version_info::resource_script;

const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <!-- Windows 10 / 11 -->
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
    </application>
  </compatibility>
  <asmv3:application xmlns:asmv3="urn:schemas-microsoft-com:asm.v3">
    <asmv3:windowsSettings>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    </asmv3:windowsSettings>
  </asmv3:application>
  <!-- Themed MessageBox buttons instead of the classic ones. -->
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
</assembly>
"#;

// Embeds the icon, version info and manifest into setup.exe on Windows.
fn main() {
    println!("cargo:rerun-if-env-changed=PEEBIFY_VERSION");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../helpers/version_info.rs");
    println!("cargo:rerun-if-changed=../launcher/icons/icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg=/DEPENDENTLOADFLAG:0x800");
    }

    let version = std::env::var("PEEBIFY_VERSION").unwrap_or_else(|_| "0.0.0".into());

    let out_dir = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    let manifest = out_dir.join("setup.manifest");
    std::fs::write(&manifest, MANIFEST).unwrap_or_else(|e| panic!("write the setup manifest: {e}"));
    let icon = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../launcher/icons/icon.ico");
    let rc = out_dir.join("setup.rc");
    let names = ["Peebify Launcher Setup"; 2];
    std::fs::write(&rc, resource_script(32512, &icon, &manifest, names, &version))
        .unwrap_or_else(|e| panic!("write the setup resources: {e}"));
    if let Err(e) = embed_resource::compile(&rc, embed_resource::NONE).manifest_required() {
        panic!("could not embed the installer resources: {e}");
    }
}
