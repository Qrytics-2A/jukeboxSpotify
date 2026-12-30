//! Jukebox, in Rust (Tauri 2).
//!
//! The app lives in the tray / menu bar. It watches for Spotify and, while Spotify is running, shows one frameless,
//! fully transparent, always-on-top window that contains nothing but the jukebox: no background, no title bar.
//! Everything around the jukebox is click-through, so the window can be large enough for the panel to pop open
//! without blocking whatever is underneath it.

mod log;
mod click;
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
use tauri::{AppHandle, Emitter, Manager, Monitor, RunEvent, WebviewWindow};
use tauri_plugin_autostart::ManagerExt as _;

// Room for the side panel, even with both pets seated on one side.
const WIDTH: f64 = 1160.0;
const LEGACY_WIDTH: f64 = 560.0;
// The window is mostly empty space around the box: room above for the disc's flight and the song tooltip, and
// BOTTOM_PAD below for the shadow. The box (BOX_MAX px square) is centred, BOTTOM_PAD up from the bottom.
// BOTTOM_PAD must match `.stage { padding-bottom }` in src/App.svelte.
const BOX_MAX: f64 = 200.0; // the box at full size: the default, and the largest it can be
const BOX_MIN_SCALE: f64 = 0.45; // the smallest the user can shrink it to
const BOTTOM_PAD: f64 = 464.0;
const HEIGHT: f64 = 964.0;
const MARGIN: f64 = 16.0;
const INTRO_SECS: u64 = 8;

/// Saved settings (same file and keys as the Electron build, so an upgrade keeps them). `on_top`: keep the jukebox
/// in front of other windows. `open_at_login`: start with the computer.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Prefs {
    show_without_spotify: bool,
    on_top: bool,
    open_at_login: bool,
    click_sounds: bool,
    box_scale: f64,
}

