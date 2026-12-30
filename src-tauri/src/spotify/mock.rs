//! Fake Spotify for developing the skin without Spotify running (`JUKEBOX_MOCK=1`).

use super::{Provider, Sink};
use crate::state::{Cmd, SpotifyState};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const TRACKS: [(&str, &str, &str, f64); 4] = [
    ("Blueberry Eyes", "MAX", "Colour Vision", 214000.0),
    ("Dragostea Din Tei", "O-Zone", "DiscO-Zone", 213000.0),
    ("Apartment", "TogetherEffect", "Apartment", 187000.0),
    ("Sideways", "Your Neighbors", "Sideways", 172000.0),
];

struct Inner {
    i: usize,
    playing: bool,
    pos: f64,
    volume: f64,
    sink: Option<Sink>,
    stopped: bool,
}

pub struct Mock(Arc<Mutex<Inner>>);

pub fn create() -> Mock {
    Mock(Arc::new(Mutex::new(Inner { i: 0, playing: true, pos: 38000.0, volume: 0.6, sink: None, stopped: false })))
}

/// For platforms with no Spotify bridge: report "not running" once and stay quiet.
#[allow(dead_code)]
pub fn none() -> impl Provider {
    struct Nothing;
    impl Provider for Nothing {
        fn start(&self, sink: Sink) {
            sink(SpotifyState::off());
        }
        fn stop(&self) {}
        fn control(&self, _: Cmd) {}
        fn set_volume(&self, _: f64) {}
    }
    Nothing
}

fn snapshot(s: &Inner) -> SpotifyState {
    let (title, artist, album, dur) = TRACKS[s.i];
    SpotifyState {
        running: true,
        status: if s.playing { "playing" } else { "paused" }.into(),
        title: title.into(),
        artist: artist.into(),
        album: album.into(),
        duration_ms: dur,
        position_ms: s.pos,
        volume: Some(s.volume),
        ..SpotifyState::off()
    }
}

fn emit(inner: &Arc<Mutex<Inner>>) {
    let (sink, state) = {
        let g = inner.lock().unwrap();
        (g.sink.clone(), snapshot(&g))
    };
    if let Some(f) = sink {
        f(state);
    }
}

impl Provider for Mock {
    fn start(&self, sink: Sink) {
        {
            let mut g = self.0.lock().unwrap();
            g.sink = Some(sink);
            g.stopped = false;
        }
        emit(&self.0);
        let inner = self.0.clone();
        tauri::async_runtime::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                {
                    let mut g = inner.lock().unwrap();
                    if g.stopped {
                        return;
                    }
                    if g.playing {
                        g.pos += 1000.0;
                    }
                    if g.pos >= TRACKS[g.i].3 {
                        g.i = (g.i + 1) % TRACKS.len();
                        g.pos = 0.0;
                    }
                }
                emit(&inner);
            }
        });
    }

    fn stop(&self) {
        self.0.lock().unwrap().stopped = true;
    }

    fn control(&self, cmd: Cmd) {
        {
            let mut g = self.0.lock().unwrap();
            match cmd {
                Cmd::Toggle => g.playing = !g.playing,
                Cmd::Next => {
                    g.i = (g.i + 1) % TRACKS.len();
                    g.pos = 0.0;
                }
                Cmd::Prev => {
                    g.i = (g.i + TRACKS.len() - 1) % TRACKS.len();
                    g.pos = 0.0;
                }
                Cmd::Focus => {
                    // The Spotify button does the real thing even in mock mode, so it can be tried without playing music.
                    #[cfg(target_os = "macos")]
                    tauri::async_runtime::spawn(super::mac::focus());
                    return;
                }
            }
        }
        emit(&self.0);
    }

    fn set_volume(&self, v: f64) {
        self.0.lock().unwrap().volume = v.clamp(0.0, 1.0);
        emit(&self.0);
    }
}

#[test]
fn playback_controls_report_changes_while_paused() {
    let player = create();
    let (tx, rx) = std::sync::mpsc::channel();
    player.0.lock().unwrap().sink = Some(Arc::new(move |s| tx.send(s).unwrap()));
    player.control(Cmd::Toggle);
    let paused = rx.try_recv().unwrap();
    assert_eq!(paused.status, "paused");
    player.control(Cmd::Prev);
    let last = rx.try_recv().unwrap();
    assert_eq!(last.title, TRACKS.last().unwrap().0);
    assert_eq!(last.position_ms, 0.0);
    player.control(Cmd::Next);
    assert_eq!(rx.try_recv().unwrap().title, paused.title);
    for (input, expected) in [(-1.0, 0.0), (0.42, 0.42), (2.0, 1.0)] {
        player.set_volume(input);
        assert_eq!(rx.try_recv().unwrap().volume, Some(expected));
    }
    player.control(Cmd::Toggle);
    assert_eq!(rx.try_recv().unwrap().status, "playing");
}
