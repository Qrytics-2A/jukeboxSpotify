//! Jukebox, in Rust (Tauri 2).
//!
//! The app lives in the tray / menu bar. It watches for Spotify and, while Spotify is running, shows one frameless,
//! fully transparent, always-on-top window that contains nothing but the jukebox: no background, no title bar.
//! Everything around the jukebox is click-through, so the window can be large enough for the panel to pop open
//! without blocking whatever is underneath it.

mod log;
mod spotify;
mod state;

use serde::{Deserialize, Serialize};
use spotify::Provider;
use state::{Cmd, SpotifyState};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, LogicalPosition, Manager, Monitor, RunEvent, WebviewWindow};
use tauri_plugin_autostart::ManagerExt as _;

// Wide enough that neither the cast shadow nor the floating song text is clipped by the window's edge:
// the shadow reaches ~94px past the box at a screen edge (plus ~40px of glow), and the up-to-300px text
// is shifted up to ~135px sideways to stay on screen, so it needs that room beside the box.
const WIDTH: f64 = 560.0;
// The window is mostly empty space around the box: room above for the disc's flight and the song tooltip, and
// BOTTOM_PAD below for the shadow. The box (BOX_MAX px square) is centred, BOTTOM_PAD up from the bottom.
// BOTTOM_PAD must match `.stage { padding-bottom }` in src/App.svelte.
const BOX_MAX: f64 = 200.0; // the box at full size: the default, and the largest it can be
const BOX_MIN_SCALE: f64 = 0.45; // the smallest the user can shrink it to
const BOTTOM_PAD: f64 = 64.0;
const HEIGHT: f64 = 564.0;
const MARGIN: f64 = 16.0;
const INTRO_SECS: u64 = 8;

/// Saved settings (same file and keys as the Electron build, so an upgrade keeps them). `on_top`: keep the jukebox
/// in front of other windows. `open_at_login`: start with the computer.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Prefs {
    on_top: bool,
    open_at_login: bool,
    click_sounds: bool,
    box_scale: f64,
}

impl Default for Prefs {
    fn default() -> Self {
        Self { on_top: true, open_at_login: false, click_sounds: true, box_scale: 1.0 }
    }
}

/// A rectangle in logical (point) coordinates.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Area {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

struct Core {
    prefs: Prefs,
    last: Option<SpotifyState>,
    /// "Show jukebox" from the tray keeps it up without Spotify.
    pinned: bool,
    /// True for a few seconds after a manual launch, so the jukebox shows even before Spotify is open.
    intro: bool,
    intro_gen: u64,
    /// The user pressed the lid's minimize button: stay hidden until the tray icon is clicked.
    minimized: bool,
    drag_from: Option<(f64, f64)>,
    /// Bumped at every drag start, so a drag loop that is still winding down knows it is no longer the current one.
    drag_gen: u64,
}

struct TrayItems {
    on_top: CheckMenuItem<tauri::Wry>,
    pinned: CheckMenuItem<tauri::Wry>,
    login: CheckMenuItem<tauri::Wry>,
}

struct Shared {
    core: Mutex<Core>,
    provider: Arc<dyn Provider>,
    tray: Mutex<Option<TrayItems>>,
    data_dir: PathBuf,
}

// ───────────────────────────── macOS: let the window go anywhere ─────────────────────────────

