use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=TT_VERSION");
    println!("cargo:rerun-if-changed=resources/app.manifest");
    println!("cargo:rerun-if-changed=resources/icon-on.ico");
    println!("cargo:rerun-if-changed=resources/icon-off.ico");

    let version = std::env::var("TT_VERSION")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| std::env::var("CARGO_PKG_VERSION").unwrap());
    let version = version.trim();
    let components = version_components(version);
    let version_text = format!("{}.{}.{}", components[0], components[1], components[2]);
    let manifest_version = format!(
        "{}.{}.{}.{}",
        components[0], components[1], components[2], components[3]
    );

    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let manifest_source = std::fs::read_to_string("resources/app.manifest").unwrap();
    let manifest = replace_manifest_version(&manifest_source, &manifest_version);
    let manifest_path = out_dir.join("app.manifest");
    std::fs::write(&manifest_path, manifest).unwrap();

    let icon_on = absolute("resources/icon-on.ico");
    let icon_off = absolute("resources/icon-off.ico");
    let manifest_path = display_path(&manifest_path);
    let release = std::env::var("PROFILE").as_deref() == Ok("release");
    let mut resource = String::new();
    resource.push_str(&format!("101 ICON \"{icon_on}\"\n"));
    resource.push_str(&format!("102 ICON \"{icon_off}\"\n"));
    if release {
        resource.push_str(&format!("1 24 \"{manifest_path}\"\n"));
    }
    resource.push_str(&format!(
        r#"
1 VERSIONINFO
FILEVERSION {},{},{},{}
PRODUCTVERSION {},{},{},{}
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904b0"
        BEGIN
            VALUE "CompanyName", "TurboToggle"
            VALUE "FileDescription", "Turbo Toggle"
            VALUE "FileVersion", "{version_text}"
            VALUE "InternalName", "TurboToggle"
            VALUE "OriginalFilename", "TurboToggle.exe"
            VALUE "ProductName", "Turbo Toggle"
            VALUE "ProductVersion", "{version_text}"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x409, 1200
    END
END
"#,
        components[0],
        components[1],
        components[2],
        components[3],
        components[0],
        components[1],
        components[2],
        components[3],
    ));
    let resource_path = out_dir.join("app.rc");
    std::fs::write(&resource_path, resource).unwrap();

    let compiled = embed_resource::compile(&resource_path, embed_resource::NONE);
    if release {
        compiled
            .manifest_required()
            .expect("failed to embed the administrator manifest");
    } else {
        compiled
            .manifest_optional()
            .expect("failed to embed Windows resources");
    }

    println!("cargo:rustc-env=TT_VERSION={version}");
}

fn replace_manifest_version(source: &str, version: &str) -> String {
    const TAG: &str = "<assemblyIdentity";
    const KEY: &str = "version=\"";
    let Some(tag_start) = source.find(TAG) else {
        return source.to_owned();
    };
    let Some(version_rel) = source[tag_start..].find(KEY) else {
        return source.to_owned();
    };
    let start = tag_start + version_rel;
    let value_start = start + KEY.len();
    let Some(end) = source[value_start..].find('"') else {
        return source.to_owned();
    };
    format!(
        "{}version=\"{}\"{}",
        &source[..start],
        version,
        &source[value_start + end + 1..]
    )
}

fn version_components(version: &str) -> [u16; 4] {
    let mut result = [0u16; 4];
    for (index, part) in version.split('.').take(4).enumerate() {
        let digits: String = part.chars().take_while(|ch| ch.is_ascii_digit()).collect();
        result[index] = digits.parse().unwrap_or(0);
    }
    result
}

fn absolute(path: &str) -> String {
    display_path(&Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join(path))
}

fn display_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}
