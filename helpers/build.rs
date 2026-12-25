// ------------ Helpers Build Script ------------
// Stamps each helper with the Peebify icon (up to 48 px, since no consent prompt shows one), version info and manifest.
// The shader warm gets the segment heap for NVIDIA, its NT-heap build for AMD does not; both export Agility SDK data.

mod version_info;

use version_info::resource_script;

const INVOKER: &str = "asInvoker";

const DPI_SETTING: &str = r#"      <!-- Window rects must come back in true physical pixels, or every overlay
           position calculation is wrong on a scaled display. -->
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
"#;

const SEGMENT_HEAP_SETTING: &str = r#"      <heapType xmlns="http://schemas.microsoft.com/SMI/2020/WindowsSettings">SegmentHeap</heapType>
"#;

// Builds a helper's manifest: its execution level, Windows 10 and 11 support, and any window settings it needs.
fn manifest(level: &str, settings: &str) -> String {
    let application = if settings.is_empty() {
        String::new()
    } else {
        format!(
            "  <application xmlns=\"urn:schemas-microsoft-com:asm.v3\">\n    <windowsSettings>\n{settings}    \
             </windowsSettings>\n  </application>\n"
        )
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="{level}" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <!-- Windows 10 / 11 -->
      <supportedOS Id="{{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}}"/>
    </application>
  </compatibility>
{application}</assembly>
"#
    )
}

// Run as administrator by the elevated launcher though their manifests don't ask for it, so they get its DLL search.
const ELEVATED_ON_DEMAND: &[&str] = &["peebify-mods", "peebify-shader-rec"];

const BINARIES: &[(&str, &str, &str, &str)] = &[
    ("peebify-mods", "Peebify Mod Loader", INVOKER, ""),
    ("peebify-overlay-helper", "Peebify Overlay", INVOKER, DPI_SETTING),
    ("peebify-shader-rec", "Peebify Shader Recorder", INVOKER, DPI_SETTING),
    ("peebify-shader-warm", "Peebify Shader Warm", INVOKER, SEGMENT_HEAP_SETTING),
    ("peebify-shader-warm-nt", "Peebify Shader Warm", INVOKER, ""),
];

// Returns the icon file with only its pictures up to 48 pixels, for helpers no consent prompt ever shows.
fn small_icon(full: &[u8]) -> Option<Vec<u8>> {
    let count = usize::from(u16::from_le_bytes([*full.get(4)?, *full.get(5)?]));
    let entries: Vec<&[u8]> = (0..count).map(|at| full.get(6 + 16 * at..22 + 16 * at)).collect::<Option<_>>()?;
    let kept: Vec<&[u8]> = entries.into_iter().filter(|entry| (1..=48).contains(&entry[0])).collect();
    let mut head = vec![0, 0, 1, 0];
    head.extend_from_slice(&u16::try_from(kept.len()).ok()?.to_le_bytes());
    let mut body = Vec::new();
    let mut offset = 6 + 16 * kept.len();
    for entry in kept {
        let size = u32::from_le_bytes(entry[8..12].try_into().ok()?) as usize;
        let at = u32::from_le_bytes(entry[12..16].try_into().ok()?) as usize;
        head.extend_from_slice(&entry[..12]);
        head.extend_from_slice(&u32::try_from(offset).ok()?.to_le_bytes());
        body.extend_from_slice(full.get(at..at + size)?);
        offset += size;
    }
    head.extend_from_slice(&body);
    Some(head)
}

// Writes a manifest and resource script for each helper the enabled features build, and links them in.
fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=version_info.rs");
    println!("cargo:rerun-if-changed=../launcher/icons/icon.ico");
    println!("cargo:rerun-if-env-changed=PEEBIFY_VERSION");
    let version = std::env::var("PEEBIFY_VERSION").unwrap_or_else(|_| "0.0.0".into());
    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let overlay = std::env::var_os("CARGO_FEATURE_OVERLAY_RUNTIME").is_some();
    let warm = std::env::var_os("CARGO_FEATURE_SHADER_WARM").is_some();

    let icon = std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("../launcher/icons/icon.ico");
    let small = out_dir.join("small-icon.ico");
    let full = std::fs::read(&icon).unwrap_or_else(|error| panic!("failed to read the helper icon: {error}"));
    let small_bytes = small_icon(&full).filter(|bytes| bytes[4] > 0);
    let small_bytes = small_bytes.expect("the helper icon has no picture up to 48 px");
    if let Err(error) = std::fs::write(&small, small_bytes) {
        panic!("failed to write the small helper icon: {error}");
    }
    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    for &(binary, description, level, settings) in BINARIES {
        let warm_binary = binary.starts_with("peebify-shader-warm");
        if (binary == "peebify-overlay-helper" && !overlay) || (warm_binary && !warm) {
            continue;
        }
        if msvc && ELEVATED_ON_DEMAND.contains(&binary) {
            println!("cargo:rustc-link-arg-bin={binary}=/DEPENDENTLOADFLAG:0x800");
        }
        if msvc && warm_binary {
            println!("cargo:rustc-link-arg-bin={binary}=/EXPORT:D3D12SDKVersion,DATA");
            println!("cargo:rustc-link-arg-bin={binary}=/EXPORT:D3D12SDKPath,DATA");
        }
        let manifest_file = out_dir.join(format!("{binary}.manifest"));
        if let Err(error) = std::fs::write(&manifest_file, manifest(level, settings)) {
            panic!("failed to write {binary}'s manifest: {error}");
        }
        let rc = out_dir.join(format!("{binary}.rc"));
        let script = resource_script(1, &small, &manifest_file, ["Peebify Launcher", description], &version);
        if let Err(error) = std::fs::write(&rc, script) {
            panic!("failed to write {binary}'s resources: {error}");
        }
        embed_resource::compile_for(&rc, [binary], embed_resource::NONE).manifest_required().unwrap();
    }
}