/// macOS refuses to put a window's top edge above the menu bar (`constrainFrameRect:toScreen:`). This window is 564 px
/// tall with the box near its bottom, so without this the box stops about a third of the way down the screen and can
/// never be dragged higher. Electron's `enableLargerThanScreen` lifted the same limit. Here the method is replaced on
/// the window's class with one that returns the frame unchanged; `clamp_box` (below) still keeps the BOX on screen.
#[cfg(target_os = "macos")]
fn allow_window_anywhere(w: &WebviewWindow) {
    use std::ffi::{c_char, c_void};

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGPoint {
        x: f64,
        y: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGSize {
        width: f64,
        height: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGRect {
        origin: CGPoint,
        size: CGSize,
    }

    #[link(name = "objc")]
    extern "C" {
        fn object_getClass(obj: *mut c_void) -> *mut c_void;
        fn sel_registerName(name: *const c_char) -> *mut c_void;
        fn class_replaceMethod(cls: *mut c_void, sel: *mut c_void, imp: *const c_void, types: *const c_char) -> *const c_void;
    }

    extern "C" fn unconstrained(_this: *mut c_void, _sel: *mut c_void, frame: CGRect, _screen: *mut c_void) -> CGRect {
        frame
    }

    let Ok(ns_window) = w.ns_window() else {
        log!("could not reach the NSWindow, the box will stop below the menu bar");
        return;
    };
    // SAFETY: `ns_window` is a live NSWindow owned by this window; we only swap one method on its (private) class.
    unsafe {
        let cls = object_getClass(ns_window);
        let sel = sel_registerName(c"constrainFrameRect:toScreen:".as_ptr());
        let types = c"{CGRect={CGPoint=dd}{CGSize=dd}}@:{CGRect={CGPoint=dd}{CGSize=dd}}@";
        class_replaceMethod(cls, sel, unconstrained as *const c_void, types.as_ptr());
    }
}

/// Hover while another app is in front. macOS only sends mouse-move events to a window that is not the active one
/// through tracking areas marked "always active", and the web view's own area is "key window only", so the buttons and
/// the song name stayed hidden until the jukebox had been clicked once. Electron's Chromium did not have this limit.
/// A second tracking area, always active and covering the whole view, makes the web view receive the moves.
#[cfg(target_os = "macos")]
fn hover_when_inactive(w: &WebviewWindow) {
    use objc2::runtime::AnyObject;
    use objc2::AnyThread;
    use objc2_app_kit::{NSTrackingArea, NSTrackingAreaOptions, NSView};
    use objc2_foundation::NSRect;

    let res = w.with_webview(|webview| {
        // SAFETY: `inner()` is the live WKWebView (an NSView) and this closure runs on the main thread.
        unsafe {
            let view: &NSView = &*(webview.inner() as *const NSView);
            let owner: &AnyObject = view;
            let area = NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                NSRect::ZERO, // ignored with InVisibleRect: the area always covers what is visible
                NSTrackingAreaOptions::MouseEnteredAndExited
                    | NSTrackingAreaOptions::MouseMoved
                    | NSTrackingAreaOptions::ActiveAlways
                    | NSTrackingAreaOptions::InVisibleRect,
                Some(owner),
                None,
            );
            view.addTrackingArea(&area);
            // Also let the window itself pass mouse-moved events on (off by default for windows that are not key).
            if let Some(win) = view.window() {
                win.setAcceptsMouseMovedEvents(true);
            }
        }
    });
    if res.is_err() {
        log!("could not add the always-active tracking area; hover needs a click first");
    }
}

// ───────────────────────────── geometry ─────────────────────────────

fn box_px(scale: f64) -> f64 {
    (BOX_MAX * scale).round()
}
fn box_left(scale: f64) -> f64 {
    (WIDTH - box_px(scale)) / 2.0 // the box's left edge, from the window's left
}
fn box_top(scale: f64) -> f64 {
    HEIGHT - BOTTOM_PAD - box_px(scale) // the box's top edge, from the window's top
}

/// Keep the BOX (not the mostly-empty window around it) inside a display's work area. Without this the window may be
/// dragged anywhere, including entirely off-screen, where the box could not be found again.
fn clamp_box(x: f64, y: f64, a: Area, scale: f64) -> (f64, f64) {
    let (bl, bt, bp) = (box_left(scale), box_top(scale), box_px(scale));
    // Headroom above the box: hover (1.02) and the beat (1.03) grow it upward from its base by ~5%,
    // and the lid's size nub sits right at its top edge. Without this the nub slides off the screen
    // when the box is dragged flush to the top.
    let top_pad = (bp * 0.06).ceil() + 4.0;
    (
        x.clamp(a.x - bl, (a.x + a.w - bl - bp).max(a.x - bl)),
        y.clamp(a.y - bt + top_pad, (a.y + a.h - bt - bp).max(a.y - bt + top_pad)),
    )
}

/// One rect around every display's work area. While dragging, the box is clamped to this instead of
/// to the display under the pointer: switching the clamp from one display to the next mid-drag pinned
/// the box at the seam until the pointer was a whole box past it, so crossing monitors felt stuck and
/// then jumped. The union keeps the motion continuous; with one monitor it is just its work area.
fn union_area(all: &[Area]) -> Option<Area> {
    let mut u: Option<Area> = None;
    for b in all {
        u = Some(match u {
            None => *b,
            Some(p) => Area {
                x: p.x.min(b.x),
                y: p.y.min(b.y),
                w: (p.x + p.w).max(b.x + b.w) - p.x.min(b.x),
                h: (p.y + p.h).max(b.y + b.h) - p.y.min(b.y),
            },
        });
    }
    u
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area() -> Area {
        Area { x: 0.0, y: 0.0, w: 1440.0, h: 852.0 }
    }

    /// Dragging flush to the top must leave room for the lid's nub plus the hover/beat growth (~5%).
    #[test]
    fn top_edge_keeps_headroom_for_the_nub() {
        for scale in [1.0, 0.45] {
            let (_, y) = clamp_box(0.0, -5000.0, area(), scale);
            let need = (box_px(scale) * 0.06).ceil() + 4.0;
            let top = y + box_top(scale);
            assert!(top + 1e-9 >= need, "scale {scale}: box top {top}, need {need}");
        }
    }

    #[test]
    fn interior_position_passes_through() {
        assert_eq!(clamp_box(100.0, 100.0, area(), 1.0), (100.0, 100.0));
    }

    #[test]
    fn union_spans_monitors() {
        let a = Area { x: 0.0, y: 0.0, w: 1920.0, h: 1080.0 };
        let b = Area { x: 1920.0, y: 0.0, w: 1920.0, h: 1080.0 };
        assert_eq!(union_area(&[a, b]), Some(Area { x: 0.0, y: 0.0, w: 3840.0, h: 1080.0 }));
        assert_eq!(union_area(&[a]), Some(a));
        assert_eq!(union_area(&[]), None);
    }

    /// Sweeping the drag target across a monitor seam must move every step: no sticking, no jumping.
    #[test]
    fn drag_crosses_seam_without_sticking() {
        let a = Area { x: 0.0, y: 0.0, w: 1920.0, h: 1080.0 };
        let b = Area { x: 1920.0, y: 0.0, w: 1920.0, h: 1080.0 };
        let u = union_area(&[a, b]).unwrap();
        let mut last: Option<f64> = None;
        let mut x = 1500.0;
        while x < 2300.0 {
            let (cx, _) = clamp_box(x, 300.0, u, 1.0);
            if let Some(p) = last {
                assert!(cx >= p, "stuck at the seam near x={x}");
                assert!(cx - p <= 10.0 + 1e-9, "jumped at the seam near x={x}");
            }
            last = Some(cx);
            x += 10.0;
        }
    }
}

fn area_of(m: &Monitor) -> Area {
    let s = m.scale_factor();
    let wa = m.work_area();
    let p = wa.position.to_logical::<f64>(s);
    let z = wa.size.to_logical::<f64>(s);
    Area { x: p.x, y: p.y, w: z.width, h: z.height }
}

fn bounds_of(m: &Monitor) -> Area {
    let s = m.scale_factor();
    let p = m.position().to_logical::<f64>(s);
    let z = m.size().to_logical::<f64>(s);
    Area { x: p.x, y: p.y, w: z.width, h: z.height }
}

/// The monitor list and the primary screen's scale, cached for a moment. Asking the system for them is a round trip to
/// the main thread, and the drag and the cursor feed need them dozens of times a second.
static MONITOR_CACHE: Mutex<Option<(Instant, Vec<Monitor>, f64)>> = Mutex::new(None);

fn monitors(app: &AppHandle) -> (Vec<Monitor>, f64) {
    let mut g = MONITOR_CACHE.lock().unwrap();
    if let Some((t, v, sc)) = g.as_ref() {
        if t.elapsed() < Duration::from_millis(1500) {
            return (v.clone(), *sc);
        }
    }
    let v = app.available_monitors().unwrap_or_default();
    let sc = app.primary_monitor().ok().flatten().map(|m| m.scale_factor()).unwrap_or(1.0);
    *g = Some((Instant::now(), v.clone(), sc));
    (v, sc)
}

/// The monitor under a logical point, falling back to the one at the desktop's origin (the primary).
fn monitor_at(app: &AppHandle, x: f64, y: f64) -> Option<Monitor> {
    let (all, _) = monitors(app);
    all.iter()
        .find(|m| {
            let b = bounds_of(m);
            x >= b.x && x < b.x + b.w && y >= b.y && y < b.y + b.h
        })
        .or_else(|| {
            all.iter().find(|m| {
                let b = bounds_of(m);
                b.x == 0.0 && b.y == 0.0
            })
        })
        .or_else(|| all.first())
        .cloned()
}

fn window(app: &AppHandle) -> Option<WebviewWindow> {
    app.get_webview_window("main")
}

fn win_pos(w: &WebviewWindow) -> Option<(f64, f64)> {
    let s = w.scale_factor().ok()?;
    let p = w.outer_position().ok()?.to_logical::<f64>(s);
    Some((p.x, p.y))
}

/// The pointer in logical points on the global desktop (the same space as `win_pos`). On macOS, Tauri reports the
/// cursor in physical pixels at the PRIMARY screen's scale, but the window at ITS OWN screen's scale; with two
/// screens of different scales (say 2x and 1x) dividing both by the window's scale puts the pointer in the wrong
/// place as soon as the box is on the other screen. So each is converted with the scale it was measured at.
fn cursor_logical(app: &AppHandle, w: &WebviewWindow) -> Option<(f64, f64)> {
    let cur = w.cursor_position().ok()?;
    #[cfg(target_os = "macos")]
    let s = monitors(app).1;
    #[cfg(not(target_os = "macos"))]
    let s = {
        let _ = app;
        w.scale_factor().ok()?
    };
    Some((cur.x / s, cur.y / s))
}

fn set_win_pos(w: &WebviewWindow, x: f64, y: f64) {
    let _ = w.set_position(LogicalPosition::new(x.round(), y.round()));
}

fn clamp01(v: f64) -> f64 {
    if v.is_finite() {
        v.clamp(BOX_MIN_SCALE, 1.0)
    } else {
        1.0
    }
}

// ───────────────────────────── files ─────────────────────────────

fn pos_file(s: &Shared) -> PathBuf {
    s.data_dir.join("position.json")
}
fn prefs_file(s: &Shared) -> PathBuf {
    s.data_dir.join("prefs.json")
}

fn load_prefs(s: &Shared) -> Prefs {
    let mut p: Prefs = std::fs::read_to_string(prefs_file(s)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    p.box_scale = clamp01(p.box_scale);
    p
}

fn save_prefs(s: &Shared, p: &Prefs) {
    if let Ok(t) = serde_json::to_string(p) {
        let _ = std::fs::write(prefs_file(s), t); // not worth interrupting playback over
    }
}

fn saved_position(app: &AppHandle, s: &Shared, scale: f64) -> Option<(f64, f64)> {
    #[derive(Deserialize)]
    struct P {
        x: f64,
        y: f64,
    }
    let p: P = serde_json::from_str(&std::fs::read_to_string(pos_file(s)).ok()?).ok()?;
    let m = monitor_at(app, p.x + WIDTH / 2.0, p.y + HEIGHT / 2.0)?;
    let c = clamp_box(p.x, p.y, area_of(&m), scale);
    // A saved spot rounded to whole pixels can sit up to half a pixel past the clamp; anything
    // further out is genuinely off-screen and resets to the corner.
    if (c.0 - p.x).abs() < 1.0 && (c.1 - p.y).abs() < 1.0 {
        Some(c)
    } else {
        None
    }
}

fn default_position(app: &AppHandle, scale: f64) -> (f64, f64) {
    let a = app.primary_monitor().ok().flatten().map(|m| area_of(&m)).unwrap_or(Area { x: 0.0, y: 0.0, w: 1440.0, h: 900.0 });
    // Bottom right: the box MARGIN px in from the work area's right and bottom edges.
    (
        a.x + a.w - box_left(scale) - box_px(scale) - MARGIN,
        a.y + a.h - box_top(scale) - box_px(scale) - MARGIN,
    )
}

fn save_position(s: &Shared, w: &WebviewWindow) {
    if let Some((x, y)) = win_pos(w) {
        let _ = std::fs::write(pos_file(s), format!("{{\"x\":{},\"y\":{}}}", x.round(), y.round()));
    }
}

// ───────────────────────────── behaviour ─────────────────────────────

fn shared(app: &AppHandle) -> tauri::State<'_, Shared> {
    app.state::<Shared>()
}

fn apply_on_top(app: &AppHandle) {
    let on = shared(app).core.lock().unwrap().prefs.on_top;
    if let Some(w) = window(app) {
        let _ = w.set_always_on_top(on);
    }
}

fn refresh_tray(app: &AppHandle) {
    let s = shared(app);
    let (prefs, pinned) = {
        let c = s.core.lock().unwrap();
        (c.prefs.clone(), c.pinned)
    };
    let tray = s.tray.lock().unwrap();
    if let Some(t) = tray.as_ref() {
        let _ = t.on_top.set_checked(prefs.on_top);
        let _ = t.pinned.set_checked(pinned);
        let _ = t.login.set_checked(prefs.open_at_login);
    }
}

fn tell_prefs(app: &AppHandle) {
    let p = shared(app).core.lock().unwrap().prefs.clone();
    let _ = app.emit_to("main", "jukebox:prefs", p);
}

fn set_on_top(app: &AppHandle, on: bool, tell_renderer: bool) {
    {
        let s = shared(app);
        let mut c = s.core.lock().unwrap();
        c.prefs.on_top = on;
        save_prefs(&s, &c.prefs);
    }
    apply_on_top(app);
    refresh_tray(app);
    if tell_renderer {
        tell_prefs(app);
    }
}

fn set_login(app: &AppHandle, on: bool, tell_renderer: bool) {
    {
        let s = shared(app);
        let mut c = s.core.lock().unwrap();
        c.prefs.open_at_login = on;
        save_prefs(&s, &c.prefs);
    }
    // Only an installed build registers a login item. A dev build's executable is not the app, and would launch
    // a stray window at every login.
    if !cfg!(debug_assertions) {
        let al = app.autolaunch();
        let _ = if on { al.enable() } else { al.disable() };
    }
    refresh_tray(app);
    if tell_renderer {
        tell_prefs(app);
    }
}

fn update_visibility(app: &AppHandle) {
    let Some(w) = window(app) else { return };
    let want = {
        let s = shared(app);
        let c = s.core.lock().unwrap();
        !c.minimized && (c.pinned || c.intro || c.last.as_ref().map(|l| l.running).unwrap_or(false))
    };
    let visible = w.is_visible().unwrap_or(false);
    if want && !visible {
        let _ = w.show();
        apply_on_top(app);
        log!("window shown {:?}", win_pos(&w));
    }
    if !want && visible {
        let _ = w.hide();
        log!("window hidden");
    }
}

fn start_intro(app: &AppHandle) {
    let gen = {
        let s = shared(app);
        let mut c = s.core.lock().unwrap();
        c.intro = true;
        c.intro_gen += 1;
        c.intro_gen
    };
    update_visibility(app);
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(INTRO_SECS)).await;
        {
            let s = shared(&app);
            let mut c = s.core.lock().unwrap();
            if c.intro_gen != gen {
                return; // a newer intro owns the timer now
            }
            c.intro = false;
        }
        update_visibility(&app);
    });
}

