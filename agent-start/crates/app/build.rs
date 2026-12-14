fn main() {
    slint_build::compile("../../ui/main.slint").expect("compile ui/main.slint");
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
}
