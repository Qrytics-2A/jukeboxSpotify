//! macOS provider: reads and controls the desktop Spotify app through its AppleScript dictionary.
//! No login, API keys or Premium needed. The first call makes macOS ask the user to let Jukebox control
//! Spotify (Automation permission); until they agree, `error: "permission"` is reported.

use super::{Provider, Sink};
use crate::state::{Cmd, SpotifyState};
use crate::log;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::Notify;

const SEP: char = '\u{1f}';

// `application "Spotify" is running` does not launch the app; everything after it only runs once it is.
const READ: &str = r#"
if application "Spotify" is not running then return "off"
tell application "Spotify"
	set pstate to player state as string
	if pstate is "stopped" then return "stopped"
	set trk to current track
	set sep to (ASCII character 31)
	return pstate & sep & (name of trk) & sep & (artist of trk) & sep & (album of trk) & sep & (artwork url of trk) & sep & (duration of trk) & sep & (player position) & sep & (sound volume)
end tell"#;

const SHOWN_JXA: &str = r#"
ObjC.import('CoreGraphics');
var l = ObjC.deepUnwrap(ObjC.castRefToObject($.CGWindowListCopyWindowInfo($.kCGWindowListOptionOnScreenOnly | $.kCGWindowListExcludeDesktopElements, 0)));
l.some(function (w) { return w.kCGWindowOwnerName === 'Spotify' && w.kCGWindowLayer === 0 && w.kCGWindowBounds.Width > 100 && w.kCGWindowBounds.Height > 100; }) ? 'yes' : 'no'"#;

// Minimize every Spotify window to the Dock, like the yellow button. That is UI scripting, which macOS only
// allows once the user has granted Jukebox permission to control System Events; until then it fails.
const MINIMIZE: &str = r#"
tell application "System Events"
	tell process "Spotify"
		repeat with w in windows
			set value of attribute "AXMinimized" of w to true
		end repeat
	end tell
end tell"#;

// The fallback that needs no permission: hide the whole app (Cmd+H).
const HIDE_JXA: &str = r#"
ObjC.import('AppKit');
var a = $.NSRunningApplication.runningApplicationsWithBundleIdentifier('com.spotify.client');
if (a.count > 0) a.objectAtIndex(0).hide;
'ok'"#;

// Bring back a window that was minimized to the Dock (best effort; the caller then raises the app).
const RESTORE: &str = r#"
tell application "System Events"
	tell process "Spotify"
		try
			repeat with w in windows
				if (value of attribute "AXMinimized" of w) is true then set value of attribute "AXMinimized" of w to false
			end repeat
		end try
	end tell
end tell"#;

/// Runs a program and returns (stdout, stderr, success), giving up after `secs`.
async fn run(prog: &str, args: &[&str], secs: u64) -> Result<(String, String, bool), String> {
    let mut c = Command::new(prog);
    c.args(args).kill_on_drop(true);
    match tokio::time::timeout(Duration::from_secs(secs), c.output()).await {
        Ok(Ok(o)) => Ok((
            String::from_utf8_lossy(&o.stdout).into_owned(),
            String::from_utf8_lossy(&o.stderr).into_owned(),
            o.status.success(),
        )),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err("timed out".into()),
    }
}

fn num(s: &str) -> f64 {
    s.trim().replace(',', ".").parse::<f64>().ok().filter(|n| n.is_finite()).unwrap_or(0.0)
}

async fn is_running() -> bool {
    matches!(run("pgrep", &["-x", "Spotify"], 4).await, Ok((_, _, true)))
}

async fn read() -> SpotifyState {
    let mut base = SpotifyState::off();
    base.running = true;
    match run("osascript", &["-e", READ], 4).await {
        Ok((stdout, _, true)) => {
            let out = stdout.trim();
            if out == "off" {
                base.running = false;
                return base;
            }
            if out == "stopped" {
                return base;
            }
            let p: Vec<&str> = out.split(SEP).collect();
            if p.len() < 8 {
                base.error = Some("unavailable".into());
                return base;
            }
            base.status = if p[0] == "playing" { "playing" } else { "paused" }.into();
            base.title = p[1].into();
            base.artist = p[2].into();
            base.album = p[3].into();
            base.art_url = if p[4].starts_with("http") { Some(p[4].into()) } else { None };
            base.duration_ms = num(p[5]);
            base.position_ms = num(p[6]) * 1000.0;
            base.volume = Some((num(p[7]) / 100.0).clamp(0.0, 1.0));
            base
        }
        Ok((_, stderr, false)) => {
            let m = stderr.to_lowercase();
            base.error = Some(if m.contains("-1743") || m.contains("not authorized") || m.contains("not authorised") { "permission" } else { "unavailable" }.into());
            base
        }
        Err(_) => {
            base.error = Some("unavailable".into());
            base
        }
    }
}

