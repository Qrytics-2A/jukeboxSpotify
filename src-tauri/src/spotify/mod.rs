//! Spotify access lives here, behind one interface: `start(sink)`, `stop()`, `control(..)`, `set_volume(..)`.
//! No Spotify web API / OAuth. The OS is detected at build time.

use crate::state::{Cmd, SpotifyState};
use std::sync::Arc;

#[cfg(target_os = "macos")]
mod mac;
mod mock;
#[cfg(windows)]
mod win;

pub type Sink = Arc<dyn Fn(SpotifyState) + Send + Sync>;

pub trait Provider: Send + Sync {
    fn start(&self, sink: Sink);
    fn stop(&self);
    fn control(&self, cmd: Cmd);
    /// 0..1
    fn set_volume(&self, v: f64);
}

/// Picks the Spotify bridge for the OS this is running on. `JUKEBOX_MOCK=1` fakes Spotify for working on the skin.
pub fn create() -> Arc<dyn Provider> {
    if std::env::var_os("JUKEBOX_MOCK").is_some() {
        return Arc::new(mock::create());
    }
    #[cfg(target_os = "macos")]
    return Arc::new(mac::create());
    #[cfg(windows)]
    return Arc::new(win::create());
    // Linux and others: nothing to read from, so the jukebox simply never opens.
    #[cfg(not(any(target_os = "macos", windows)))]
    return Arc::new(mock::none());
}
