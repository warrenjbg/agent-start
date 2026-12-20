//! Strata's memory rule for Qwen4 35B A3B from Unsloth's GGUF files: `gguf_plan()` in strata_control/qwen4_fit.py
//! (Strata Control 0.1.85), for one NVIDIA card. Copyright (c) 2026 Niko1221 and the Strata contributors, MIT (the
//! notice is in strata_est.rs). The recorded answers of the Python rule are the test.

use crate::fit_answer::GIB;

pub const DEFAULT_CONTEXT: i64 = 131_072;
/// the draft layer's runtime on the card
const MTP_BYTES: f64 = 923.0 * 1024.0 * 1024.0;
const GDN_STATE_BYTES: f64 = (30 * 32 * 128 * 128 * 4) as f64;
const INDEXER_BYTES_PER_TOKEN: f64 = 1280.0;
const WORK_GIB: f64 = 1.5;
/// the system's own RAM in Strata's rule, which counts from the PC's whole RAM
pub const OS_RESERVE_GIB: f64 = 6.0;

/// A quant: the part of its file name that tells it, the bytes of shard 1 (the model) and of its lookup table.
pub struct Quant {
    pub name: &'static str,
    trunk: f64,
    ple: f64,
}

pub const QUANTS: [Quant; 3] = [
    Quant { name: "UD-Q4_K_XL", trunk: 24_719_106_144.0, ple: 11_520_258_240.0 },
    Quant { name: "UD-Q6_K_XL", trunk: 30_450_999_392.0, ple: 21_760_487_616.0 },
    Quant { name: "UD-Q8_K_XL", trunk: 40_530_169_952.0, ple: 21_760_487_616.0 },
];

/// Bytes of K/V memory per token; None: a format this rule has no figure for.
pub fn kv_bytes(kv: &str) -> Option<f64> {
    Some(match kv {
        "fp16" => 20_480.0,
        "int8" | "fp8" => 10_560.0,
        "k8v4" => 8_160.0,
        "q4_0" => 5_760.0,
        _ => return None,
    })
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Plan {
    /// GiB to hold all of it on the card, and what goes to RAM with this card: the lookup table and the spill
    pub vram_all: f64,
    pub spill: f64,
    pub ple: f64,
}

impl Plan {
    /// Strata's own RAM figure (with the system's 6 GiB).
    pub fn ram_need(&self) -> f64 {
        self.ple + self.spill + OS_RESERVE_GIB
    }
}

/// `gguf_plan()` for `vram` GiB on the card.
pub fn plan(q: &Quant, vram: f64, ctx: i64, kv: &str, mtp: bool) -> Option<Plan> {
    let kv_gib = (ctx as f64 * (kv_bytes(kv)? + INDEXER_BYTES_PER_TOKEN) + GDN_STATE_BYTES) / GIB;
    let vram_all = (q.trunk + if mtp { MTP_BYTES } else { 0.0 }) / GIB + kv_gib + WORK_GIB;
    Some(Plan { vram_all, spill: (vram_all - vram).max(0.0), ple: q.ple / GIB })
}