/// Tell the UI where the box is on its screen, as fractions (0..1) of that screen's width and height, so it can
/// cast its shadow away from a sun fixed at the top centre of the screen.
fn send_place(app: &AppHandle) {
    let Some(w) = window(app) else { return };
    let Some((x, y)) = win_pos(&w) else { return };
    let scale = shared(app).core.lock().unwrap().prefs.box_scale;
    let Some(m) = monitor_at(app, x + WIDTH / 2.0, y + HEIGHT / 2.0) else { return };
    let d = bounds_of(&m);
    let _ = app.emit_to(
        "main",
        "jukebox:place",
        serde_json::json!({
            // Pixels, so the UI can keep its text on this screen: the box's centre from the screen's left edge,
            // and the screen's width.
            "cx": x + WIDTH / 2.0 - d.x,
            "dw": d.w,
            "fx": (x + WIDTH / 2.0 - d.x) / d.w,
            // the box's vertical centre
            "fy": (y + HEIGHT - BOTTOM_PAD - box_px(scale) / 2.0 - d.y) / d.h,
        }),
    );
}

fn on_state(app: &AppHandle, state: SpotifyState) {
    let changed = {
        let s = shared(app);
        let mut c = s.core.lock().unwrap();
        let changed = c.last.as_ref().map(|l| l.visible_key() != state.visible_key()).unwrap_or(true);
        c.last = Some(state.clone());
        changed
    };
    if !changed {
        return;
    }
    // `raw` and `session` only come from the Windows bridge: what Windows itself said about Spotify.
    log!(
        "spotify {}",
        serde_json::json!({
            "running": state.running, "status": state.status, "title": state.title, "artist": state.artist,
            "error": state.error, "volume": state.volume, "raw": state.raw, "session": state.session
        })
    );
    update_visibility(app);
    let _ = app.emit_to("main", "jukebox:state", state);
}

