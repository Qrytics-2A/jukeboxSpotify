//! A single MTA worker owns the Windows media and audio session objects.
//! Only typed controls cross the channel. No script, shell or temporary file.
use super::{Provider, Sink};
use crate::state::{Cmd, SpotifyState};
use std::{
    sync::{mpsc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use windows::{
    core::{Interface, Result, HSTRING},
    Foundation::Uri,
    Media::Control::{
        GlobalSystemMediaTransportControlsSession as Session,
        GlobalSystemMediaTransportControlsSessionManager as Manager,
        GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
    },
    System::Launcher,
    Win32::{
        Foundation::CloseHandle,
        Media::Audio::*,
        System::{
            Com::{CoCreateInstance, CLSCTX_ALL},
            Diagnostics::ToolHelp::*,
            WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED},
        },
    },
};

#[derive(Debug, PartialEq, Clone, Copy)]
enum Request {
    Control(Cmd),
    Volume(f32),
}
pub struct Win {
    sender: Mutex<Option<mpsc::Sender<Request>>>,
}
pub fn create() -> Win {
    Win {
        sender: Mutex::new(None),
    }
}
impl Win {
    fn send(&self, r: Request) {
        if let Some(tx) = self.sender.lock().unwrap().as_ref() {
            let _ = tx.send(r);
        }
    }
}

impl Provider for Win {
    fn start(&self, sink: Sink) {
        let (tx, rx) = mpsc::channel();
        *self.sender.lock().unwrap() = Some(tx);
        std::thread::spawn(move || {
            // SAFETY: this worker owns its apartment for the full lifetime of all COM objects.
            if unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_err() {
                sink(SpotifyState {
                    error: Some("unavailable".into()),
                    ..SpotifyState::off()
                });
                return;
            }
            poll(rx, sink);
            unsafe { RoUninitialize() };
        });
    }
    fn stop(&self) {
        self.sender.lock().unwrap().take();
    }
    fn control(&self, cmd: Cmd) {
        self.send(Request::Control(cmd));
    }
    fn set_volume(&self, v: f64) {
        if v.is_finite() {
            self.send(Request::Volume(v.clamp(0., 1.) as f32));
        }
    }
}

fn spotify_ids() -> Result<Vec<u32>> {
    let mut ids = Vec::new();
    // SAFETY: read only the process names and IDs from this owned snapshot.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)?;
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut ok = Process32FirstW(snapshot, &mut entry);
        while ok.is_ok() {
            let end = entry
                .szExeFile
                .iter()
                .position(|&x| x == 0)
                .unwrap_or(entry.szExeFile.len());
            if String::from_utf16_lossy(&entry.szExeFile[..end]).eq_ignore_ascii_case("Spotify.exe")
            {
                ids.push(entry.th32ProcessID);
            }
            ok = Process32NextW(snapshot, &mut entry);
        }
        CloseHandle(snapshot)?;
    }
    Ok(ids)
}

