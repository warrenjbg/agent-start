fn main() {
    // the Fluent style for the few standard widgets (text fields, drop-downs): it follows Palette.color-scheme, the
    // Windows app theme the window follows too (ui/theme.slint)
    let config = slint_build::CompilerConfiguration::new().with_style("fluent".into());
    slint_build::compile_with_config("../../ui/main.slint", config).expect("compile ui/main.slint");
    // The app version has one home, version.py at the repo root (AGENTS.md); the update check and its User-Agent
    // read it from here, so an installed Rust build never reports Cargo's own 0.1.0.
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../version.py");
    println!("cargo:rerun-if-changed={}", path.display());
    let text = std::fs::read_to_string(&path).expect("read version.py");
    let ver = text
        .lines()
        .find_map(|l| l.trim().strip_prefix("__version__ = \"")?.strip_suffix('"'))
        .expect("__version__ in version.py");
    assert!(
        !ver.is_empty() && ver.split('.').all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())),
        "version.py __version__ must be dotted ASCII digits: {ver:?}"
    );
    println!("cargo:rustc-env=AGENT_START_VERSION={ver}");
    exe_resources(ver);
}

/// The exe's icon (assets\app.ico, the installer's icon) and its version resource (the fields the Python build's
/// installer\version_info.txt sets), compiled by the Windows SDK's rc.exe and linked as a .res. No crate: without
/// rc.exe (or off Windows MSVC) the build goes on without them and says so.
fn exe_resources(ver: &str) {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_os != "windows" {
        return;
    }
    if target_env != "msvc" {
        println!("cargo:warning=no icon or version resource in the exe: only the MSVC toolchain links one");
        return;
    }
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let icon = root.join("assets").join("app.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    println!("cargo:rerun-if-env-changed=AGENT_START_RC");
    println!("cargo:rerun-if-env-changed=AGENT_START_REQUIRE_RC");
    let require_rc = std::env::var_os("AGENT_START_REQUIRE_RC").is_some_and(|v| !v.is_empty() && v != "0");
    let fail_or_warn = |msg: String| {
        if require_rc {
            panic!("{msg} (AGENT_START_REQUIRE_RC is set)");
        }
        println!("cargo:warning={msg}");
    };
    let Some(rc) = find_rc() else {
        fail_or_warn("rc.exe (Windows SDK) not found: the exe is built without its icon and version resource".into());
        return;
    };
    let Ok(icon) = icon.canonicalize() else {
        fail_or_warn(r"assets\app.ico not found: the exe is built without its icon and version resource".into());
        return;
    };
    // "1.13.1" -> 1,13,1,0 (at most four parts, each a 16-bit number; build.rs checked they are digits)
    let mut nums: Vec<u16> = ver.split('.').map(|p| p.parse().unwrap_or(u16::MAX)).take(4).collect();
    nums.resize(4, 0);
    let commas = nums.iter().map(u16::to_string).collect::<Vec<_>>().join(",");
    let icon_path = icon.to_string_lossy().trim_start_matches(r"\\?\").replace('\\', "\\\\");
    let rc_text = format!(
        r#"1 ICON "{icon_path}"
1 VERSIONINFO
FILEVERSION {commas}
PRODUCTVERSION {commas}
FILEFLAGSMASK 0x3f
FILEFLAGS 0x0
FILEOS 0x40004
FILETYPE 0x1
FILESUBTYPE 0x0
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "warrenjbg"
      VALUE "FileDescription", "Agent Start"
      VALUE "FileVersion", "{ver}"
      VALUE "InternalName", "AgentStart"
      VALUE "OriginalFilename", "AgentStart.exe"
      VALUE "ProductName", "Agent Start"
      VALUE "ProductVersion", "{ver}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#
    );
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let (rc_file, res_file) = (out.join("agent-start.rc"), out.join("agent-start.res"));
    if let Err(e) = std::fs::write(&rc_file, rc_text) {
        fail_or_warn(format!("could not write {}: {e}; the exe is built without its icon", rc_file.display()));
        return;
    }
    let status = std::process::Command::new(&rc)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_file)
        .arg(&rc_file)
        .status();
    match status {
        Ok(s) if s.success() => println!("cargo:rustc-link-arg-bins={}", res_file.display()),
        Ok(s) => fail_or_warn(format!("rc.exe failed ({s}): the exe is built without its icon and version resource")),
        Err(e) => fail_or_warn(format!("rc.exe did not start ({e}): the exe is built without its icon")),
    }
}

/// rc.exe: AGENT_START_RC if set, else the newest Windows 10/11 SDK's x64 (or x86) one.
fn find_rc() -> Option<std::path::PathBuf> {
    if let Some(p) = std::env::var_os("AGENT_START_RC").filter(|p| !p.is_empty()) {
        let p = std::path::PathBuf::from(p);
        return p.is_file().then_some(p);
    }
    let base = std::env::var_os("ProgramFiles(x86)")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Program Files (x86)"))
        .join("Windows Kits")
        .join("10")
        .join("bin");
    let mut versions: Vec<(Vec<u32>, std::path::PathBuf)> = std::fs::read_dir(&base)
        .ok()?
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let v: Option<Vec<u32>> = name.split('.').map(|p| p.parse().ok()).collect();
            v.filter(|v| v.len() == 4).map(|v| (v, e.path()))
        })
        .collect();
    versions.sort();
    versions.into_iter().rev().find_map(|(_, dir)| {
        ["x64", "x86"].iter().map(|a| dir.join(a).join("rc.exe")).find(|p| p.is_file())
    })
}
