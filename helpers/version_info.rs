// ------------ Version Info ------------
// The resource script that gives an exe its icon, manifest and version info, shared by the helpers' and setup's build
// scripts.

// Writes a path with its backslashes doubled for a resource script.
fn rc_path(path: &std::path::Path) -> String {
    path.display().to_string().replace('\\', "\\\\")
}

// Turns a version into the four comma-separated numbers a version resource takes.
fn version_numbers(version: &str) -> String {
    let core = version.split(['-', '+']).next().unwrap_or("");
    let mut parts = core.split('.').map(|part| part.trim().parse::<u16>().unwrap_or(0));
    let mut next = || parts.next().unwrap_or(0);
    format!("{}, {}, {}, 0", next(), next(), next())
}

// Builds the resource script that embeds the icon, the manifest and the version info block.
pub fn resource_script(
    icon_id: u16,
    icon: &std::path::Path,
    manifest: &std::path::Path,
    [product, description]: [&str; 2],
    version: &str,
) -> String {
    let numbers = version_numbers(version);
    format!(
        r#"{icon_id} ICON "{icon}"
1 24 "{manifest}"
1 VERSIONINFO
FILEVERSION {numbers}
PRODUCTVERSION {numbers}
FILEFLAGSMASK 0x3F
FILEFLAGS 0x0
FILEOS 0x40004
FILETYPE 0x1
FILESUBTYPE 0x0
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904b0"
        BEGIN
            VALUE "CompanyName", "Peebify"
            VALUE "FileDescription", "{description}"
            VALUE "FileVersion", "{version}"
            VALUE "LegalCopyright", "Copyright (c) Peebify"
            VALUE "ProductName", "{product}"
            VALUE "ProductVersion", "{version}"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x409, 1200
    END
END
"#,
        icon = rc_path(icon),
        manifest = rc_path(manifest),
    )
}
