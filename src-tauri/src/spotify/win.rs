//! Windows provider: a persistent Windows PowerShell process (win-bridge.ps1) that reads Spotify's media session
//! and executes play/pause/skip. Volume comes from the desktop app's audio session (None with nothing local to
//! turn up, hiding the slider). The script is embedded in the binary and rewritten to the temp dir on every launch,
//! so it can never go stale. Rust owns the process: it reads one JSON line per half second, restarts the bridge
//! if it dies, and sends it commands on stdin.

use super::{Provider, Sink};
use crate::log;
use crate::state::{Cmd, SpotifyState};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};

const SCRIPT: &str = include_str!("../../resources/win-bridge.ps1");
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub struct Win {
    stopped: Arc<AtomicBool>,
    stdin: Arc<tokio::sync::Mutex<Option<ChildStdin>>>,
    child: Arc<Mutex<Option<Child>>>,
}

pub fn create() -> Win {
    Win { stopped: Arc::new(AtomicBool::new(false)), stdin: Arc::new(tokio::sync::Mutex::new(None)), child: Arc::new(Mutex::new(None)) }
}

fn script_path() -> std::io::Result<std::path::PathBuf> {
    let dir = std::env::temp_dir().join("jukebox");
    std::fs::create_dir_all(&dir)?;
    let f = dir.join("win-bridge.ps1");
    std::fs::write(&f, SCRIPT)?;
    Ok(f)
}

fn unavailable() -> SpotifyState {
    SpotifyState { error: Some("unavailable".into()), ..SpotifyState::off() }
}

impl Win {
    /// Writes are serialized: a second command waits for the first instead of finding the pipe
    /// taken and dropping its line (a fast volume drag used to lose its final value this way). A failed
    /// write means the bridge is already dead, so the pipe is dropped and the supervisor restarts it.
    fn send(&self, line: String) {
        let stdin = self.stdin.clone();
        tauri::async_runtime::spawn(async move {
            let mut g = stdin.lock().await;
            if let Some(s) = g.as_mut() {
                let ok = s.write_all(format!("{line}\n").as_bytes()).await.is_ok() && s.flush().await.is_ok();
                if !ok {
                    g.take();
                }
            }
        });
    }
}

impl Provider for Win {
    fn start(&self, sink: Sink) {
        self.stopped.store(false, Ordering::SeqCst);
        let (stopped, stdin_slot, child_slot) = (self.stopped.clone(), self.stdin.clone(), self.child.clone());
        tauri::async_runtime::spawn(async move {
            while !stopped.load(Ordering::SeqCst) {
                let file = match script_path() {
                    Ok(f) => f,
                    Err(e) => {
                        log!("powershell bridge: could not write the script {e}");
                        sink(unavailable());
                        tokio::time::sleep(Duration::from_secs(3)).await;
                        continue;
                    }
                };
                let mut cmd = Command::new("powershell.exe");
                cmd.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
                    .arg(&file)
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .kill_on_drop(true)
                    .creation_flags(CREATE_NO_WINDOW);
                let mut child = match cmd.spawn() {
                    Ok(c) => c,
                    Err(e) => {
                        log!("powershell failed to start {e}");
                        sink(unavailable());
                        tokio::time::sleep(Duration::from_secs(3)).await;
                        continue;
                    }
                };
                log!("powershell bridge started pid={:?}", child.id());
                *stdin_slot.lock().await = child.stdin.take();
                let stdout = child.stdout.take();
                let stderr = child.stderr.take();
                *child_slot.lock().unwrap() = Some(child);

                // PowerShell's own errors. Only the first few, so a loop failing every half second cannot flood the log.
                if let Some(e) = stderr {
                    tauri::async_runtime::spawn(async move {
                        let mut lines = BufReader::new(e).lines();
                        let mut n = 0;
                        while let Ok(Some(l)) = lines.next_line().await {
                            let t = l.trim();
                            if t.is_empty() || t == "#< CLIXML" || t.contains("Preparing modules for first use") {
                                continue;
                            }
                            if n < 8 {
                                n += 1;
                                log!("powershell stderr {}", t.chars().take(500).collect::<String>());
                            }
                        }
                    });
                }
                if let Some(o) = stdout {
                    let mut lines = BufReader::new(o).lines();
                    while let Ok(Some(l)) = lines.next_line().await {
                        let l = l.trim();
                        if l.is_empty() {
                            continue;
                        }
                        // A partial or non-JSON line (PowerShell banner noise): ignore it.
                        if let Ok(state) = serde_json::from_str::<SpotifyState>(l) {
                            sink(state);
                        }
                    }
                }
                *stdin_slot.lock().await = None;
                child_slot.lock().unwrap().take();
                log!("powershell bridge exited");
                if stopped.load(Ordering::SeqCst) {
                    return;
                }
                sink(unavailable());
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        });
    }

    fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        // Closing stdin makes the script exit. try_lock: a write in flight keeps the pipe, and the
        // kill below still ends the script; its writer then drops the dead pipe on its own.
        if let Ok(mut g) = self.stdin.try_lock() {
            g.take();
        }
        if let Some(mut c) = self.child.lock().unwrap().take() {
            let _ = c.start_kill();
        }
    }

    fn control(&self, cmd: Cmd) {
        self.send(cmd.word().to_string());
    }

    fn set_volume(&self, v: f64) {
        if v.is_finite() {
            self.send(format!("vol {:.3}", v.clamp(0.0, 1.0)));
        }
    }
}