fn open_log_folder() {
    let Some(p) = log::path() else { return };
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg("-R").arg(&p).spawn();
    #[cfg(windows)]
    let _ = std::process::Command::new("explorer").arg(format!("/select,{}", p.display())).spawn();
    #[cfg(not(any(target_os = "macos", windows)))]
    let _ = std::process::Command::new("xdg-open").arg(p.parent().unwrap_or(&p)).spawn();
}

fn reset_position(app: &AppHandle) {
    let Some(w) = window(app) else { return };
    let scale = shared(app).core.lock().unwrap().prefs.box_scale;
    let (x, y) = default_position(app, scale);
    set_win_pos(&w, x, y);
    save_position(&shared(app), &w);
    send_place(app);
}

// ───────────────────────────── commands (the old preload bridge) ─────────────────────────────

#[tauri::command]
fn ready(app: AppHandle) {
    tell_prefs(&app);
    send_place(&app);
    let last = shared(&app).core.lock().unwrap().last.clone();
    if let Some(l) = last {
        let _ = app.emit_to("main", "jukebox:state", l);
    }
}

#[tauri::command]
fn log_line(text: String) {
    log!("renderer {text}");
}

#[tauri::command]
fn control(app: AppHandle, cmd: String) {
    if let Some(c) = Cmd::parse(&cmd) {
        shared(&app).provider.control(c);
    }
}

