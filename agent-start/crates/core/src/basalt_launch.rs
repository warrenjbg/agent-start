//! Basalt's command line, read and changed (no Python counterpart: Basalt is a Rust-app engine). Pure: lists of
//! arguments in, lists out; nothing is started and no file is read.
//!
//! The whole launch lives in config.json's `launch_cmd`, so a later official Basalt install reuses the same shape
//! with another basalt.exe and another pack:
//!
//! ```text
//! <root>\bin\basalt.exe serve <pack.basalt> --host 127.0.0.1 --port 8090 --max-context 32768 [--vision dynamic]
//!                        [--spec N] [--vram-reserve-mib N] [extra arguments...]
//! ```
//!
//! `basalt serve` runs the Python server of its install (`<root>\.venv`), which parses the flags with argparse
//! (`allow_abbrev=False`, so a shortened flag is an error there, not another flag). The flags the app manages are
//! [`MANAGED`]; everything else the user types is kept as "extra arguments" in the same list.

use crate::llama_models::{option_value, with_option};
use crate::ntpath;
use crate::pyjson::PyValue;
use crate::pyutil::py_strip;

pub const SERVER_EXE: &str = "basalt.exe";
pub const SUBCOMMAND: &str = "serve";
pub const PACK_EXT: &str = ".basalt";
pub const DEFAULT_PORT: u16 = 8090;
/// A Basalt pack streams tens of GB into RAM before it answers: the ready wait this engine gets by default.
pub const READY_TIMEOUT_S: i64 = 1200;

/// Context choices offered in Settings (Basalt's own default depends on the model: 8K for most, 32K for
/// Mistral 5).
pub const CONTEXT_CHOICES: [(&str, i64); 6] = [
    ("16K tokens", 16384),
    ("32K tokens", 32768),
    ("64K tokens", 65536),
    ("128K tokens", 131072),
    ("256K tokens", 262144),
    ("512K tokens", 524288),
];
pub const DEFAULT_CONTEXT: i64 = 32768;
/// --conversation-cache-mib for a first set-up (the NemoChonk guide's example value).
pub const DEFAULT_CACHE_MIB: &str = "768";

/// Speculative decoding (`--spec N`): None = the pack decides (MTP packs draft by themselves); 0 = off.
pub const SPEC_CHOICES: [(&str, Option<i64>); 5] = [
    ("Pack default", None),
    ("Off (--spec 0)", Some(0)),
    ("Up to 2 tokens (--spec 2)", Some(2)),
    ("Up to 3 tokens (--spec 3)", Some(3)),
    ("Up to 4 tokens (--spec 4)", Some(4)),
];

/// A Memory setup in Settings: how much memory Basalt leaves to the rest of the PC. Each one sets `--spec`,
/// `--vram-reserve-mib` and `--ram-reserve-mib` together (None: the flag is removed, Basalt's own default) and
/// touches nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemorySetup {
    pub label: &'static str,
    pub hint: &'static str,
    pub spec: Option<i64>,
    pub vram_mib: Option<i64>,
    pub ram_mib: Option<i64>,
}

/// The two tuned setups were measured with Mistral 5 Nano 95B at 256K context on a 16 GB card and 64 GB of RAM
/// (2026-12-20). Drafts are off in both: with them on, replies stopped when other programs took 2 to 3 GB of RAM.
/// 256 is the smallest VRAM reserve Basalt takes on Windows; at a reserve of 4400 the card had no room left to read
/// long prompts the fast way, at 3000 it did.
pub const MEMORY_SETUPS: [MemorySetup; 3] = [
    MemorySetup { label: "Basalt's defaults", hint: "Basalt decides how much memory it leaves free",
                  spec: None, vram_mib: None, ram_mib: None },
    MemorySetup { label: "Full speed", hint: "Uses most of the VRAM, loads with 6 GB of RAM left free",
                  spec: Some(0), vram_mib: Some(256), ram_mib: Some(6144) },
    MemorySetup { label: "Room for other apps",
                  hint: "Slower · keeps 3 GB of VRAM free, loads with 10 GB of RAM left free",
                  spec: Some(0), vram_mib: Some(3000), ram_mib: Some(10240) },
];

/// The vision mode the Settings switch turns on: the encoder borrows expert-cache slots while it reads an image.
pub const VISION_ON: &str = "dynamic";

