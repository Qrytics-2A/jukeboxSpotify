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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A line straight from the Windows PowerShell bridge: camelCase, trailing diagnostics, null volume.
    const BRIDGE_LINE: &str = r#"{"running":true,"status":"playing","title":"Dragostea Din Tei","artist":"O-Zone","album":"DiscO-Zone","artUrl":null,"durationMs":213000.0,"positionMs":42000.0,"volume":null,"error":null,"session":true,"raw":"Playing"}"#;

    #[test]
    fn bridge_line_parses() {
        let s: SpotifyState = serde_json::from_str(BRIDGE_LINE).unwrap();
        assert!(s.running);
        assert_eq!(s.status, "playing");
        assert_eq!(s.title, "Dragostea Din Tei");
        assert_eq!(s.artist, "O-Zone");
        assert_eq!(s.volume, None);
        assert_eq!(s.session, Some(true));
        assert_eq!(s.raw.as_deref(), Some("Playing"));
    }

    #[test]
    fn bridge_volume_parses() {
        let s: SpotifyState = serde_json::from_str(&BRIDGE_LINE.replace("\"volume\":null", "\"volume\":0.6")).unwrap();
        assert_eq!(s.volume, Some(0.6));
    }

    #[test]
    fn visible_key_ignores_position() {
        let mut a: SpotifyState = serde_json::from_str(BRIDGE_LINE).unwrap();
        let mut b = a.clone();
        b.position_ms = 98000.0;
        b.duration_ms = 200000.0;
        assert_eq!(a.visible_key(), b.visible_key());
        a.title = "Other".into();
        assert_ne!(a.visible_key(), b.visible_key());
        b.volume = Some(0.61);
        assert_ne!(a.visible_key(), b.visible_key());
    }

    #[test]
    fn cmd_words_match_bridge() {
        for (word, cmd) in [("toggle", Cmd::Toggle), ("next", Cmd::Next), ("prev", Cmd::Prev), ("focus", Cmd::Focus)] {
            assert_eq!(Cmd::parse(word), Some(cmd));
            assert_eq!(cmd.word(), word);
        }
        assert_eq!(Cmd::parse("vol 0.5"), None);
    }
}
