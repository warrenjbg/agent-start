//! "Check fit" for a llama.cpp model: the file's own figures (fit_badge::llama_need_gib: weights, K/V cache for the
//! context, an allowance), and, where it may run, llama.cpp's own fit tool (engines::llama_fit), which says whether
//! every layer goes on the card and the largest context for which they would. Pure: the app reads the files and
//! runs the tool through fit_check's gate.

use crate::engines::llama_fit::{FitReport, Largest};
use crate::fit_answer::{Amount, Answer, Source, Verdict};
use crate::fit_badge::{self, Fit};

/// What was found for one model.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Found {
    /// GiB llama-server needs (None: the size could not be read)
    pub need: Option<f64>,
    /// the fit tool's verdict, when it ran
    pub tool: Option<FitReport>,
    pub largest: Option<Largest>,
    /// why the tool did not run ("": it did, or it was not looked for)
    pub no_tool: String,
}

/// The answer, with `ram_free` and `vram_free` GiB free now.
pub fn answer(f: &Found, ram_free: f64, vram_free: Option<f64>) -> Answer {
    let tool_says = f.tool.as_ref().and_then(|t| t.fits);
    let Some(need) = f.need else {
        return Answer::unknown("The model file's size could not be read");
    };
    let card = vram_free.unwrap_or(0.0).max(0.0);
    let in_ram = (need - card).max(0.0);
    let verdict = match tool_says {
        Some(true) => Verdict::Vram,
        // the tool knows the card better than the file's figures: some layers stay in RAM
        Some(false) | None => match fit_badge::llama_fit(Some(need), ram_free, card, None) {
            Fit::Fits if tool_says.is_none() && in_ram <= 0.0 => Verdict::Vram,
            Fit::Fits => Verdict::Ram,
            Fit::Short(gib) => Verdict::Short(gib),
            _ => Verdict::Unknown,
        },
    };
    let mut notes = Vec::new();
    if !f.no_tool.is_empty() {
        notes.push(format!("llama.cpp's fit tool was not asked: {}", f.no_tool));
    } else if f.tool.is_some() && tool_says.is_none() {
        notes.push("llama.cpp's fit tool gave no clear answer".into());
    }
    if let Some(Largest::NoFit) = f.largest {
        notes.push("Not even a small context puts every layer on the card".into());
    }
    let largest = match f.largest {
        Some(Largest::Ok(n)) => Some(n),
        _ => None,
    };
    if let Some(Largest::Full) = f.largest {
        notes.push("The model's whole context fits on the card".into());
    }
    let ram_need = match (verdict, vram_free) {
        (Verdict::Vram, _) => 0.0,
        (_, None) => need,
        _ => in_ram,
    };
    Answer {
        verdict,
        // the card is filled first; when it could not be read, all of the need is shown on both lines
        vram: Amount { need: Some(if vram_free.is_some() { need.min(card) } else { need }), free: vram_free,
                       about: true },
        ram: Amount { need: Some(ram_need), free: Some(ram_free), about: true },
        largest,
        source: if tool_says.is_some() { Source::LlamaTool } else { Source::File },
        notes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(fits: Option<bool>) -> Option<FitReport> {
        Some(FitReport { fits, detail: String::new() })
    }

    #[test]
    fn the_file_alone() {
        let f = Found { need: Some(10.0), ..Found::default() };
        let a = answer(&f, 30.0, Some(12.0));
        assert_eq!((a.verdict, a.source.clone(), a.vram.need, a.ram.need), (Verdict::Vram, Source::File, Some(10.0),
                   Some(0.0)));
        let a = answer(&f, 30.0, Some(6.0));
        assert_eq!((a.verdict, a.vram.need, a.ram.need), (Verdict::Ram, Some(6.0), Some(4.0)));
        let a = answer(&Found { need: Some(40.0), ..f.clone() }, 20.0, Some(8.0));
        assert_eq!(a.verdict, Verdict::Short(12.0));
        // no card read: all of it counts as RAM
        let a = answer(&f, 30.0, None);
        assert_eq!((a.verdict, a.vram.need, a.ram.need), (Verdict::Ram, Some(10.0), Some(10.0)));
        assert_eq!(answer(&Found::default(), 30.0, Some(8.0)).verdict, Verdict::Unknown);
    }

    #[test]
    fn the_tool_wins_over_the_files_figures() {
        let f = Found { need: Some(10.0), tool: tool(Some(false)), largest: Some(Largest::Ok(16384)), ..Found::default() };
        let a = answer(&f, 30.0, Some(12.0));
        assert_eq!((a.verdict, a.source.clone(), a.largest), (Verdict::Ram, Source::LlamaTool, Some(16384)));
        let a = answer(&Found { tool: tool(Some(true)), largest: Some(Largest::Full), ..f.clone() }, 30.0, Some(9.0));
        assert_eq!((a.verdict, a.ram.need), (Verdict::Vram, Some(0.0)));
        assert_eq!(a.notes, ["The model's whole context fits on the card"]);
        let a = answer(&Found { tool: tool(None), ..f.clone() }, 30.0, Some(12.0));
        assert_eq!((a.verdict, a.source.clone()), (Verdict::Vram, Source::File));
        assert_eq!(a.notes[0], "llama.cpp's fit tool gave no clear answer");
        let a = answer(&Found { tool: None, no_tool: "not with -ngl 99".into(), ..f }, 30.0, Some(12.0));
        assert_eq!(a.notes[0], "llama.cpp's fit tool was not asked: not with -ngl 99");
    }
}
