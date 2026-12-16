//! The engine block's read-only hints: the fit badge before a start (core::fit_badge on what fit_read read) and,
//! for a Strata start that landed in Low-RAM mode, why and the fix the engine log names.

use agent_start_core::engine_log;
use agent_start_core::fit_badge::Fit;

use super::{EngineCtl, Ui};
use crate::fit_read::{self, Source};

impl EngineCtl {
    /// The badge for one model (Models' picker rows too): its needs as read so far against the RAM free now (plus
    /// the engine's own while it serves: a switch stops it first), the card's free memory and, while off, what
    /// closing apps could free. None until its files were read.
    pub fn fit_for(&self, src: &Source) -> Option<Fit> {
        let need = self.fits.get(src)?;
        let avail = self.pc.avail_mb()? + if self.ui == Ui::Serving { self.engine_mb } else { 0.0 };
        let vram_free = (*self.vram_now.lock().unwrap()).map(|(_, used, total)| (total - used).max(0.0));
        let closable = self.closable_mb.filter(|_| self.ui == Ui::Idle);
        Some(need.fit(avail, vram_free, closable))
    }

    /// Turn on may skip the close-apps list: the configured model's badge is a sure "Fits" (Strata: its log
    /// measured the load and the margin is kept; llama.cpp: RAM and the card's free memory together) for the RAM
    /// free now, and the scan's RAM plan (when there is one) agrees that it fits without closing anything. Unknown
    /// is never sure.
    pub fn surely_fits(&self, plan: Option<&agent_start_core::ram_plan::RamPlan>) -> bool {
        self.surely_fits_when(plan.map(|p| p.enough_now))
    }

    /// surely_fits on what the plan said alone: was there enough RAM free now (None: no plan).
    fn surely_fits_when(&self, enough_now: Option<bool>) -> bool {
        enough_now.unwrap_or(true)
            && fit_read::source_of(&self.cfg).and_then(|s| self.fit_for(&s)) == Some(Fit::Fits)
    }

    /// The start flow's rule for the close-apps list: skipped (nothing closed) when "Ask which apps to close" is
    /// off and the model surely fits.
    pub fn sweep_skipped(&self, plan: Option<&agent_start_core::ram_plan::RamPlan>) -> bool {
        self.skip_sweep_fits && self.surely_fits(plan)
    }

    /// sweep_skipped on what the plan said alone (the preview keeps only that).
    #[cfg(test)]
    fn sweep_skipped_when(&self, enough_now: Option<bool>) -> bool {
        self.skip_sweep_fits && self.surely_fits_when(enough_now)
    }

    /// While off: the apps Turn on will offer to close first, as the last preview scan found them; None when it
    /// closes nothing (no app could close, or the list is skipped because the model fits). The window no longer
    /// shows this (the close-apps list opens at Turn on); kept for the test that the preview and the start agree.
    #[cfg(test)]
    pub fn turn_on_closes(&self) -> Option<&super::PreviewApps> {
        self.preview_apps.as_ref().filter(|p| !p.apps.is_empty() && !self.sweep_skipped_when(p.enough_now))
    }

    /// The fit while off or preparing a start (nothing over an error, a crash or a missing set-up).
    pub fn fit_badge(&self) -> Option<Fit> {
        if !matches!(self.ui, Ui::Idle | Ui::Preparing)
            || self.setup_error.is_some() || self.failed.is_some() || self.crashed.is_some() {
            return None;
        }
        self.fit_for(&fit_read::source_of(&self.cfg)?)
    }

    /// Under "Reading from SSD (slower)": why (the engine log's words) and the fix it names, as text.
    pub fn slow_why(&self) -> (Option<String>, Option<String>) {
        if self.low_ram_line().is_none() {
            return (None, None);
        }
        self.load.report().map(|r| engine_log::slow_reason(&r)).unwrap_or((None, None))
    }

    /// The VRAM bar's figures from the engine log, while it serves: the expert cache (GiB) and the reserve it keeps
    /// free (MiB). Read only; (None, None) when off or when the log has not said.
    pub fn vram_parts(&self) -> (Option<f64>, Option<f64>) {
        if self.ui != Ui::Serving {
            return (None, None);
        }
        self.load.report().map_or((None, None), |r| (r.gpu_cache_gib, r.vram_reserve_mib))
    }
}
