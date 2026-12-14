//! The one runner of hermes.exe (core::hermes_alias decides what and when): an argv LIST, never a shell; stdin
//! closed; stdout and stderr captured (8 KB kept each); no window; the program's folder as cwd; the app's
//! environment minus LLAMA_* and AGENTSTART_* (nothing added); a time limit after which the child this call started
//! is ended through its own handle (as subprocess.run does), never by name or pid.

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use agent_start_core::hermes_alias::{MAX_OUTPUT_BYTES, RunErr, RunOut, Runner, env_kept};

pub struct WinRunner;

/// Read a pipe to its end on a thread, keeping the first MAX_OUTPUT_BYTES (the rest is drained so hermes never
/// blocks on a full pipe).
fn reader(mut r: impl Read + Send + 'static) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut kept = Vec::new();
        let mut buf = [0u8; 4096];
        while let Ok(n) = r.read(&mut buf) {
            if n == 0 {
                break;
            }
            let room = MAX_OUTPUT_BYTES.saturating_sub(kept.len());
            kept.extend_from_slice(&buf[..n.min(room)]);
        }
        kept
    })
}

impl Runner for WinRunner {
    fn run(&self, argv: &[String], cwd: &str, timeout_s: f64) -> Result<RunOut, RunErr> {
        let (prog, args) = argv.split_first().ok_or_else(|| RunErr::Start("ValueError".into()))?;
        let mut cmd = Command::new(prog);
        cmd.args(args).current_dir(cwd).env_clear().stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        for (k, v) in std::env::vars_os() {
            if env_kept(&k.to_string_lossy()) {
                cmd.env(k, v);
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd.spawn().map_err(|e| {
            RunErr::Start(match e.kind() {
                std::io::ErrorKind::NotFound => "FileNotFoundError",
                std::io::ErrorKind::PermissionDenied => "PermissionError",
                _ => "OSError",
            }
            .into())
        })?;
        let out = reader(child.stdout.take().expect("piped"));
        let err = reader(child.stderr.take().expect("piped"));
        let deadline = Instant::now() + Duration::from_secs_f64(timeout_s.max(0.0));
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break Some(s),
                Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
                _ => break None,
            }
        };
        let Some(status) = status else {
            let _ = child.kill(); // the child this call started, through its own handle
            let _ = child.wait();
            return Err(RunErr::Timeout);
        };
        Ok(RunOut {
            code: status.code().map(i64::from),
            stdout: out.join().unwrap_or_default(),
            stderr: err.join().unwrap_or_default(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_program_starts_nothing() {
        // nothing is started: the program does not exist
        let r = WinRunner.run(&[r"C:\definitely\not\here\hermes.exe".into()], r"C:\", 1.0);
        assert_eq!(r, Err(RunErr::Start("FileNotFoundError".into())));
        assert_eq!(WinRunner.run(&[], r"C:\", 1.0), Err(RunErr::Start("ValueError".into())));
    }
}
