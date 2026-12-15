//! Pure logic of Agent Start (no Windows calls, no I/O). Each module is a port of the Python module of the same
//! name, with its checks ported alongside.

pub mod alias_controller;
pub mod cmdline;
pub mod config_store;
pub mod download_fmt;
pub mod detector;
pub mod engine_profiles;
pub mod engines;
#[cfg(test)]
mod golden;
pub mod engine_log;
pub mod fit_badge;
pub mod fit_check;
pub mod folder_flow;
pub mod fit_watch;
pub mod game_watch;
pub mod hermes_alias;
pub mod hf_download;
pub mod history_view;
pub mod idle_watch;
pub mod launcher_bat;
pub mod llama_finder;
pub mod llama_models;
pub mod load_progress;
pub mod mem_watch;
pub mod metrics_store;
pub mod model_files;
pub mod model_menu;
pub mod ntpath;
pub mod pyjson;
pub mod protocol;
pub mod pyutil;
pub mod ram_breakdown;
pub mod ram_plan;
pub mod resume_watch;
pub mod server_manager;
pub mod strata_trust;
pub mod strata_tuning;
pub mod sweep;
pub mod text_util;
pub mod toasts;
pub mod update_controller;
pub mod update_sig;
pub mod updater;
pub mod usage_history;
pub mod vram_sampler;
pub mod watch_controller;