fn mixer(ids: &[u32]) -> Result<Option<ISimpleAudioVolume>> {
    let mut fallback = None;
    // SAFETY: only live COM interfaces on the initialized worker are used.
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let outputs = devices.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        for i in 0..outputs.GetCount()? {
            let Ok(device) = outputs.Item(i) else {
                continue;
            };
            let Ok(manager) = device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else {
                continue;
            };
            let Ok(list) = manager.GetSessionEnumerator() else {
                continue;
            };
            for j in 0..list.GetCount()? {
                let Ok(control) = list.GetSession(j) else {
                    continue;
                };
                let Ok(detail) = control.cast::<IAudioSessionControl2>() else {
                    continue;
                };
                let Ok(pid) = detail.GetProcessId() else {
                    continue;
                };
                if !ids.contains(&pid) {
                    continue;
                }
                let Ok(volume) = control.cast::<ISimpleAudioVolume>() else {
                    continue;
                };
                match control.GetState() {
                    Ok(state) if state == AudioSessionStateActive => return Ok(Some(volume)),
                    Ok(state) if state == AudioSessionStateInactive && fallback.is_none() => {
                        fallback = Some(volume)
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(fallback)
}

fn level(ids: &[u32], want: Option<f32>) -> Result<Option<f64>> {
    let Some(v) = mixer(ids)? else {
        return Ok(None);
    };
    // SAFETY: volume is scoped to a Spotify PID. Null requests no event context.
    unsafe {
        if let Some(value) = want {
            v.SetMasterVolume(value, std::ptr::null())?;
            if value > 0. {
                v.SetMute(false, std::ptr::null())?;
            }
        }
        Ok(Some(if v.GetMute()?.as_bool() {
            0.
        } else {
            v.GetMasterVolume()? as f64
        }))
    }
}

fn select(manager: &Manager) -> Result<Option<Session>> {
    let mut fallback = None;
    for s in manager.GetSessions()? {
        let Ok(name) = s.SourceAppUserModelId() else {
            continue;
        };
        if !name
            .to_string_lossy()
            .to_ascii_lowercase()
            .contains("spotify")
        {
            continue;
        }
        if s.GetPlaybackInfo().and_then(|p| p.PlaybackStatus()).ok() == Some(Status::Playing) {
            return Ok(Some(s));
        }
        fallback.get_or_insert(s);
    }
    Ok(fallback)
}

fn read(
    manager: &mut Option<Manager>,
    request: Option<Request>,
    out: &mut SpotifyState,
) -> Result<()> {
    let ids = spotify_ids()?;
    out.running = !ids.is_empty();
    out.session = Some(false);
    if !out.running {
        *manager = None;
        return Ok(());
    }
    let want = if let Some(Request::Volume(v)) = request {
        Some(v)
    } else {
        None
    };
    out.volume = level(&ids, want).ok().flatten();
    if manager.is_none() {
        *manager = Some(Manager::RequestAsync()?.join()?);
    }
    let Some(s) = select(manager.as_ref().unwrap())? else {
        return Ok(());
    };
    out.session = Some(true);
    match request {
        Some(Request::Control(Cmd::Toggle)) => {
            s.TryTogglePlayPauseAsync()?.join()?;
        }
        Some(Request::Control(Cmd::Next)) => {
            s.TrySkipNextAsync()?.join()?;
        }
        Some(Request::Control(Cmd::Prev)) => {
            s.TrySkipPreviousAsync()?.join()?;
        }
        _ => {}
    }
    let props = s.TryGetMediaPropertiesAsync()?.join()?;
    out.title = props.Title()?.to_string_lossy();
    out.artist = props.Artist()?.to_string_lossy();
    out.album = props.AlbumTitle()?.to_string_lossy();
    let mut playing = s.GetPlaybackInfo()?.PlaybackStatus()? == Status::Playing;
    if let Ok(t) = s.GetTimelineProperties() {
        out.duration_ms = t.EndTime()?.Duration as f64 / 10000.;
        out.position_ms = t.Position()?.Duration as f64 / 10000.;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as f64;
        let since = now + 11644473600000. - t.LastUpdatedTime()?.UniversalTime as f64 / 10000.;
        if out.duration_ms > 0. && since > 0. && out.position_ms + since > out.duration_ms + 5000. {
            playing = false;
        }
    }
    out.status = if playing { "playing" } else { "paused" }.into();
    Ok(())
}

fn poll(rx: mpsc::Receiver<Request>, sink: Sink) {
    let mut manager = None;
    let mut request = None;
    loop {
        if request == Some(Request::Control(Cmd::Focus)) {
            if let Ok(uri) = Uri::CreateUri(&HSTRING::from("spotify:")) {
                let _ = Launcher::LaunchUriAsync(&uri).and_then(|r| r.join());
            }
        }
        let mut out = SpotifyState::off();
        if read(&mut manager, request, &mut out).is_err() {
            manager = None;
            out.error = Some("unavailable".into());
        }
        sink(out);
        request = match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(r) => Some(r),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
    }
}

#[test]
fn rapid_volume_then_skip_preserves_order() {
    let player = create();
    let (tx, rx) = mpsc::channel();
    *player.sender.lock().unwrap() = Some(tx);
    for n in 0..=100 {
        player.set_volume(n as f64 / 100.);
    }
    player.control(Cmd::Next);
    for n in 0..=100 {
        assert_eq!(rx.try_recv().unwrap(), Request::Volume(n as f32 / 100.));
    }
    assert_eq!(rx.try_recv().unwrap(), Request::Control(Cmd::Next));
}

#[test]
#[ignore = "Requires local Spotify with an active Windows media session"]
fn read_only_session() {
    unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.unwrap();
    let mut state = SpotifyState::off();
    let result = read(&mut None, None, &mut state);
    unsafe { RoUninitialize() };
    result.unwrap();
    assert!(state.running);
    assert_eq!(state.session, Some(true));
    assert!(!state.title.is_empty());
    assert!(state.volume.is_none_or(|v| (0.0..=1.0).contains(&v)));
    println!(
        "Read Spotify metadata. Local mixer present = {}",
        state.volume.is_some()
    );
}