#[tauri::command]
fn set_volume(app: AppHandle, v: f64) {
    shared(&app).provider.set_volume(v);
}

#[tauri::command]
fn minimize(app: AppHandle) {
    shared(&app).core.lock().unwrap().minimized = true;
    update_visibility(&app);
}

#[tauri::command]
fn set_interactive(app: AppHandle, on: bool) {
    if let Some(w) = window(&app) {
        let _ = w.set_ignore_cursor_events(!on);
    }
}

#[tauri::command]
fn set_on_top_cmd(app: AppHandle, on: bool) {
    set_on_top(&app, on, false);
}

#[tauri::command]
fn set_login_cmd(app: AppHandle, on: bool) {
    set_login(&app, on, false);
}

#[tauri::command]
fn set_click_sounds(app: AppHandle, on: bool) {
    let s = shared(&app);
    let mut c = s.core.lock().unwrap();
    c.prefs.click_sounds = on;
    save_prefs(&s, &c.prefs);
}

/// The user is dragging the nub on the lid. `fin` is the release: save it, and pull the box back on-screen if
/// growing it pushed an edge off the display.
#[tauri::command]
fn set_size(app: AppHandle, scale: f64, fin: bool) {
    let Some(w) = window(&app) else { return };
    let scale = clamp01(scale);
    {
        let s = shared(&app);
        let mut c = s.core.lock().unwrap();
        c.prefs.box_scale = scale;
        if fin {
            save_prefs(&s, &c.prefs);
        }
    }
    if fin {
        if let Some((x, y)) = win_pos(&w) {
            if let Some(m) = monitor_at(&app, x + WIDTH / 2.0, y + HEIGHT / 2.0) {
                let c = clamp_box(x, y, area_of(&m), scale);
                if (c.0 - x).abs() >= 0.5 || (c.1 - y).abs() >= 0.5 {
                    set_win_pos(&w, c.0, c.1);
                }
            }
        }
        save_position(&shared(&app), &w);
    }
    send_place(&app);
}