pub const PORT_FLAG: &str = "--port";
pub const HOST_FLAG: &str = "--host";
pub const CTX_FLAG: &str = "--max-context";
pub const VISION_FLAG: &str = "--vision";
pub const SPEC_FLAG: &str = "--spec";
pub const MODEL_FLAG: &str = "--model";
pub const RESERVE_FLAG: &str = "--vram-reserve-mib";
/// Not a managed flag: a Memory setup writes it, and the extra arguments may change it (the setup is then custom).
pub const RAM_RESERVE_FLAG: &str = "--ram-reserve-mib";

/// Flags Settings owns: typed into the extra arguments they would fight the controls (or the app's checks).
pub const MANAGED: [&str; 7] = [PORT_FLAG, HOST_FLAG, CTX_FLAG, VISION_FLAG, SPEC_FLAG, MODEL_FLAG, RESERVE_FLAG];
/// Flags Agent Start cannot work with (plan_launch refuses them, so the extra arguments refuse them too).
pub const REFUSED: [(&str, &str); 4] = [
    ("--config", "Agent Start needs the pack and its flags on the command line, not in a config file"),
    ("--lazy", "Agent Start waits for the model to load at start · remove --lazy"),
    ("--web-port", "Agent Start unloads the model on --port · remove --web-port"),
    ("--health-loading", "Agent Start reads the load from /health itself · remove --health-loading"),
];

/// The option name of a token: `--name` of `--name=value`, else the token.
pub fn flag_name(tok: &str) -> &str {
    if tok.starts_with("--") { tok.split_once('=').map_or(tok, |(n, _)| n) } else { tok }
}

/// The values of every `flag value` / `flag=value` (None: the flag is the last token).
pub fn values(args: &[String], name: &str) -> Vec<Option<String>> {
    let mut out = Vec::new();
    for (i, tok) in args.iter().enumerate() {
        if tok == name {
            out.push(args.get(i + 1).cloned());
        } else if let Some(v) = tok.strip_prefix(name).and_then(|r| r.strip_prefix('=')) {
            out.push(Some(v.to_string()));
        }
    }
    out
}

/// A port number written plainly (1..65535), else None.
pub fn port_value(text: Option<&str>) -> Option<u16> {
    let t = py_strip(text?);
    if t.is_empty() || t.len() > 5 || !t.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: u32 = t.parse().ok()?;
    (1..=65535).contains(&n).then_some(n as u16)
}

/// The arguments after `basalt.exe`: `serve` first, then the pack (the first bare word, or `--model FILE`).
/// The pack file the arguments name, as written.
pub fn pack_of(args: &[String]) -> Option<String> {
    if args.first().is_none_or(|a| !a.eq_ignore_ascii_case(SUBCOMMAND)) {
        return None;
    }
    if let Some(v) = values(args, MODEL_FLAG).into_iter().flatten().last() {
        return Some(py_strip(&v).trim_matches('"').to_string()).filter(|s| !s.is_empty());
    }
    // basalt serve: only the first argument after `serve` can be MODEL.basalt
    args.get(1).filter(|a| !a.starts_with('-')).map(|a| py_strip(a).trim_matches('"').to_string())
}

/// The port the server binds: the LAST --port.
pub fn port_of(args: &[String]) -> Option<u16> {
    values(args, PORT_FLAG).last().and_then(|v| port_value(v.as_deref()))
}

pub fn context_of(args: &[String]) -> Option<i64> {
    let v = option_value(args, &[CTX_FLAG])?;
    let v = py_strip(&v);
    (!v.is_empty() && v.bytes().all(|b| b.is_ascii_digit())).then(|| v.parse::<i64>().ok()).flatten().filter(|n| *n > 0)
}

/// Basalt's context menu entries and selected index. A missing size is `None`, not zero.
pub fn context_choices(args: &[String]) -> (Vec<(String, Option<i64>)>, usize) {
    let current = context_of(args);
    let mut choices: Vec<(String, Option<i64>)> = CONTEXT_CHOICES
        .iter()
        .map(|(label, tokens)| ((*label).to_string(), Some(*tokens)))
        .collect();
    let custom = current.filter(|tokens| {
        !choices.iter().any(|(_, choice)| *choice == Some(*tokens))
    });
    if let Some(tokens) = custom {
        choices.push((format!("{} tokens (custom)", crate::text_util::thousands(tokens)), Some(tokens)));
    }
    if current.is_none() {
        choices.insert(0, ("Basalt's default".to_string(), None));
    }
    let index = choices.iter().position(|(_, choice)| *choice == current).unwrap_or(0);
    (choices, index)
}

