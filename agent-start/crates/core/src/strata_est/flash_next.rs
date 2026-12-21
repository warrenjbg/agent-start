//! Strata's memory rules for Qwen3.8 Flash-Next (Swift too) in the IQ3 sizes: the card by `slack_mib()` and
//! `needed_mib()` in strata_control/vram_fit.py, the RAM by the experts' size in setup.py's MODELS (Strata Control
//! 0.1.85), for one NVIDIA card and one request at a time. Copyright (c) 2026 Niko1221 and the Strata contributors,
//! MIT (the notice is in strata_est.rs). The recorded answers of the Python rules are the test.
//!
//! Strata's list for choosing a model (gpu_fit.py) takes the experts on the card off the RAM need. The engine does
//! not: its log asks for RAM for all of them ("the expert arena needs 46.84 GiB"), so all are counted here.

/// A size: the part of its file name that tells it, and the RAM its experts fill, in GB (setup.py `arena_gb`).
pub const SIZES: [(&str, f64); 2] = [("IQ3_XXS", 42.9), ("IQ3_S", 50.3)];

/// What the engine takes of an NVIDIA card before the conversation and the expert cache, with the draft layer.
const BASE_MIB: f64 = 4990.0;
const GAP_MIB: f64 = 250.0;
const HEAD_MIB: f64 = 110.0;
const SESSION_FIXED_MIB: f64 = 121.0;
const KV_MEASURED_FACTOR: f64 = 1.054;
const KV_LAYERS: f64 = 13.0;
const KV_RESIDENT_MIN: i64 = 4096;
const STREAM_EXTRA_BYTES: f64 = 1400.0;
const PROMPT_BASE_MIB: f64 = 170.0;
const PROMPT_PER_TOKEN_MIB: f64 = 0.66;
const AUTO_CHUNK: f64 = 2048.0;
/// the engine's own minimum (one cache slot) and the estimate's margin
pub const NEEDED_MIB: f64 = 2.22 + 64.0;

/// The drafter's part of the base: with the draft layer, or none.
fn drafter_mib(mtp: bool) -> f64 {
    if mtp { 0.0 } else { -835.0 }
}

/// Bytes of K/V memory per token and layer; None: a format the rule has no figure for.
fn layer_bytes(kv: &str) -> Option<f64> {
    Some(match kv {
        "fp16" => 2112.0,
        "int8" => 1056.0,
        "q4_0" => 576.0,
        "k8v4" => 816.0,
        _ => return None,
    })
}

/// Bytes of K/V memory per token.
pub fn kv_bytes(kv: &str) -> Option<f64> {
    layer_bytes(kv).map(|b| b * KV_LAYERS)
}

fn session_mib(ctx: i64, kv: &str, kv_resident: i64) -> f64 {
    let kv = layer_bytes(kv).unwrap_or(1056.0); // the rule's own fallback
    let held = |cells: i64| SESSION_FIXED_MIB + cells as f64 * KV_LAYERS * kv * KV_MEASURED_FACTOR / 1_048_576.0;
    let cells = kv_resident.max(KV_RESIDENT_MIN);
    if kv_resident > 0 && kv_resident < ctx && cells < ctx {
        held(cells) + ctx as f64 * STREAM_EXTRA_BYTES / 1_048_576.0
    } else {
        held(ctx)
    }
}

pub struct Start<'a> {
    pub ctx: i64,
    pub kv: &'a str,
    pub kv_resident: i64,
    pub reserve_mib: i64,
    /// `--prefill`: a number of tokens, or "auto"
    pub prefill: &'a str,
    pub mtp: bool,
}

/// MiB of the card that hold everything but the expert cache.
pub fn before_cache_mib(s: &Start) -> f64 {
    let chunk = s.prefill.trim().parse::<f64>().map_or(AUTO_CHUNK, |n| n.max(1.0));
    GAP_MIB + BASE_MIB + drafter_mib(s.mtp) + session_mib(s.ctx, s.kv, s.kv_resident) + HEAD_MIB
        + s.reserve_mib.max(0) as f64
        + PROMPT_BASE_MIB
        + PROMPT_PER_TOKEN_MIB * chunk
}

/// `slack_mib()`: what is left of `vram` GiB for the expert cache.
pub fn slack_mib(s: &Start, vram: f64) -> f64 {
    vram * 1024.0 - before_cache_mib(s)
}