#[tauri::command]
fn quit(app: AppHandle) {
    app.exit(0);
}

#[tauri::command]
fn drag_start(app: AppHandle) {
    // The drag runs here, on its own steady timer, not on the page's mouse events: no IPC per step, and the window
    // follows the real pointer on the desktop (the page's coordinates are unreliable once the window has crossed onto a
    // screen with a different scale). On press we remember where inside the window the pointer grabbed it.
    let Some(w) = window(&app) else { return };
    let (Some((cx, cy)), Some((wx, wy))) = (cursor_logical(&app, &w), win_pos(&w)) else { return };
    let gen = {
        let s = shared(&app);
        let mut c = s.core.lock().unwrap();
        c.drag_from = Some((cx - wx, cy - wy));
        c.drag_gen += 1;
        c.drag_gen
    };
    tauri::async_runtime::spawn(async move {
        let mut last_set: Option<(f64, f64)> = None;
        let mut last_place = Instant::now() - Duration::from_secs(1);
        loop {
            tokio::time::sleep(Duration::from_millis(8)).await;
            let (grab, scale) = {
                let s = shared(&app);
                let c = s.core.lock().unwrap();
                if c.drag_gen != gen {
                    return;
                }
                (c.drag_from, c.prefs.box_scale)
            };
            let Some((gx, gy)) = grab else { return };
            let Some(w) = window(&app) else { return };
            let Some((cx, cy)) = cursor_logical(&app, &w) else { continue };
            // Clamp against the union of all work areas (see union_area): the box glides across
            // monitor seams instead of sticking at each one.
            let (tx, ty) = ((cx - gx).round(), (cy - gy).round());
            let areas: Vec<Area> = monitors(&app).0.iter().map(area_of).collect();
            let (x, y) = match union_area(&areas) {
                Some(a) => clamp_box(tx, ty, a, scale),
                None => (tx, ty),
            };
            if last_set != Some((x, y)) {
                set_win_pos(&w, x, y);
                last_set = Some((x, y));
                // The shadow only needs to follow a few dozen times a second.
                if last_place.elapsed() >= Duration::from_millis(33) {
                    send_place(&app);
                    last_place = Instant::now();
                }
            }
        }
    });
}

