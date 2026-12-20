//! Strata's memory rules for NemoChonk Nano 95B: `plan()` in strata_control/nemochonk_fit.py with the constants of
//! nemochonk_family.py (Strata Control 0.1.85), for one NVIDIA card. Copyright (c) 2026 Niko1221 and the Strata
//! contributors, MIT (the notice is in strata_est.rs). The recorded answers of the Python rule are the test.

use crate::fit_answer::GIB;

const TRUNK_GIB: f64 = 4.95;
const SECTION2_GIB: f64 = 0.10;
const GDP_SLOT_GIB: f64 = 15.09 / 1024.0;
const DMTP5_VRAM_GIB: f64 = 300.0 / 1024.0;
const ACT_SCRATCH_GIB: f64 = 0.25;
const ENGINE_VRAM_MARGIN_GIB: f64 = 0.375;
const DSA_LAYERS: f64 = 8.0;
/// bytes per token and layer of the default K/V format (bf16); the pack engine has no flag for another
const KV_LAYER_BYTES: f64 = 1152.0;
pub const DEFAULT_CONTEXT: i64 = 131_072;
const MIN_CONTEXT: i64 = 4096;
const MAX_CONTEXT: i64 = 1_048_576;
/// from this context on the card holds the K/V memory of the default context at the start, and more on demand
const ELASTIC_ABOVE_CTX: i64 = 262_144;
/// the picture reader's shard (nemochonk_family.FILES)
pub const VISION_GIB: f64 = 1_742_110_720.0 / GIB;
/// a card of this size or more (with 1 GiB of slack) reads pictures itself; a smaller one leaves them to the CPU
const VISION_GPU_MIN_GIB: f64 = 24.0;
const VISION_SLACK_GIB: f64 = 1.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Pictures {
    Off,
    /// in RAM, read by the processor
    Cpu,
    Gpu,
}

/// Where pictures are read when the start does not say ("cpu" / "gpu" / anything else).
pub fn pictures(on: bool, mode: &str, card_gib: f64) -> Pictures {
    match (on, mode.trim().to_ascii_lowercase().as_str()) {
        (false, _) => Pictures::Off,
        (_, "cpu") => Pictures::Cpu,
        (_, "gpu") => Pictures::Gpu,
        _ if card_gib + VISION_SLACK_GIB >= VISION_GPU_MIN_GIB => Pictures::Gpu,
        _ => Pictures::Cpu,
    }
}

/// The routed experts of a model file (it less the trunk and Section 2).
pub fn experts_gib(file_bytes: u64) -> f64 {
    (file_bytes as f64 / GIB - TRUNK_GIB - SECTION2_GIB).max(0.0)
}

fn kv_gib(ctx: i64, dmtp5: bool) -> f64 {
    (DSA_LAYERS + f64::from(u8::from(dmtp5))) * KV_LAYER_BYTES * ctx as f64 / GIB
}

/// The K/V memory the card holds at the start.
pub fn kv_on_card(ctx: i64, dmtp5: bool) -> f64 {
    let ctx = ctx.clamp(MIN_CONTEXT, MAX_CONTEXT);
    let all = kv_gib(ctx, dmtp5);
    if ctx >= ELASTIC_ABOVE_CTX { all.min(kv_gib(ctx.min(DEFAULT_CONTEXT), dmtp5)) } else { all }
}

/// What the card holds whatever the context and the experts.
pub fn fixed_gib(dmtp5: bool, pictures: Pictures) -> f64 {
    TRUNK_GIB + SECTION2_GIB + GDP_SLOT_GIB + ACT_SCRATCH_GIB
        + if dmtp5 { DMTP5_VRAM_GIB } else { 0.0 }
        + if pictures == Pictures::Gpu { VISION_GIB } else { 0.0 }
}

/// How one start is placed: GiB on the card, in RAM and left on the SSD, and what is missing to start at all.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Plan {
    pub experts_vram: f64,
    pub vram_use: f64,
    pub ram_use: f64,
    pub ssd: f64,
    pub short_to_start: f64,
}

pub struct Start {
    pub file_bytes: u64,
    pub ctx: i64,
    pub dmtp5: bool,
    pub pictures: Pictures,
}

/// `plan()`: `vram` GiB on the card, `free_ram` GiB free, of which `keep` stay free.
pub fn plan(s: &Start, vram: f64, free_ram: f64, keep: f64) -> Plan {
    let experts = experts_gib(s.file_bytes);
    let fixed = fixed_gib(s.dmtp5, s.pictures);
    let vision_ram = if s.pictures == Pictures::Cpu { VISION_GIB } else { 0.0 };
    let per_fixed = fixed + kv_on_card(s.ctx, s.dmtp5);
    let experts_vram = (vram - per_fixed - ENGINE_VRAM_MARGIN_GIB).min(experts).max(0.0);
    let pinned = (free_ram - keep - vision_ram).max(0.0);
    let rest = experts - experts_vram;
    let in_ram = rest.min(pinned);
    let floor = fixed + kv_gib(MIN_CONTEXT, s.dmtp5) + 0.05;
    Plan {
        experts_vram,
        vram_use: vram.min(per_fixed) + experts_vram,
        ram_use: in_ram + vision_ram,
        ssd: (rest - in_ram).max(0.0),
        short_to_start: if vram < floor { floor - vram } else { 0.0 },
    }
}
