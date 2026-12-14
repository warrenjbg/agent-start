//! Pure logic of Agent Start (no Windows calls, no I/O). Each module is a port of the Python module of the same
//! name, with its checks ported alongside.

#[cfg(test)]
mod golden;
pub mod load_progress;
pub mod text_util;