/// A pack's header and section table: they lie in its first 64 KiB (Basalt's src/core/model_file.h, versions 2 and 3).
pub const PACK_HEAD_BYTES: usize = 64 << 10;
const PACK_MAGIC: &[u8] = b"BASALTMF";
const PACK_HEADER: usize = 64;
const PACK_SECTION: usize = 128;
/// The section the vision encoder is in: without it Basalt refuses to start with --vision.
const VISION_SECTION: &[u8] = b"vision/mmproj";

/// Whether a pack can read pictures, from its first [`PACK_HEAD_BYTES`]. None: not a layout known here.
pub fn pack_has_vision(head: &[u8]) -> Option<bool> {
    let u32_at = |at: usize| Some(u32::from_le_bytes(head.get(at..at + 4)?.try_into().ok()?));
    if !head.starts_with(PACK_MAGIC) || !matches!(u32_at(8)?, 2 | 3) {
        return None;
    }
    let len = usize::try_from(u32_at(12)?).ok()?.checked_mul(PACK_SECTION)?;
    let table = head.get(PACK_HEADER..PACK_HEADER.checked_add(len)?)?;
    // name (64 bytes, NUL-padded), offset (8), bytes (8), ...; an empty section counts as absent, as in Basalt
    Some(table.as_chunks::<PACK_SECTION>().0.iter().any(|s| {
        s[..64].split(|b| *b == 0).next() == Some(VISION_SECTION) && s[72..80].iter().any(|b| *b != 0)
    }))
}

/// The vision mode the arguments set ("dynamic", "cpu", a GPU number), or None when it is off.
pub fn vision_of(args: &[String]) -> Option<String> {
    // `--vision` alone (argparse's const "") means on with the engine's own choice
    let mut out = None;
    for (i, tok) in args.iter().enumerate() {
        if tok == VISION_FLAG {
            let next = args.get(i + 1).filter(|n| !n.starts_with("--"));
            out = Some(next.cloned().unwrap_or_default());
        } else if let Some(v) = tok.strip_prefix("--vision=") {
            out = Some(v.to_string());
        }
    }
    out.filter(|m| !m.eq_ignore_ascii_case("off"))
}

pub fn spec_of(args: &[String]) -> Option<i64> {
    let v = option_value(args, &[SPEC_FLAG])?;
    py_strip(&v).parse::<i64>().ok().filter(|n| *n >= 0)
}

pub fn with_port(args: &[String], port: u16) -> Vec<String> {
    with_option(args, &[PORT_FLAG], Some(&port.to_string()))
}

pub fn with_context(args: &[String], tokens: Option<i64>) -> Vec<String> {
    let v = tokens.filter(|t| *t > 0).map(|t| t.to_string());
    with_option(args, &[CTX_FLAG], v.as_deref())
}

/// Vision on (a mode already set stays; else [`VISION_ON`]) or off (the flag removed: Basalt's default is off).
pub fn with_vision(args: &[String], on: bool) -> Vec<String> {
    let keep = vision_of(args).filter(|m| !m.is_empty());
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let tok = &args[i];
        if tok == VISION_FLAG {
            let takes = args.get(i + 1).is_some_and(|n| !n.starts_with("--"));
            i += if takes { 2 } else { 1 };
            continue;
        }
        if tok.starts_with("--vision=") {
            i += 1;
            continue;
        }
        out.push(tok.clone());
        i += 1;
    }
    if on {
        out.push(VISION_FLAG.into());
        out.push(keep.unwrap_or_else(|| VISION_ON.into()));
    }
    out
}

pub fn with_spec(args: &[String], spec: Option<i64>) -> Vec<String> {
    let v = spec.filter(|n| *n >= 0).map(|n| n.to_string());
    with_option(args, &[SPEC_FLAG], v.as_deref())
}

/// The [`MEMORY_SETUPS`] entry the arguments match, or None: another mix of the three flags (custom).
pub fn memory_setup_of(args: &[String]) -> Option<usize> {
    // a flag without a whole number after it matches no setup, not "flag missing"
    let read = |flag: &str| match option_value(args, &[flag]) {
        None if args.iter().any(|a| flag_name(a) == flag) => Err(()),
        None => Ok(None),
        Some(v) => py_strip(&v).parse::<i64>().map(Some).map_err(|_| ()),
    };
    let now = (read(SPEC_FLAG).ok()?, read(RESERVE_FLAG).ok()?, read(RAM_RESERVE_FLAG).ok()?);
    MEMORY_SETUPS.iter().position(|m| (m.spec, m.vram_mib, m.ram_mib) == now)
}