/// The page used to send every mouse step here; the drag loop above has replaced that. Kept so an older page still works.
#[tauri::command]
fn drag_move(_dx: f64, _dy: f64) {}

#[tauri::command]
fn drag_end(app: AppHandle) {
    shared(&app).core.lock().unwrap().drag_from = None;
    if let Some(w) = window(&app) {
        save_position(&shared(&app), &w);
    }
    send_place(&app);
}

// ───────────────────────────── cursor feed ─────────────────────────────

/// Electron kept sending mouse moves to the page while the window was click-through, so the page could notice the
/// pointer arriving over the box and switch the window back to interactive. A click-through Tauri window gets
/// nothing, so Rust watches the cursor instead and tells the page where it is (in the window's own CSS pixels);
/// the page works out whether that point is over the jukebox. See src/bridge.ts.
fn start_cursor_feed(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut last: Option<(i64, i64)> = None;
        let mut was_inside = false;
        loop {
            tokio::time::sleep(Duration::from_millis(16)).await;
            let Some(w) = window(&app) else { continue };
            if !w.is_visible().unwrap_or(false) {
                last = None;
                continue;
            }
            let (Some((cx, cy)), Some((wx, wy))) = (cursor_logical(&app, &w), win_pos(&w)) else { continue };
            let x = cx - wx;
            let y = cy - wy;
            let inside = x >= 0.0 && y >= 0.0 && x < WIDTH && y < HEIGHT;
            if !inside && !was_inside {
                continue;
            }
            let key = (x.round() as i64, y.round() as i64);
            if inside && last == Some(key) {
                continue;
            }
            last = Some(key);
            was_inside = inside;
            let _ = app.emit_to("main", "jukebox:cursor", serde_json::json!({ "x": x, "y": y, "inside": inside }));
        }
    });
}

// ───────────────────────────── start ─────────────────────────────

