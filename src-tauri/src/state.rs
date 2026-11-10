use serde::{Deserialize, Serialize};

/// What the UI shows. The same shape as `SpotifyState` in `src/types.ts`; field names are camelCase on the wire.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct SpotifyState {
    pub running: bool,
    pub status: String, // "playing" | "paused" | "stopped"
    pub title: String,
    pub artist: String,
    pub album: String,
    pub art_url: Option<String>,
    pub duration_ms: f64,
    pub position_ms: f64,
    /// 0..1, or None when there is no local volume to read.
    pub volume: Option<f64>,
    /// "permission" | "unavailable"
    pub error: Option<String>,
    /// Windows only: what the media session itself said (for the log).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub raw: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub session: Option<bool>,
}

impl Default for SpotifyState {
    fn default() -> Self {
        Self::off()
    }
}

impl SpotifyState {
    pub fn off() -> Self {
        Self {
            running: false,
            status: "stopped".into(),
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            art_url: None,
            duration_ms: 0.0,
            position_ms: 0.0,
            volume: None,
            error: None,
            raw: None,
            session: None,
        }
    }

    /// Everything the UI draws. The playback position is deliberately absent: it changes every second but
    /// nothing draws it, so including it would wake the renderer once a second for no visible change.
    pub fn visible_key(&self) -> String {
        format!(
            "{}|{}|{}|{}|{:?}|{}",
            self.running,
            self.status,
            self.title,
            self.artist,
            self.error,
            self.volume.map(|v| (v * 100.0).round().to_string()).unwrap_or_default()
        )
    }
}

/// Control commands the UI can send.
#[derive(Clone, Copy, Debug)]
pub enum Cmd {
    Toggle,
    Next,
    Prev,
    Focus,
}

impl Cmd {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "toggle" => Some(Self::Toggle),
            "next" => Some(Self::Next),
            "prev" => Some(Self::Prev),
            "focus" => Some(Self::Focus),
            _ => None,
        }
    }
    /// The word the Windows bridge understands on stdin.
    #[allow(dead_code)]
    pub fn word(self) -> &'static str {
        match self {
            Self::Toggle => "toggle",
            Self::Next => "next",
            Self::Prev => "prev",
            Self::Focus => "focus",
        }
    }
}