/// The arguments with one Memory setup's three flags; everything else as it was.
pub fn with_memory_setup(args: &[String], m: &MemorySetup) -> Vec<String> {
    let text = |n: Option<i64>| n.map(|n| n.to_string());
    let out = with_spec(args, m.spec);
    let out = with_option(&out, &[RESERVE_FLAG], text(m.vram_mib).as_deref());
    with_option(&out, &[RAM_RESERVE_FLAG], text(m.ram_mib).as_deref())
}

/// The arguments with the pack set to `pack` (the first bare word after `serve`; a `--model` goes).
pub fn with_pack(args: &[String], pack: &str) -> Vec<String> {
    let rest = strip_pack(args);
    let mut out = vec![SUBCOMMAND.to_string(), pack.to_string()];
    out.extend(rest);
    out
}

/// The arguments after `serve` and the pack (a `--model FILE` anywhere is dropped too).
fn strip_pack(args: &[String]) -> Vec<String> {
    let mut toks: Vec<String> = args.to_vec();
    if toks.first().is_some_and(|a| a.eq_ignore_ascii_case(SUBCOMMAND)) {
        toks.remove(0);
        if toks.first().is_some_and(|a| !a.starts_with('-')) {
            toks.remove(0);
        }
    }
    with_option(&toks, &[MODEL_FLAG], None)
}