pub fn run() {
    let provider = spotify::create();
    let hidden_start = std::env::args().any(|a| a == "--hidden");

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            shared(app).core.lock().unwrap().minimized = false;
            update_visibility(app);
        }))
        .plugin(tauri_plugin_autostart::init(tauri_plugin_autostart::MacosLauncher::LaunchAgent, Some(vec!["--hidden"])))
        .invoke_handler(tauri::generate_handler![
            ready,
            log_line,
            control,
            set_volume,
            minimize,
            set_interactive,
            set_on_top_cmd,
            set_login_cmd,
            set_click_sounds,
            set_size,
            quit,
            drag_start,
            drag_move,
            drag_end
        ])
        .setup(move |app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory); // no Dock icon

            let handle = app.handle().clone();
            // Same folder as the Electron build ("Jukebox" under the user's app-data folder), so saved prefs,
            // the saved position and the log carry over.
            let data_dir = handle.path().data_dir().unwrap_or_else(|_| std::env::temp_dir()).join("Jukebox");
            let _ = std::fs::create_dir_all(&data_dir);
            log::init(data_dir.clone());

            let shared_state = Shared {
                core: Mutex::new(Core {
                    prefs: Prefs::default(),
                    last: None,
                    pinned: std::env::var_os("JUKEBOX_MOCK").is_some(),
                    intro: false,
                    intro_gen: 0,
                    minimized: false,
                    drag_from: None,
                    drag_gen: 0,
                }),
                provider: provider.clone(),
                tray: Mutex::new(None),
                data_dir,
            };
            let mut prefs = load_prefs(&shared_state);
            // Once installed, the OS is the source of truth for the login item (the user can change it there).
            if !cfg!(debug_assertions) {
                if let Ok(on) = handle.autolaunch().is_enabled() {
                    prefs.open_at_login = on;
                }
            }
            shared_state.core.lock().unwrap().prefs = prefs.clone();
            app.manage(shared_state);

            log!(
                "start {}",
                serde_json::json!({
                    "version": handle.package_info().version.to_string(), "platform": std::env::consts::OS,
                    "arch": std::env::consts::ARCH, "packaged": !cfg!(debug_assertions), "tauri": tauri::VERSION,
                    "argv": std::env::args().skip(1).collect::<Vec<_>>()
                })
            );

            // The window: placed before it is ever shown.
            if let Some(w) = window(&handle) {
                #[cfg(target_os = "macos")]
                {
                    allow_window_anywhere(&w);
                    hover_when_inactive(&w);
                }
                let (x, y) = saved_position(&handle, &shared(&handle), prefs.box_scale).unwrap_or_else(|| default_position(&handle, prefs.box_scale));
                set_win_pos(&w, x, y);
                let _ = w.set_visible_on_all_workspaces(true);
                // Click-through until the pointer is over the jukebox itself (the page decides, see start_cursor_feed).
                let _ = w.set_ignore_cursor_events(true);
                apply_on_top(&handle);
                log!("window created {:?}", win_pos(&w));
            }

            // The tray / menu-bar icon and its menu.
            let show = MenuItem::with_id(app, "show", "Show jukebox", true, None::<&str>)?;
            let sep0 = PredefinedMenuItem::separator(app)?;
            let on_top = CheckMenuItem::with_id(app, "on_top", "Keep on top of other windows", true, prefs.on_top, None::<&str>)?;
            let pinned = CheckMenuItem::with_id(app, "pinned", "Show jukebox even when Spotify is closed", true, shared(&handle).core.lock().unwrap().pinned, None::<&str>)?;
            let login = CheckMenuItem::with_id(app, "login", "Boot on Spotify startup", true, prefs.open_at_login, None::<&str>)?;
            let reset = MenuItem::with_id(app, "reset", "Reset position", true, None::<&str>)?;
            let logs = MenuItem::with_id(app, "logs", "Open log folder", true, None::<&str>)?;
            let quit_item = MenuItem::with_id(app, "quit", "Quit Jukebox", true, None::<&str>)?;
            let sep1 = PredefinedMenuItem::separator(app)?;
            let menu = Menu::with_items(app, &[&show, &sep0, &on_top, &pinned, &login, &reset, &logs, &sep1, &quit_item])?;
            *shared(&handle).tray.lock().unwrap() = Some(TrayItems { on_top, pinned, login });

            let icon = tauri::image::Image::from_bytes(include_bytes!("../icons/tray@2x.png"))?;
            TrayIconBuilder::with_id("main")
                .icon(icon)
                .icon_as_template(false)
                .tooltip("Jukebox")
                .menu(&menu)
                .show_menu_on_left_click(true)
                .on_menu_event(|app, event| match event.id().as_ref() {
                    // The way back after the lid's minimize button. (On macOS a menu that opens on left click can
                    // swallow the icon's click event, so bringing the jukebox back cannot rely on that event alone.)
                    "show" => {
                        shared(app).core.lock().unwrap().minimized = false;
                        start_intro(app);
                    }
                    "on_top" => {
                        let now = !shared(app).core.lock().unwrap().prefs.on_top;
                        set_on_top(app, now, true);
                    }
                    "pinned" => {
                        {
                            let s = shared(app);
                            let mut c = s.core.lock().unwrap();
                            c.pinned = !c.pinned;
                        }
                        update_visibility(app);
                        refresh_tray(app);
                    }
                    "login" => {
                        let now = !shared(app).core.lock().unwrap().prefs.open_at_login;
                        set_login(app, now, true);
                    }
                    "reset" => reset_position(app),
                    "logs" => open_log_folder(),
                    "quit" => app.exit(0),
                    _ => {}
                })
                // Clicking the tray icon shows the jukebox for a few seconds, wherever it is. On Windows a new tray
                // icon sits in the "hidden icons" overflow, and this is how you find out the app is alive.
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                        let app = tray.app_handle();
                        shared(app).core.lock().unwrap().minimized = false;
                        start_intro(app);
                    }
                })
                .build(app)?;

            // Spotify.
            let sink_app = handle.clone();
            provider.start(Arc::new(move |s| on_state(&sink_app, s)));
            start_cursor_feed(&handle);

            // A manual launch shows the jukebox for a few seconds even if Spotify isn't open yet, so you can see
            // it is running. A start at login (--hidden) stays quiet.
            if !hidden_start {
                start_intro(&handle);
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building Jukebox");

    app.run(|app, event| match event {
        // Stay in the tray when the window goes away.
        RunEvent::ExitRequested { api, code, .. } if code.is_none() => api.prevent_exit(),
        RunEvent::Exit => shared(app).provider.stop(),
        _ => {}
    });
}