pub struct Mac {
    stopped: Arc<AtomicBool>,
    wake: Arc<Notify>,
}

pub fn create() -> Mac {
    Mac { stopped: Arc::new(AtomicBool::new(false)), wake: Arc::new(Notify::new()) }
}

impl Provider for Mac {
    fn start(&self, sink: Sink) {
        let stopped = self.stopped.clone();
        let wake = self.wake.clone();
        stopped.store(false, Ordering::SeqCst);
        tauri::async_runtime::spawn(async move {
            let mut up = false; // last known: is Spotify running
            while !stopped.load(Ordering::SeqCst) {
                let mut next = 2500u64;
                // While Spotify is up, go straight to the one AppleScript call (it reports "off" itself if Spotify
                // quit). Only when it is down is the cheaper pgrep worth spawning. This halves the process spawns.
                if up || is_running().await {
                    let state = read().await;
                    up = state.running;
                    next = if state.status == "playing" { 1000 } else { 2000 };
                    sink(state);
                } else {
                    up = false;
                    sink(SpotifyState::off());
                }
                // Sleep until the next poll, or until a command wakes us for an immediate re-read.
                let _ = tokio::time::timeout(Duration::from_millis(next), wake.notified()).await;
            }
        });
    }

    fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        self.wake.notify_one();
    }

    fn control(&self, cmd: Cmd) {
        let wake = self.wake.clone();
        tauri::async_runtime::spawn(async move {
            if let Cmd::Focus = cmd {
                focus().await;
                return;
            }
            let script = match cmd {
                Cmd::Toggle => "tell application \"Spotify\" to playpause",
                Cmd::Next => "tell application \"Spotify\" to next track",
                Cmd::Prev => "tell application \"Spotify\" to previous track",
                Cmd::Focus => return,
            };
            let _ = run("osascript", &["-e", script], 4).await;
            wake.notify_one();
        });
    }

    fn set_volume(&self, v: f64) {
        let n = (v.clamp(0.0, 1.0) * 100.0).round() as i64;
        tauri::async_runtime::spawn(async move {
            let script = format!("tell application \"Spotify\" to set sound volume to {n}");
            let _ = run("osascript", &["-e", &script], 4).await;
        });
    }
}

/// The Spotify button. Window showing: minimize it. Otherwise bring it back, or launch Spotify.
pub(super) async fn focus() {
    let shown = matches!(run("osascript", &["-l", "JavaScript", "-e", SHOWN_JXA], 4).await, Ok((o, _, true)) if o.trim() == "yes");
    if shown {
        // Prefer a real minimize; if macOS won't let Jukebox script System Events, hide the app instead.
        match run("osascript", &["-e", MINIMIZE], 4).await {
            Ok((_, _, true)) => {
                log!("spotify button: minimized Spotify");
            }
            other => {
                let why = match other {
                    Ok((_, e, _)) => e,
                    Err(e) => e,
                };
                log!("spotify button: minimize refused, hiding instead {}", why.trim().chars().take(200).collect::<String>());
                let _ = run("osascript", &["-l", "JavaScript", "-e", HIDE_JXA], 4).await;
                log!("spotify button: hid Spotify");
            }
        }
        return;
    }
    // Nothing on screen: bring back a minimized or hidden window, or launch Spotify if it was closed.
    let unhide = HIDE_JXA.replace(".hide;", ".unhide;");
    let _ = run("osascript", &["-l", "JavaScript", "-e", &unhide], 4).await;
    let _ = run("osascript", &["-e", RESTORE], 4).await;
    if let Err(e) = run("open", &["-a", "Spotify"], 4).await {
        log!("spotify button: could not open Spotify {}", e);
    }
}