/// The arguments of a first set-up for `pack` on `port`: loopback only, 32K context, the guide's cache size.
pub fn first_setup(pack: &str, port: u16) -> Vec<String> {
    [SUBCOMMAND, pack, HOST_FLAG, "127.0.0.1", PORT_FLAG, &port.to_string(), CTX_FLAG, &DEFAULT_CONTEXT.to_string(),
     "--conversation-cache-mib", DEFAULT_CACHE_MIB]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

/// What Settings shows as "Extra arguments": everything but `serve`, the pack and the [`MANAGED`] flags.
pub fn extra_of(args: &[String]) -> Vec<String> {
    let mut toks = strip_pack(args);
    for f in MANAGED {
        toks = if f == VISION_FLAG { with_vision(&toks, false) } else { with_option(&toks, &[f], None) };
    }
    toks
}

/// The arguments with their extra part replaced by `extra` (the managed flags and the pack kept).
pub fn with_extra(args: &[String], extra: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if let Some(p) = pack_of(args) {
        out.push(SUBCOMMAND.into());
        out.push(p);
    } else {
        out.push(SUBCOMMAND.into());
    }
    let rest = strip_pack(args);
    let mut i = 0;
    while i < rest.len() {
        let name = flag_name(&rest[i]);
        if MANAGED.contains(&name) {
            out.push(rest[i].clone());
            let joined = rest[i].contains('=');
            let takes = !joined && rest.get(i + 1).is_some_and(|n| !n.starts_with("--"));
            if takes {
                out.push(rest[i + 1].clone());
                i += 1;
            }
        }
        i += 1;
    }
    out.extend(extra.iter().cloned());
    out
}

/// Why typed extra arguments cannot be kept: a flag Settings owns, or one Agent Start refuses. None: fine.
pub fn extra_problem(extra: &[String]) -> Option<String> {
    for tok in extra {
        let name = flag_name(tok);
        if MANAGED.contains(&name) {
            let place = match name {
                PORT_FLAG => "the Port choice",
                CTX_FLAG => "the Context choice",
                VISION_FLAG => "the Vision switch",
                SPEC_FLAG => "the Speculative decoding choice",
                RESERVE_FLAG => "the Memory setup choice",
                MODEL_FLAG => "Model… (the pack)",
                _ => "Settings (Agent Start reaches Basalt on 127.0.0.1)",
            };
            return Some(format!("Use {place} for {name}"));
        }
        if let Some((_, why)) = REFUSED.iter().find(|(f, _)| *f == name) {
            return Some((*why).to_string());
        }
        if name.eq_ignore_ascii_case(SUBCOMMAND) || name.to_lowercase().ends_with(PACK_EXT) {
            return Some("The pack is chosen in Model… · leave it out of the extra arguments".into());
        }
    }
    None
}

/// A pack's display name: its file name without `.basalt`.
pub fn pack_label(path: &str) -> String {
    let base = ntpath::basename(path.trim_matches('"'));
    match base.len().checked_sub(PACK_EXT.len()) {
        Some(cut) if base.to_lowercase().ends_with(PACK_EXT) && cut > 0 => base[..cut].to_string(),
        _ => base,
    }
}

/// The install's root folder: basalt.exe lives in `<root>\bin` (`basalt serve` runs from the folder above it).
pub fn install_root(program: &str) -> String {
    let bin = ntpath::dirname(program);
    if ntpath::basename(&bin).eq_ignore_ascii_case("bin") { ntpath::dirname(&bin) } else { bin }
}

/// launch_cmd as text (a non-list counts as empty).
pub fn launch_cmd(cfg: &PyValue) -> Vec<String> {
    crate::llama_models::launch_cmd(cfg)
}

/// launch_cmd[0] when it is an absolute path to a file named basalt.exe.
pub fn configured_program(cfg: &PyValue) -> Option<String> {
    let cmd = launch_cmd(cfg);
    let prog = py_strip(cmd.first()?).trim_matches('"').to_string();
    (ntpath::basename(&prog).eq_ignore_ascii_case(SERVER_EXE) && ntpath::isabs(&prog)).then_some(prog)
}

/// Every .basalt file the settings start Basalt with: named in launch_cmd, in use or parked in any engine profile.
pub fn packs_in_settings(cfg: &PyValue) -> Vec<String> {
    let mut cmds = vec![launch_cmd(cfg)];
    if let Some(PyValue::Dict(profiles)) = cfg.get(crate::engine_profiles::PROFILES_KEY) {
        cmds.extend(profiles.iter().map(|(_, p)| launch_cmd(p)));
    }
    cmds.into_iter()
        .flatten()
        .map(|a| {
            let v = if a.starts_with('-') { a.split_once('=').map_or("", |(_, v)| v) } else { a.as_str() };
            v.trim().trim_matches('"').to_string()
        })
        .filter(|a| a.to_lowercase().ends_with(PACK_EXT))
        .collect()
}

/// The configured arguments after basalt.exe (none when no basalt.exe is set).
pub fn configured_args(cfg: &PyValue) -> Vec<String> {
    if configured_program(cfg).is_some() { launch_cmd(cfg)[1..].to_vec() } else { Vec::new() }
}

/// The launch written into config.json: launch_cmd and launch_cwd; `port` and `endpoint_url` from one --port;
/// `model_name` from the pack; the ready wait raised to [`READY_TIMEOUT_S`] when it is shorter (this engine's own
/// value: engine_profiles::switch_own parks it with the engine). Nothing else is touched.
pub fn apply_launch(cfg: &mut PyValue, program: &str, args: &[String]) {
    let mut cmd = vec![PyValue::Str(program.to_string())];
    cmd.extend(args.iter().cloned().map(PyValue::Str));
    cfg.set("launch_cmd", PyValue::List(cmd));
    cfg.set("launch_cwd", PyValue::Str(install_root(program)));
    let ports = values(args, PORT_FLAG);
    if ports.len() == 1
        && let Some(port) = port_value(ports[0].as_deref())
    {
        cfg.set("port", PyValue::Int(port.to_string()));
        cfg.set("endpoint_url", PyValue::Str(format!("http://127.0.0.1:{port}/v1")));
    }
    if let Some(p) = pack_of(args) {
        cfg.set("model_name", PyValue::Str(pack_label(&p)));
    }
    let wait = match cfg.get("ready_timeout_s") {
        Some(PyValue::Int(n)) => n.parse::<i64>().ok(),
        Some(PyValue::Float(f)) if f.is_finite() => Some(*f as i64),
        _ => None,
    };
    if wait.is_none_or(|w| w < READY_TIMEOUT_S) {
        cfg.set("ready_timeout_s", PyValue::Int(READY_TIMEOUT_S.to_string()));
    }
}

/// The config already starts exactly this program with these arguments.
pub fn same_launch(cfg: &PyValue, program: &str, args: &[String]) -> bool {
    configured_program(cfg).is_some_and(|p| ntpath::normcase(&p) == ntpath::normcase(program))
        && configured_args(cfg) == args
}

#[cfg(test)]
mod tests;