impl Default for Prefs {
    fn default() -> Self {
        Self { show_without_spotify: false, on_top: true, open_at_login: false, click_sounds: true, box_scale: 1.0 }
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

#[derive(Default)]
struct Core {
    prefs: Prefs,
    last: Option<SpotifyState>,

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

/// macOS refuses to put a window's top edge above the menu bar (`constrainFrameRect:toScreen:`). This window is 964 px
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
    fn mixed_scale_grab_stays_on_pointer() {
        for dpi in [1., 1.25, 1.5, 2.] {
            for x in [-1920., -1., 0., 1919., 1920., 3500.] {
                let cursor = (x,-187.);
                let (wx,wy) = origin_for_grab(cursor,(245.,403.),dpi);
                assert!(((cursor.0-wx)/dpi-245.).abs() <= 0.5);
                assert!(((cursor.1-wy)/dpi-403.).abs() <= 0.5);
            }
        }
    }

    #[test]
    fn adjoining_screens_share_pet_space_except_at_a_gap() {
        let a = Area { x:-1920., y:0., w:1920., h:1080. };
        let b = Area { x:0., y:-600., w:2880., h:1800. };
        assert_eq!(horizontal_room(a,&[a,b],120.,300.),(-1920.,2880.));
        assert_eq!(horizontal_room(b,&[a,b],120.,300.),(-1920.,2880.));
        assert_eq!(horizontal_room(b,&[a,b],-50.,100.),(0.,2880.));
        // The invisible window centre is on the upper display. The box is below.
        let (_,cy)=box_center(0.,-690.,1.,2.);
        assert!(cy>0. && -690.+HEIGHT*0.5<0.);
    }

    #[test]
    fn drop_in_gap_clamps_to_real_work_area_at_target_dpi() {
        let a=Area{x:-2560.,y:-400.,w:2560.,h:1400.};
        for f in [1.,1.5,2.] {
            let (x,y)=constrain(300.,1500.,a,1.,f);
            let (cx,cy)=box_center(x,y,1.,f);
            assert_eq!((cx,cy),(-100.*f,1000.-100.*f));
        }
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

// Global coordinates stay in physical pixels on Windows. Only local distances
// (grab offsets, the artwork and CSS hit testing) use the webview scale.
fn desktop_factor(dpi: f64) -> f64 {
    if cfg!(windows) { dpi } else { 1.0 }
}

fn window_factor(w: &WebviewWindow) -> f64 {
    desktop_factor(w.scale_factor().unwrap_or(1.0))
}

fn local_area(a: Area, factor: f64) -> Area {
    Area { x: a.x / factor, y: a.y / factor, w: a.w / factor, h: a.h / factor }
}

fn constrain(x: f64, y: f64, area: Area, scale: f64, factor: f64) -> (f64, f64) {
    let (x,y) = clamp_box(x / factor, y / factor, local_area(area, factor), scale);
    ((x * factor).round(), (y * factor).round())
}

fn box_center(x: f64, y: f64, scale: f64, factor: f64) -> (f64, f64) {
    (x + WIDTH * 0.5 * factor, y + (HEIGHT - BOTTOM_PAD - box_px(scale) * 0.5) * factor)
}

fn origin_for_grab(cursor: (f64,f64), grab: (f64,f64), factor: f64) -> (f64,f64) {
    ((cursor.0 - grab.0 * factor).round(), (cursor.1 - grab.1 * factor).round())
}

fn area_of(m: &Monitor) -> Area {
    let s = if cfg!(windows) { 1.0 } else { m.scale_factor() };
    let wa = m.work_area();
    let p = wa.position.to_logical::<f64>(s);
    let z = wa.size.to_logical::<f64>(s);
    Area { x: p.x, y: p.y, w: z.width, h: z.height }
}

fn bounds_of(m: &Monitor) -> Area {
    let s = if cfg!(windows) { 1.0 } else { m.scale_factor() };
    let p = m.position().to_logical::<f64>(s);
    let z = m.size().to_logical::<f64>(s);
    Area { x: p.x, y: p.y, w: z.width, h: z.height }
}

/// The monitor list and the primary screen's scale, cached for a moment. Asking the system for them is a round trip to
/// the main thread, and the drag and the cursor feed need them dozens of times a second.
static MONITOR_CACHE: Mutex<Option<(Instant, Vec<Monitor>, f64)>> = Mutex::new(None);

fn monitors(app: &AppHandle) -> (Vec<Monitor>, f64) {
    if let Some((t, v, sc)) = MONITOR_CACHE.lock().unwrap().as_ref() {
        if t.elapsed() < Duration::from_millis(1500) {
            return (v.clone(), *sc);
        }
    }
    let v = app.available_monitors().unwrap_or_default();
    let sc = app.primary_monitor().ok().flatten().map(|m| m.scale_factor()).unwrap_or(1.0);
    *MONITOR_CACHE.lock().unwrap() = Some((Instant::now(), v.clone(), sc));
    (v, sc)
}

fn distance_squared(a: Area, x: f64, y: f64) -> f64 {
    (x - x.clamp(a.x, a.x + a.w)).powi(2) + (y - y.clamp(a.y, a.y + a.h)).powi(2)
}

fn monitor_at(app: &AppHandle, x: f64, y: f64) -> Option<Monitor> {
    let (all, _) = monitors(app);
    all.iter().find(|m| {
        let a = bounds_of(m);
        x >= a.x && x < a.x + a.w && y >= a.y && y < a.y + a.h
    }).or_else(|| all.iter().min_by(|a,b| {
        distance_squared(bounds_of(a),x,y).total_cmp(&distance_squared(bounds_of(b),x,y))
    })).cloned()
}

/// Only treat an edge as open when the pet's full height fits on the
/// adjoining display. Never count empty space in a staggered layout.
fn horizontal_room(current: Area, displays: &[Area], top: f64, base: f64) -> (f64, f64) {
    let (mut l, mut r) = (current.x, current.x + current.w);
    for _ in 0..displays.len() {
        let before = (l,r);
        for a in displays {
            if a.y <= top && a.y + a.h >= base && a.x <= r && a.x + a.w >= l {
                l = l.min(a.x);
                r = r.max(a.x + a.w);
            }
        }
        if before == (l,r) { break; }
    }
    (l,r)
}

fn window(app: &AppHandle) -> Option<WebviewWindow> {
    app.get_webview_window("main")
}

// Extra logical space around the normal rig while a desktop menu is open.
// Keep saved positions and jukebox dragging in the original coordinate system.
static MARGINS: Mutex<[f64;4]> = Mutex::new([0.;4]);

fn menu_margins(x:f64,y:f64,a:Area) -> [f64;4] {
    [(x-a.x).max(0.), (y-a.y).max(0.),
     (a.x+a.w-x-WIDTH).max(0.), (a.y+a.h-y-HEIGHT).max(0.)]
}

#[test]
fn expanded_menu_covers_work_area() {
    let a = Area {x:-1920.,y:40.,w:1920.,h:1040.};
    for x in [-2400.,-1500.,-650.] {
        for y in [-340.,100.,500.] {
            let [l,t,r,b] = menu_margins(x,y,a);
            assert!(x-l<=a.x && y-t<=a.y && x+WIDTH+r>=a.x+a.w && y+HEIGHT+b>=a.y+a.h);
        }
    }
}

#[tauri::command]
fn menu_space(app:AppHandle, open:bool) {
    if !cfg!(windows) { return; }
    let Some(w) = window(&app) else {return};
    let Some((x,y)) = win_pos(&w) else {return};
    let f = window_factor(&w);
    let margins = if open {
        let scale = shared(&app).core.lock().unwrap().prefs.box_scale;
        let (cx,cy) = box_center(x,y,scale,f);
        let Some(m) = monitor_at(&app,cx,cy) else {return};
        menu_margins(x/f,y/f,local_area(area_of(&m),f))
    } else { [0.;4] };
    if *MARGINS.lock().unwrap() == margins {return;}
    // Update size and origin in one operation, without an intermediate frame.
    #[cfg(windows)]
    {
        #[link(name = "user32")]
        extern "system" {
            fn SetWindowPos(hwnd: *mut std::ffi::c_void, after: *mut std::ffi::c_void,
                x:i32, y:i32, width:i32, height:i32, flags:u32) -> i32;
        }
        let Ok(hwnd) = w.hwnd() else {return};
        let [l,t,r,b] = margins;
        const KEEP_Z_ORDER_AND_FOCUS:u32 = 0x0004 | 0x0010 | 0x0200;
        // SAFETY: live main webview handle. SWP_NOZORDER ignores insert-after.
        let ok = unsafe { SetWindowPos(hwnd.0, std::ptr::null_mut(),
            (x-l*f).round() as i32, (y-t*f).round() as i32,
            ((WIDTH+l+r)*f).round() as i32, ((HEIGHT+t+b)*f).round() as i32,
            KEEP_Z_ORDER_AND_FOCUS) };
        if ok == 0 {return;}
        *MARGINS.lock().unwrap() = margins;
    }
    send_place(&app);
}

fn win_pos(w: &WebviewWindow) -> Option<(f64, f64)> {
    let s = if cfg!(windows) { 1.0 } else { w.scale_factor().ok()? };
    let p = w.outer_position().ok()?.to_logical::<f64>(s);
    let [l,t,_,_] = *MARGINS.lock().unwrap();
    let f = window_factor(w);
    Some(((p.x+l*f).round(), (p.y+t*f).round()))
}

/// The pointer on the global desktop (the same space as `win_pos`). On macOS, Tauri reports the
/// cursor in physical pixels at the PRIMARY screen's scale, but the window at ITS OWN screen's scale; with two
/// screens of different scales (say 2x and 1x) dividing both by the window's scale puts the pointer in the wrong
/// place as soon as the box is on the other screen. So each is converted with the scale it was measured at.
fn desktop_cursor(app: &AppHandle, w: &WebviewWindow) -> Option<(f64, f64)> {
    let cur = w.cursor_position().ok()?;
    #[cfg(target_os = "macos")]
    let s = monitors(app).1;
    #[cfg(not(target_os = "macos"))]
    let s = {
        let _ = app;
        if cfg!(windows) { 1.0 } else { w.scale_factor().ok()? }
    };
    Some((cur.x / s, cur.y / s))
}

fn set_win_pos(w: &WebviewWindow, x: f64, y: f64) {
    let [l,t,_,_] = *MARGINS.lock().unwrap();
    let f = window_factor(w);
    let (x,y) = (x-l*f,y-t*f);
    #[cfg(windows)]
    let _ = w.set_position(tauri::PhysicalPosition::new(x.round() as i32, y.round() as i32));
    #[cfg(not(windows))]
    let _ = w.set_position(tauri::LogicalPosition::new(x.round(), y.round()));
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
        #[serde(rename="baseX")]
        base_x: Option<f64>,
        #[serde(rename="windowWidth")]
        window_width: Option<f64>,
        #[serde(rename="baseY")]
        base_y: Option<f64>,
    }
    let p: P = serde_json::from_str(&std::fs::read_to_string(pos_file(s)).ok()?).ok()?;
    let all = monitors(app).0;
    for m in &all {
        let f = desktop_factor(m.scale_factor());
        // New files store the centre of the base, which survives DPI and size changes.
        // For legacy files test each monitor's original logical coordinate space.
        let (x, y) = match (p.base_x, p.base_y) {
            (Some(bx), Some(by)) => (bx - WIDTH*0.5*f, by - (HEIGHT-BOTTOM_PAD)*f),
            _ => ((p.x + (p.window_width.unwrap_or(LEGACY_WIDTH) - WIDTH)*0.5)*f, p.y*f),
        };
        let (cx,cy) = box_center(x,y,scale,f);
        if distance_squared(bounds_of(m),cx,cy) < 1.0 {
            return Some(constrain(x,y,area_of(m),scale,f));
        }
    }
    None
}

fn default_position(app: &AppHandle, scale: f64) -> (f64, f64) {
    let primary = app.primary_monitor().ok().flatten();
    let f = primary.as_ref().map(|m| desktop_factor(m.scale_factor())).unwrap_or(1.0);
    let a = primary.as_ref().map(area_of).unwrap_or(Area { x: 0.0, y: 0.0, w: 1440.0, h: 900.0 });
    // Bottom right: the box MARGIN px in from the work area's right and bottom edges.
    (
        a.x + a.w - (box_left(scale) + box_px(scale) + MARGIN)*f,
        a.y + a.h - (box_top(scale) + box_px(scale) + MARGIN)*f,
    )
}

fn save_position(s: &Shared, w: &WebviewWindow) {
    if let Some((x, y)) = win_pos(w) {
        let f = window_factor(w);
        let data = serde_json::json!({"x":x/f,"y":y/f,"windowWidth":WIDTH,"baseX":x+WIDTH*0.5*f,"baseY":y+(HEIGHT-BOTTOM_PAD)*f});
        let _ = std::fs::write(pos_file(s), data.to_string());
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
        (c.prefs.clone(), c.prefs.show_without_spotify)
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

fn set_login(app: &AppHandle, on: bool) {
    // Report the actual OS setting back to both the tray and the overlay.
    let actual = if cfg!(debug_assertions) {
        on
    } else {
        let al = app.autolaunch();
        let result = if on { al.enable() } else { al.disable() };
        if let Err(e) = result {
            log!("login setting failed: {e}");
            refresh_tray(app);
            tell_prefs(app);
            return;
        }
        al.is_enabled().unwrap_or(on)
    };
    {
        let s = shared(app);
        let mut c = s.core.lock().unwrap();
        c.prefs.open_at_login = actual;
        save_prefs(&s, &c.prefs);
    }
    refresh_tray(app);
    tell_prefs(app);
}

impl Core {
    fn wants_window(&self) -> bool {
        !self.minimized && (self.prefs.show_without_spotify || self.intro || self.last.as_ref().is_some_and(|s| s.running))
    }

    fn restore(&mut self) {
        self.minimized = false;
        self.intro = true;
        self.intro_gen += 1;
    }

    fn toggle_pinned(&mut self) {
        self.prefs.show_without_spotify = !self.prefs.show_without_spotify;
        if self.prefs.show_without_spotify {
            self.minimized = false;
        } else {
            self.intro = false;
        }
    }
}

#[test]
fn tray_restore_and_login_visibility() {
    let mut c = Core::default();
    assert!(!c.wants_window());
    c.restore();
    assert!(c.wants_window());
    c.minimized = true;
    c.last = Some(SpotifyState { running: true, ..SpotifyState::off() });
    assert!(!c.wants_window());
    c.restore();
    assert_eq!(c.intro_gen, 2);
    c.intro = false;
    assert!(c.wants_window());
    c.last = None;
    assert!(!c.wants_window());
}

#[test]
fn tray_pin_restores_and_survives_restart() {
    let mut c = Core { minimized: true, ..Core::default() };
    c.toggle_pinned();
    assert!(c.wants_window());
    let prefs = serde_json::from_str(&serde_json::to_string(&c.prefs).unwrap()).unwrap();
    let mut restarted = Core { prefs, ..Core::default() };
    assert!(restarted.wants_window());
    restarted.restore();
    restarted.toggle_pinned();
    assert!(!restarted.wants_window());
}

fn update_visibility(app: &AppHandle) {
    let Some(w) = window(app) else { return };
    let want = {
        let s = shared(app);
        let c = s.core.lock().unwrap();
        c.wants_window()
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
        c.restore();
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
    let f = window_factor(&w);
    let (cx,cy) = box_center(x,y,scale,f);
    let Some(m) = monitor_at(app, cx, cy) else { return };
    let d = local_area(bounds_of(&m), f);
    let displays: Vec<_> = monitors(app).0.iter().map(|m| bounds_of(m)).collect();
    let work = local_area(area_of(&m), f);
    let base = y + (HEIGHT - BOTTOM_PAD) * f;
    let (l,r) = horizontal_room(bounds_of(&m), &displays, base - box_px(scale)*0.72*f, base);
    let (x,y) = (x/f,y/f);
    let _ = app.emit_to(
        "main",
        "jukebox:place",
        serde_json::json!({
            // Pixels, so the UI can keep its text on this screen: the box's centre from the screen's left edge,
            // and the screen's width.
            "cx": x + WIDTH / 2.0 - d.x,
            "dw": d.w,
            "leftRoom": (cx-l)/f,
            "rightRoom": (r-cx)/f,
            "margins": *MARGINS.lock().unwrap(),
            "menuArea": [cx/f-work.x, base/f-work.y, work.w, work.h],
            "roomAboveBase": y + HEIGHT - BOTTOM_PAD - d.y,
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
    shared(app).core.lock().unwrap().drag_gen += 1;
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
    set_login(&app, on);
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
            let f = window_factor(&w);
            let (cx,cy) = box_center(x,y,scale,f);
            if let Some(m) = monitor_at(&app, cx, cy) {
                let c = constrain(x, y, area_of(&m), scale, f);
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
fn drag_start(app: AppHandle, gx: f64, gy: f64) {
    // The drag runs here, on its own steady timer, not on the page's mouse events: no IPC per step, and the window
    // follows the real pointer on the desktop (the page's coordinates are unreliable once the window has crossed onto a
    // screen with a different scale). On press we remember where inside the window the pointer grabbed it.
    if !gx.is_finite() || !gy.is_finite() { return; }
    let gen = {
        let s = shared(&app);
        let mut c = s.core.lock().unwrap();
        c.drag_from = Some((gx, gy));
        c.drag_gen += 1;
        c.drag_gen
    };
    tauri::async_runtime::spawn(async move {
        let mut last_set: Option<(f64, f64)> = None;
        // Keep at most one pending move so slow frames cannot build a backlog.
        let pending = Arc::new(std::sync::atomic::AtomicBool::new(false));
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
            if pending.load(std::sync::atomic::Ordering::Acquire) { continue; }
            let Some(w) = window(&app) else { return };
            let Some((cx, cy)) = desktop_cursor(&app, &w) else { continue };
            // Clamp against the union of all work areas (see union_area): the box glides across
            // monitor seams instead of sticking at each one.
            let f = window_factor(&w);
            let (tx, ty) = origin_for_grab((cx,cy),(gx,gy),f);
            let areas: Vec<Area> = monitors(&app).0.iter().map(area_of).collect();
            let (x, y) = match union_area(&areas) {
                Some(a) => constrain(tx, ty, a, scale, f),
                None => (tx, ty),
            };
            if last_set != Some((x, y)) || win_pos(&w) != Some((x,y)) {
                // A queued move must not overwrite a newer drag or the final drop.
                let report = last_place.elapsed() >= Duration::from_millis(33);
                if report { last_place = Instant::now(); }
                let handle = app.clone();
                pending.store(true, std::sync::atomic::Ordering::Release);
                let sent = pending.clone();
                if app.run_on_main_thread(move || {
                    let active = {
                        let s = shared(&handle);
                        let c = s.core.lock().unwrap();
                        c.drag_gen == gen && c.drag_from.is_some()
                    };
                    if active {
                        if let Some(w) = window(&handle) {
                            set_win_pos(&w, x, y);
                            if report { send_place(&handle); }
                        }
                    }
                    sent.store(false, std::sync::atomic::Ordering::Release);
                }).is_err() { return; }
                last_set = Some((x, y));

            }
        }
    });
}

/// The page used to send every mouse step here; the drag loop above has replaced that. Kept so an older page still works.
#[tauri::command]
fn drag_move(_dx: f64, _dy: f64) {}

#[tauri::command]
fn drag_end(app: AppHandle) {
    let (grab,scale,gen) = {
        let s=shared(&app);
        let mut c=s.core.lock().unwrap();
        (c.drag_from.take(), c.prefs.box_scale, c.drag_gen)
    };
    let Some(grab)=grab else { return };
    let Some(w)=window(&app) else { return };
    let Some(cursor)=desktop_cursor(&app,&w) else { return };
    let Some(m)=monitor_at(&app,cursor.0,cursor.1) else { return };
    let area=area_of(&m);
    let settle = move |app:&AppHandle, w:&WebviewWindow| {
        let f=window_factor(w);
        let (x,y)=origin_for_grab(cursor,grab,f);
        let (x,y)=constrain(x,y,area,scale,f);
        set_win_pos(w,x,y);
        save_position(&shared(app),w);
        send_place(app);
    };
    #[cfg(windows)]
    let drop_factor = window_factor(&w);
    settle(&app,&w);
    // Windows can deliver the destination DPI change after the pointer-up event.
    #[cfg(windows)]
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(120)).await;
        let handle=app.clone();
        let _=app.run_on_main_thread(move || {
            let current={
                let s=shared(&handle);
                let c=s.core.lock().unwrap();
                c.drag_gen==gen && c.prefs.box_scale==scale
            };
            if current && window_factor(&w) != drop_factor { settle(&handle,&w); }
        });
    });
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
            let (Some((cx, cy)), Some((wx, wy))) = (desktop_cursor(&app, &w), win_pos(&w)) else { continue };
            let factor = window_factor(&w);
            let [l,t,r,b] = *MARGINS.lock().unwrap();
            let x = (cx - wx) / factor + l;
            let y = (cy - wy) / factor + t;
            let inside = x >= 0.0 && y >= 0.0 && x < WIDTH+l+r && y < HEIGHT+t+b;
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
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            if !args.iter().any(|a| a == "--hidden") { start_intro(app); }
        }))
        .plugin(tauri_plugin_autostart::init(tauri_plugin_autostart::MacosLauncher::LaunchAgent, Some(vec!["--hidden"])))
        .invoke_handler(tauri::generate_handler![
            ready,
            log_line,
            control,
            set_volume,
            minimize,
            menu_space,
            set_interactive,
            set_on_top_cmd,
            set_login_cmd,
            set_click_sounds,
            click::play_click,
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
            let pinned = CheckMenuItem::with_id(app, "pinned", "Show jukebox even when Spotify is closed", true, prefs.show_without_spotify, None::<&str>)?;
            let login = CheckMenuItem::with_id(app, "login", "Start at login", true, prefs.open_at_login, None::<&str>)?;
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
                .show_menu_on_left_click(!cfg!(windows))
                .on_menu_event(|app, event| match event.id().as_ref() {
                    // The way back after the lid's minimize button. (On macOS a menu that opens on left click can
                    // swallow the icon's click event, so bringing the jukebox back cannot rely on that event alone.)
                    "show" => {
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
                            c.toggle_pinned();
                            save_prefs(&s, &c.prefs);
                        }
                        update_visibility(app);
                        refresh_tray(app);
                    }
                    "login" => {
                        let now = !shared(app).core.lock().unwrap().prefs.open_at_login;
                        set_login(app, now);
                    }
                    "reset" => { reset_position(app); start_intro(app); },
                    "logs" => open_log_folder(),
                    "quit" => app.exit(0),
                    _ => {}
                })
                // Clicking the tray icon shows the jukebox for a few seconds, wherever it is. On Windows a new tray
                // icon sits in the "hidden icons" overflow, and this is how you find out the app is alive.
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                        let app = tray.app_handle();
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
