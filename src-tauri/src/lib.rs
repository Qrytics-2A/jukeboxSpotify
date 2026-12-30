//! Jukebox, in Rust (Tauri 2).
//!
//! The app lives in the tray / menu bar. It watches for Spotify and, while Spotify is running, shows one frameless,
//! fully transparent, always-on-top window that contains nothing but the jukebox: no background, no title bar.
//! Everything around the jukebox is click-through, so the window can be large enough for the panel to pop open
//! without blocking whatever is underneath it.

mod log;
mod drag_trace;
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
// BOTTOM_PAD below for the shadow. The box (BOX_BASE px square) is centred, BOTTOM_PAD up from the bottom.
// BOTTOM_PAD must match `.stage { padding-bottom }` in src/App.svelte.
const BOX_BASE: f64 = 200.0; // width at 100%
const BOX_MAX_SCALE: f64 = 3.0;
const BOX_MIN_SCALE: f64 = 0.45; // the smallest the user can shrink it to
const BOTTOM_PAD: f64 = 464.0;
const HEIGHT: f64 = 964.0;
const TASKBAR_GAP: f64 = 8.0;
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
    monitor_scales: std::collections::BTreeMap<String,f64>,
}

impl Default for Prefs {
    fn default() -> Self {
        Self { show_without_spotify: false, on_top: true, open_at_login: false, click_sounds: true, box_scale: 1.0, monitor_scales: Default::default() }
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
    layout_ready: bool,
    prefs: Prefs,
    active_monitor: Option<String>,
    last: Option<SpotifyState>,

    /// True for a few seconds after a manual launch, so the jukebox shows even before Spotify is open.
    intro: bool,
    intro_gen: u64,
    /// The user pressed the lid's minimize button: stay hidden until the tray icon is clicked.
    minimized: bool,
    drag_from: Option<(f64, f64)>,
    motion: Option<DragMotion>,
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
    (BOX_BASE * scale).round()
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
        y.clamp(a.y - bt + top_pad, (a.y + a.h - bt - bp - TASKBAR_GAP).max(a.y - bt + top_pad)),
    )
}

/// Keep the base inside the pointer monitor's work area throughout a drag.
/// Horizontal seams stay open only where the full box clears both taskbars.
fn drag_position(x:f64, y:f64, active:Area, areas:&[Area], scale:f64, f:f64) -> (f64,f64) {
    // Only open a vertical seam if the work areas touch (no taskbar
    // between them) and the complete footprint fits on both sides.
    let edge=x+box_left(scale)*f;
    let end=edge+box_px(scale)*f;
    let mut active=active;
    if edge>=active.x && end<=active.x+active.w {
        for a in areas {
            if edge>=a.x && end<=a.x+a.w {
                if a.y+a.h==active.y { active.y=a.y; active.h+=a.h; }
                else if active.y+active.h==a.y { active.h+=a.h; }
            }
        }
    }
    let (_,safe_y) = constrain(x,y,active,scale,f);
    let base = safe_y + (HEIGHT-BOTTOM_PAD)*f;
    let top = base - box_px(scale)*f;
    let (left,right) = horizontal_room(active,areas,top,base+TASKBAR_GAP*f);
    constrain(x,safe_y,Area{x:left,w:right-left,..active},scale,f)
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
    fn large_sizes_persist_and_clear_the_taskbar() {
        assert_eq!(clamp_box_scale(0.),0.45);
        assert_eq!(clamp_box_scale(f64::NAN),1.);
        assert_eq!(box_px(clamp_box_scale(4.)),600.);
        for scale in [1.,1.5,2.,2.5,3.] {
            let prefs=Prefs{box_scale:scale,..Prefs::default()};
            let saved=serde_json::to_string(&prefs).unwrap();
            let restored:Prefs=serde_json::from_str(&saved).unwrap();
            assert_eq!(clamp_box_scale(restored.box_scale),scale);
            for a in [Area{x:0.,y:0.,w:2560.,h:1392.},Area{x:2560.,y:0.,w:2880.,h:1704.}] {
                for (x,y) in [(-9999.,-9999.),(9999.,9999.)] {
                    let (x,y)=constrain(x,y,a,scale,1.);
                    assert!(x+box_left(scale)>=a.x && x+box_left(scale)+box_px(scale)<=a.x+a.w);
                    assert!(y+box_top(scale)>=a.y && y+HEIGHT-BOTTOM_PAD<=a.y+a.h-TASKBAR_GAP);
                }
            }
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
            assert_eq!((cx,cy),(-100.*f,1000.-(100.+TASKBAR_GAP)*f));
        }
    }

    #[test]
    fn vertical_drag_respects_taskbar_gaps() {
        let top=Area{x:0.,y:-1080.,w:1920.,h:1080.};
        let bottom=Area{x:0.,y:0.,w:1920.,h:1040.};
        for cy in -150..=150 {
            let a=if cy<0 {top} else {bottom};
            let (x,y)=origin_for_grab((900.,cy as f64),(580.,410.),1.);
            assert_eq!(drag_position(x,y,a,&[top,bottom],1.,1.),(x,y));
        }
        let blocked=Area{h:1040.,..top};
        let (_,y)=drag_position(320.,-410.,blocked,&[blocked,bottom],1.,1.);
        assert!(y+500.<=-40.-TASKBAR_GAP);
    }

    #[test]
    fn shorter_monitor_stops_at_its_own_taskbar() {
        let tall=Area{x:0.,y:0.,w:2560.,h:1392.};
        let short=Area{x:2560.,y:0.,w:1440.,h:852.};
        for f in [1.,1.25,1.5,1.75,2.] {
            for scale in [0.45,0.73,1.] {
                for active in [tall,short] {
                    let limit=active.h-TASKBAR_GAP*f;
                    for py in [active.h-1.,active.h+47.,3000.] {
                        let (x,y)=origin_for_grab((active.x+600.,py),(580.,500.-box_px(scale)+10.),f);
                        let p=drag_position(x,y,active,&[tall,short],scale,f);
                        assert_eq!(p.1+500.*f,limit);
                        assert_eq!(p,constrain(x,y,active,scale,f));
                    }
                }
            }
        }
    }

    #[test]
    fn lower_corner_cannot_enter_gap_beside_short_monitor() {
        let left=Area{x:-2560.,y:0.,w:2560.,h:1392.};
        let right=Area{x:0.,y:0.,w:1440.,h:852.};
        let (x,y)=drag_position(-581.,800.,left,&[left,right],1.,1.);
        assert_eq!(x+box_left(1.)+box_px(1.),0.);
        assert_eq!(y+500.,1300.);
    }

    /// Sweeping the drag target across a monitor seam must move every step: no sticking, no jumping.
    #[test]
    fn drag_crosses_seam_without_sticking() {
        let a = Area { x: 0.0, y: 0.0, w: 1920.0, h: 1080.0 };
        let b = Area { x: 1920.0, y: 0.0, w: 1920.0, h: 1080.0 };

        let mut last: Option<f64> = None;
        let mut x = 1500.0;
        while x < 2300.0 {
            let active=if x+580. < 1920. {a} else {b};
            let (cx, _) = drag_position(x, 300.0, active, &[a,b], 1.0, 1.0);
            if let Some(p) = last {
                assert!(cx > p, "stuck at the seam near x={x}");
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

// WebView2 selects the largest intersecting monitor independently of Tao.
// Use the same scale for CSS pixels, hit testing and native geometry.
#[cfg(windows)]
static RENDER_SCALE: Mutex<Option<f64>> = Mutex::new(None);

fn window_factor(w: &WebviewWindow) -> f64 {
    #[cfg(windows)]
    if let Some(f)=*RENDER_SCALE.lock().unwrap() {return f;}
    desktop_factor(w.scale_factor().unwrap_or(1.0))
}

#[cfg(windows)]
fn set_render_scale(w:&WebviewWindow, factor:f64) {
    use windows::core::Interface;
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Controller3;
    // Only the main webview owns this controller. Run on its UI thread
    // before changing bounds, so expansion cannot select a different DPI.
    if let Err(e)=w.with_webview(move |webview| {
        let result=(|| -> windows::core::Result<()> {
            let ctl=webview.controller().cast::<ICoreWebView2Controller3>()?;
            // SAFETY: live controller in the owning STA; monitor scales are positive.
            unsafe {
                ctl.SetShouldDetectMonitorScaleChanges(false)?;
                ctl.SetRasterizationScale(factor)?;
            }
            *RENDER_SCALE.lock().unwrap()=Some(factor);
            Ok(())
        })();
        if let Err(e)=result {log!("could not lock renderer DPI: {e}");}
    }) {log!("could not access renderer: {e}");}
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

// Use the same pet clearance while dragging and after drop. Screen bounds
// are physical pixels on Windows, but layoutPets expects CSS pixels.
fn pet_room(current:Area, displays:&[Area], cx:f64, base:f64, scale:f64, f:f64)->(f64,f64) {
    let (l,r)=horizontal_room(current,displays,base-box_px(scale)*0.72*f,base);
    ((cx-l)/f,(r-cx)/f)
}

#[test]
fn moving_pets_see_outer_edges_but_can_cross_shared_screen_space() {
    let left=Area{x:0.,y:0.,w:2560.,h:1440.};
    let right=Area{x:2560.,y:0.,w:2880.,h:1800.};
    let screens=[left,right];
    for f in [1.,1.25,2.] {
        assert_eq!(pet_room(left,&screens,100.*f,800.,1.,f).0,100.);
        assert_eq!(pet_room(right,&screens,5440.-100.*f,800.,1.,f).1,100.);
        for m in screens {
            let (l,r)=pet_room(m,&screens,2560.,800.,1.,f);
            assert!(l>500. && r>500.);
        }
        // The shorter left monitor provides no floor below its bottom.
        assert_eq!(pet_room(right,&screens,2560.+100.*f,1650.,1.,f).0,100.);
    }
}

fn window(app: &AppHandle) -> Option<WebviewWindow> {
    app.get_webview_window("main")
}

// Margins locate the logical stage within the fixed desktop WebView.
static MARGINS: Mutex<[f64;4]> = Mutex::new([0.;4]);

#[cfg(any(windows,test))]
fn desktop_view(displays: impl Iterator<Item=Area>) -> Option<Area> {
    // Changing the HWND origin and the CSS offset in different frames
    // produces a visible jump. Only display topology determines this rect.
    displays.reduce(|a,b| {
        let x=a.x.min(b.x);
        let y=a.y.min(b.y);
        Area{x,y,w:(a.x+a.w).max(b.x+b.w)-x,h:(a.y+a.h).max(b.y+b.h)-y}
    })
}

#[test]
fn click_and_release_preserve_recorded_desktop_coordinates() {
    let left=Area{x:0.,y:0.,w:2560.,h:1440.};
    let right=Area{x:2560.,y:0.,w:2880.,h:1800.};
    let view=desktop_view([left,right].into_iter()).unwrap();
    assert_eq!(view,Area{x:0.,y:0.,w:5440.,h:1800.});
    for (x,y,gx,gy) in [(-3.,237.,594.,355.),(265.,210.,590.,369.),(3900.,680.,590.,369.)] {
        let cursor=(x+gx,y+gy);
        let start=rig_margins(x,y,view,1.);
        let (tx,ty)=origin_for_grab(cursor,(gx,gy),1.);
        let active=if cursor.0<2560. {left} else {right};
        let (dx,dy)=drag_position(tx,ty,active,&[left,right],1.,1.);
        let (ex,ey)=constrain(tx,ty,active,1.,1.);
        assert_eq!(start,rig_margins(dx,dy,view,1.));
        assert_eq!(start,rig_margins(ex,ey,view,1.));
    }
}

#[test]
fn captured_drag_round_trips_across_offset_screens() {
    let left=Area{x:-2560.,y:-400.,w:2560.,h:1440.};
    let right=Area{x:0.,y:0.,w:1920.,h:1080.};
    let view=desktop_view([left,right].into_iter()).unwrap();
    assert_eq!(view,desktop_view([right,left].into_iter()).unwrap());
    for f in [1.,1.25,1.5,2.] {
        for cx in (-600..=600).chain((-600..=600).rev()) {
            let active=if cx<0 {left} else {right};
            let (tx,ty)=origin_for_grab((cx as f64,500.),(563.,421.),f);
            let (x,y)=drag_position(tx,ty,active,&[left,right],1.,f);
            let [l,t,_,_]=rig_margins(x,y,view,f);
            assert!((view.x+(l+563.)*f-cx as f64).abs()<=0.51);
            assert!((view.y+(t+421.)*f-500.).abs()<=0.51);
        }
    }
}

#[cfg(any(windows,test))]
fn rig_margins(x:f64,y:f64,a:Area,f:f64)->[f64;4] {
    let l=(x-a.x)/f;
    let t=(y-a.y)/f;
    [l,t,a.w/f-WIDTH-l,a.h/f-HEIGHT-t]
}

#[test]
fn menu_travel_preserves_the_rig_origin() {
    for f in [1.,1.25,1.5,2.] {
        for a in [Area{x:0.,y:0.,w:1920.,h:1080.},Area{x:-2560.,y:-400.,w:2560.,h:1440.}] {
            let overlay=desktop_view([a].into_iter()).unwrap();
            for (cx,base) in [(1406.,795.),(110.,240.),(a.w-110.,a.h-10.)] {
                let x=a.x+cx-WIDTH*f/2.;
                let y=a.y+base-(HEIGHT-BOTTOM_PAD)*f;
                let [l,t,r,b]=rig_margins(x,y,overlay,f);
                assert!((overlay.x+l*f-x).abs()<0.001 && (overlay.y+t*f-y).abs()<0.001);
                assert!(x-l*f<=a.x && y-t*f<=a.y);
                assert!(x+(WIDTH+r)*f>=a.x+a.w && y+(HEIGHT+b)*f>=a.y+a.h);
            }
        }
    }
}

fn win_pos(w: &WebviewWindow) -> Option<(f64, f64)> {
    let s = if cfg!(windows) { 1.0 } else { w.scale_factor().ok()? };
    let p = w.inner_position().ok()?.to_logical::<f64>(s);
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

    #[cfg(windows)]
    {
        static BOUNDS: Mutex<Option<Area>> = Mutex::new(None);
        let app=w.app_handle();
        let Some(target)=desktop_view(monitors(app).0.iter().map(bounds_of)) else {return};
        let f=desktop_factor(monitors(app).1);
        let current=*RENDER_SCALE.lock().unwrap();
        if current!=Some(f) {set_render_scale(w,f);}
        if *BOUNDS.lock().unwrap() != Some(target) {
            #[link(name = "user32")]
            extern "system" {
                fn SetWindowPos(hwnd: *mut std::ffi::c_void, after: *mut std::ffi::c_void,
                    x:i32, y:i32, width:i32, height:i32, flags:u32) -> i32;
            }
            let Ok(hwnd) = w.hwnd() else {return};
            const KEEP_Z_ORDER_AND_FOCUS:u32 = 0x0004 | 0x0010 | 0x0200;
            // SAFETY: live main webview handle. SWP_NOZORDER ignores insert-after.
            let ok = unsafe { SetWindowPos(hwnd.0, std::ptr::null_mut(),
                target.x as i32,target.y as i32,target.w as i32,target.h as i32,
                KEEP_Z_ORDER_AND_FOCUS) };
            if ok == 0 {return;}
            *BOUNDS.lock().unwrap() = Some(target);
        }
        let actual=w.inner_position().map(|p| Area{x:p.x as f64,y:p.y as f64,..target}).unwrap_or(target);
        *MARGINS.lock().unwrap() = rig_margins(x,y,actual,window_factor(w));
    }
    #[cfg(not(windows))]
    let _ = w.set_position(tauri::LogicalPosition::new(x.round(), y.round()));
}

fn clamp_box_scale(v: f64) -> f64 {
    if v.is_finite() {
        v.clamp(BOX_MIN_SCALE, BOX_MAX_SCALE)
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

// A Windows display number can change after rearranging the desktop.
// Prefer the monitor device interface; query only at startup or on drop.
fn monitor_key(m:&Monitor)->String {
    let name=m.name().cloned().unwrap_or_default();
    #[cfg(windows)]
    if !name.is_empty() {
        use windows::Win32::Graphics::Gdi::{EnumDisplayDevicesW,DISPLAY_DEVICEW};
        let display:Vec<u16>=name.encode_utf16().chain(Some(0)).collect();
        let mut device=DISPLAY_DEVICEW{cb:std::mem::size_of::<DISPLAY_DEVICEW>() as u32,..Default::default()};
        // SAFETY: terminated UTF-16 adapter name and a correctly sized output buffer.
        if unsafe {EnumDisplayDevicesW(windows::core::PCWSTR(display.as_ptr()),0,&mut device,1)}.as_bool() {
            let end=device.DeviceID.iter().position(|v|*v==0).unwrap_or(device.DeviceID.len());
            if end>0 {return String::from_utf16_lossy(&device.DeviceID[..end]);}
        }
    }
    if name.is_empty() {format!("display@{},{}",m.position().x,m.position().y)} else {name}
}

impl Core {
    fn activate_monitor(&mut self,key:String)->f64 {
        let prefs=&mut self.prefs;
        let scale=*prefs.monitor_scales.entry(key.clone()).or_insert(prefs.box_scale);
        prefs.box_scale=clamp_box_scale(scale);
        self.active_monitor=Some(key);
        prefs.box_scale
    }

    fn commit_size(&mut self) {
        if let Some(key)=&self.active_monitor {
            self.prefs.monitor_scales.insert(key.clone(),self.prefs.box_scale);
        }
    }
}

fn select_monitor(app:&AppHandle,m:&Monitor)->f64 {
    let key=monitor_key(m);
    let state=shared(app);
    let mut c=state.core.lock().unwrap();
    c.activate_monitor(key)
}

// Temporary animation state never enters the per-monitor preferences.
#[derive(Clone,Copy)]
struct DragMotion {
    initial:f64, from:f64, target:f64, shown:f64, since:Instant,
    landing:Option<Landing>,
}

#[derive(Clone,Copy)]
struct Landing {
    from:(f64,f64), to:(f64,f64), start:Instant, duration:f64, scale:f64,
}

fn ease(t:f64)->f64 {
    let t=t.clamp(0.,1.);
    t*t*(3.-2.*t)
}

impl DragMotion {
    const SECONDS:f64=0.300;
    fn new(initial:f64,now:Instant)->Self {
        Self{initial,from:initial,target:initial,shown:initial,since:now,landing:None}
    }
    fn step(&mut self,target:f64,now:Instant)->f64 {
        if self.target!=target {
            self.from=self.shown;
            self.target=target;
            self.since=now;
        }
        let t=ease(now.duration_since(self.since).as_secs_f64()/Self::SECONDS);
        self.shown=self.from+(target-self.from)*t;
        self.shown
    }
    fn release(&mut self,from:(f64,f64),to:(f64,f64),target:f64,now:Instant) {
        let remaining=if self.target==target {
            Self::SECONDS-now.duration_since(self.since).as_secs_f64()
        } else {Self::SECONDS};
        let duration=if (self.shown-target).abs()<0.0001 {0.12} else {remaining.max(0.08)};
        self.landing=Some(Landing{from,to,start:now,duration,scale:self.shown});
        self.target=target;
    }
    fn settle(&mut self,now:Instant)->((f64,f64),bool) {
        let p=self.landing.unwrap();
        let t=ease(now.duration_since(p.start).as_secs_f64()/p.duration);
        self.shown=p.scale+(self.target-p.scale)*t;
        let lerp=|a:f64,b:f64|a+(b-a)*t;
        ((lerp(p.from.0,p.to.0),lerp(p.from.1,p.to.1)),t>=1.)
    }
}

#[test]
fn cross_reverse_and_release_without_snapping() {
    let now=Instant::now();
    let at=|ms|now+Duration::from_millis(ms);
    let mut m=DragMotion::new(1.22,now);
    assert_eq!(m.step(2.01,now),1.22);
    let mid=m.step(2.01,at(150));
    assert!((mid-1.615).abs()<1e-8);
    assert_eq!(m.step(1.22,at(151)),mid);
    let smaller=m.step(1.22,at(200));
    assert!(smaller<mid && smaller>1.22);
    m.release((50.,100.),(100.,170.),1.22,at(200));
    assert_eq!(m.settle(at(200)),((50.,100.),false));
    assert_eq!(m.shown,smaller);
    assert!(!m.settle(at(300)).1);
    assert!(m.shown<smaller && m.shown>1.22);
    assert_eq!(m.settle(at(500)),((100.,170.),true));
    assert_eq!(m.shown,1.22);
}

#[test]
fn transition_tracks_the_grab_for_every_frame() {
    let now=Instant::now();
    let mut m=DragMotion::new(1.22,now);
    for ms in 0..=300 {
        let scale=m.step(2.01,now+Duration::from_millis(ms));
        if ms==220 { assert!(scale<2.01); }
        let g=resized_grab((603.,332.),m.initial,scale);
        let cursor=(2560.+ms as f64,730.);
        let (x,y)=origin_for_grab(cursor,g,1.);
        assert!((x+g.0-cursor.0).abs()<=0.5 && (y+g.1-cursor.1).abs()<=0.5);
    }
    assert_eq!(m.shown,2.01);
}

fn resized_grab(grab:(f64,f64),old:f64,new:f64)->(f64,f64) {
    let ratio=box_px(new)/box_px(old);
    let (cx,base)=(WIDTH*0.5,HEIGHT-BOTTOM_PAD);
    (cx+(grab.0-cx)*ratio,base+(grab.1-base)*ratio)
}

#[test]
fn independent_sizes_survive_migration_switches_and_restart() {
    let prefs:Prefs=serde_json::from_str(r#"{"boxScale":1.22}"#).unwrap();
    let mut c=Core{prefs,..Core::default()};
    for key in ["main","small"] {c.activate_monitor(key.into());}
    assert_eq!(c.activate_monitor("main".into()),1.22);
    c.prefs.box_scale=1.4;
    c.commit_size();
    assert_eq!(c.activate_monitor("small".into()),1.22);
    c.prefs.box_scale=2.5;
    c.commit_size();
    let prefs=serde_json::from_str(&serde_json::to_string(&c.prefs).unwrap()).unwrap();
    let mut c=Core{prefs,..Core::default()};
    assert_eq!(c.activate_monitor("main".into()),1.4);
    assert_eq!(c.activate_monitor("small".into()),2.5);
    c.prefs.box_scale=1.;
    c.commit_size();
    assert_eq!(c.activate_monitor("main".into()),1.4);
    assert_eq!(c.activate_monitor("small".into()),1.);
}

#[test]
fn resize_on_drop_preserves_fractional_grab() {
    for (old,new) in [(1.,3.),(2.5,0.45),(1.22,2.)] {
        let p=(WIDTH/2.+box_px(old)*0.2,HEIGHT-BOTTOM_PAD-box_px(old)*0.7);
        let q=resized_grab(p,old,new);
        assert!(((q.0-WIDTH/2.)/box_px(new)-0.2).abs()<1e-8);
        assert!(((HEIGHT-BOTTOM_PAD-q.1)/box_px(new)-0.7).abs()<1e-8);
    }
}

fn load_prefs(s: &Shared) -> Prefs {
    let mut p: Prefs = std::fs::read_to_string(prefs_file(s)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    p.box_scale = clamp_box_scale(p.box_scale);
    p
}

fn save_prefs(s: &Shared, p: &Prefs) {
    if let Ok(t) = serde_json::to_string(p) {
        let _ = std::fs::write(prefs_file(s), t); // not worth interrupting playback over
    }
}

fn saved_position(app: &AppHandle, s: &Shared) -> Option<(f64, f64)> {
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
    let (all,primary_scale) = monitors(app);
    let f=desktop_factor(primary_scale);
    for m in &all {
        // New files store the centre of the base, which survives DPI and size changes.
        // For legacy files test each monitor's original logical coordinate space.
        let (x, y) = match (p.base_x, p.base_y) {
            (Some(bx), Some(by)) => (bx - WIDTH*0.5*f, by - (HEIGHT-BOTTOM_PAD)*f),
            _ => ((p.x + (p.window_width.unwrap_or(LEGACY_WIDTH) - WIDTH)*0.5)*f, p.y*f),
        };
        let base=(x+WIDTH*0.5*f,y+(HEIGHT-BOTTOM_PAD)*f);
        if distance_squared(bounds_of(m),base.0,base.1) < 1.0 {
            let scale=select_monitor(app,m);
            let (x,y)=constrain(x,y,area_of(m),scale,f);
            return Some((x,y));
        }
    }
    None
}

fn default_position(app: &AppHandle) -> (f64, f64) {
    let primary = app.primary_monitor().ok().flatten();
    let scale=primary.as_ref().map(|m|select_monitor(app,m)).unwrap_or(1.);
    let f = primary.as_ref().map(|m|desktop_factor(m.scale_factor())).unwrap_or(1.0);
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
    fn can_show(&self) -> bool {
        self.layout_ready && self.wants_window()
    }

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
fn startup_waits_for_saved_layout_even_with_spotify_running() {
    let mut c = Core::default();
    c.restore();
    c.last = Some(SpotifyState { running: true, ..SpotifyState::off() });
    assert!(!c.can_show());
    c.layout_ready = true;
    assert!(c.can_show());
    c.minimized = true;
    assert!(!c.can_show());
    assert!(!Core { layout_ready: true, ..Core::default() }.can_show());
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
        c.can_show()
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

// Compensate for the denser screen without changing the desktop renderer
// scale, pointer coordinates, jukebox or companion size.
fn reading_scale(display:f64, renderer:f64)->f64 {
    if display>renderer {1.5} else {1.0}
}

#[test]
fn only_the_denser_display_enlarges_panels() {
    assert_eq!(reading_scale(1.,1.),1.);
    assert_eq!(reading_scale(2.,1.),1.5);
    assert_eq!(reading_scale(2.,2.),1.);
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
    let (left,right)=pet_room(bounds_of(&m),&displays,cx,base,scale,f);
    let (x,y) = (x/f,y/f);
    let _ = app.emit_to(
        "main",
        "jukebox:place",
        serde_json::json!({
            // Pixels, so the UI can keep its text on this screen: the box's centre from the screen's left edge,
            // and the screen's width.
            "cx": x + WIDTH / 2.0 - d.x,
            "dw": d.w,
            "uiScale": reading_scale(desktop_factor(m.scale_factor()),f),
            "leftRoom": left,
            "rightRoom": right,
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
    { let state=shared(app); let mut c=state.core.lock().unwrap(); c.drag_gen+=1; c.motion=None; c.drag_from=None; }
    let Some(w) = window(app) else { return };
    let (x, y) = default_position(app);
    tell_prefs(app);
    set_win_pos(&w, x, y);
    save_position(&shared(app), &w);
    send_place(app);
}

// ───────────────────────────── commands (the old preload bridge) ─────────────────────────────

#[tauri::command]
fn layout_ready(app: AppHandle) {
    shared(&app).core.lock().unwrap().layout_ready = true;
    update_visibility(&app);
}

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
    let scale = clamp_box_scale(scale);
    {
        let s = shared(&app);
        let mut c = s.core.lock().unwrap();
        if c.drag_from.is_none() {c.motion=None;}
        c.prefs.box_scale = scale;
        if fin {
            c.commit_size();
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

// DwmFlush can stall across adapters. Use a private timer only while dragging.
// A delayed tick samples the newest pointer rather than replaying old moves.
#[cfg(windows)]
struct DragTimer(*mut std::ffi::c_void);

#[cfg(windows)]
impl DragTimer {
    fn new()->Self {
        #[link(name="kernel32")]
        extern "system" {
            fn CreateWaitableTimerExW(attrs:*mut std::ffi::c_void,name:*const u16,flags:u32,access:u32)->*mut std::ffi::c_void;
            fn SetWaitableTimer(timer:*mut std::ffi::c_void,due:*const i64,period:i32,
                callback:*const std::ffi::c_void,arg:*mut std::ffi::c_void,resume:i32)->i32;
        }
        // SAFETY: unnamed auto-reset timer, no callback. This worker owns
        // the handle. Request only TIMER_MODIFY_STATE and SYNCHRONIZE.
        unsafe {
            let h=CreateWaitableTimerExW(std::ptr::null_mut(),std::ptr::null(),2,0x00100002);
            let timer=Self(h);
            if !h.is_null() && SetWaitableTimer(h,&-60000i64,6,std::ptr::null(),std::ptr::null_mut(),0)!=0 {
                return timer;
            }
            Self(std::ptr::null_mut())
        }
    }

    fn tick(&self) {
        #[link(name="kernel32")]
        extern "system" {fn WaitForSingleObject(h:*mut std::ffi::c_void,timeout:u32)->u32;}
        // SAFETY: live timer borrowed for the duration of this bounded wait.
        if self.0.is_null() || unsafe {WaitForSingleObject(self.0,20)}==u32::MAX {
            std::thread::sleep(Duration::from_millis(6));
        }
    }
}
#[cfg(windows)]
impl Drop for DragTimer {
    fn drop(&mut self){
        #[link(name="kernel32")]
        extern "system" {fn CloseHandle(h:*mut std::ffi::c_void)->i32;}
        // SAFETY: sole owner, no outstanding waits or callbacks.
        if !self.0.is_null(){unsafe {CloseHandle(self.0);}}
    }
}

#[cfg(windows)]
fn captured_frames(app:AppHandle,gen:u64,grab:(f64,f64)) {
    let Some(w)=window(&app) else {return};
    let displays=monitors(&app).0;
    let keys:Vec<_>=displays.iter().map(monitor_key).collect();
    let sizes:Arc<[f64]>={
        let state=shared(&app);
        let c=state.core.lock().unwrap();
        keys.iter().map(|k|clamp_box_scale(*c.prefs.monitor_scales.get(k).unwrap_or(&c.prefs.box_scale))).collect()
    };
    let areas:Arc<[Area]>=displays.iter().map(area_of).collect();
    let screens:Arc<[Area]>=displays.iter().map(bounds_of).collect();
    let densities:Arc<[f64]>=displays.iter().map(|m|m.scale_factor()).collect();
    let Some(view)=desktop_view(screens.iter().copied()) else {return};
    drag_trace::start(&app,&w,gen,grab,&displays);
    drag_trace::bounds(&w,"captured");
    std::thread::spawn(move || {
        let timer=DragTimer::new();
        let mut last=None;
        loop {
            let before=Instant::now();
            timer.tick();
            let (done,wait)=std::sync::mpsc::sync_channel(1);
            let handle=app.clone();
            let w=w.clone();
            let areas=areas.clone();
            let screens=screens.clone();
            let densities=densities.clone();
            let sizes=sizes.clone();
            if app.run_on_main_thread(move || {
                let state=shared(&handle);
                let mut motion={
                    let c=state.core.lock().unwrap();
                    if c.drag_gen!=gen {return;}
                    let Some(motion)=c.motion else {return};
                    motion
                };
                let f=window_factor(&w);
                let now=Instant::now();
                let (cursor,(x,y),finished)=if motion.landing.is_some() {
                    let (point,done)=motion.settle(now);
                    (None,point,done)
                } else {
                    let Some(cursor)=desktop_cursor(&handle,&w) else {let _=done.send(last);return};
                    let i=screens.iter().position(|a|cursor.0>=a.x && cursor.0<a.x+a.w &&
                        cursor.1>=a.y && cursor.1<a.y+a.h).unwrap_or_else(||{
                        screens.iter().enumerate().min_by(|(_,a),(_,b)|
                            distance_squared(**a,cursor.0,cursor.1).total_cmp(&distance_squared(**b,cursor.0,cursor.1))
                        ).map(|(i,_)|i).unwrap_or(0)
                    });
                    let scale=motion.step(sizes[i],now);
                    let g=resized_grab(grab,motion.initial,scale);
                    let (tx,ty)=origin_for_grab(cursor,g,f);
                    (Some(cursor),drag_position(tx,ty,areas[i],&areas,scale,f),false)
                };
                let scale=motion.shown;
                {
                    let mut c=state.core.lock().unwrap();
                    if c.drag_gen!=gen || c.motion.is_none(){return;}
                    c.motion=if finished {None} else {Some(motion)};
                }
                if finished {
                    set_win_pos(&w,x,y);
                    save_position(&state,&w);
                    tell_prefs(&handle);
                    send_place(&handle);
                    return;
                }
                // The system can adjust the requested origin during a DPI change.
                let actual=w.inner_position().map(|p| Area{x:p.x as f64,y:p.y as f64,..view}).unwrap_or(view);
                let margins=rig_margins(x,y,actual,f);
                let frame=(margins,scale);
                if drag_trace::active() {
                    drag_trace::record(serde_json::json!({"event":"frame","cursor":cursor,"target":[x,y],
                        "origin":[actual.x,actual.y],"dpi":f,"margins":margins,"changed":last!=Some(frame),
                        "renderScale":scale,"waitUs":before.elapsed().as_micros()}));
                }
                if last!=Some(frame) {
                    *MARGINS.lock().unwrap()=margins;
                    let (cx,cy)=box_center(x,y,scale,f);
                    let index=screens.iter().position(|a|
                        cx>=a.x && cx<a.x+a.w && cy>=a.y && cy<a.y+a.h
                    );
                    let i=index.unwrap_or(0);
                    let screen=screens[i];
                    let work=local_area(areas[i],f);
                    let density=densities[i];
                    let (left,right)=pet_room(screen,&screens,cx,y+(HEIGHT-BOTTOM_PAD)*f,scale,f);
                    let _=handle.emit_to("main","jukebox:drag-frame",serde_json::json!({
                        "dragScale":scale,"margins":margins,"leftRoom":left,"rightRoom":right,
                        "uiScale":reading_scale(density,f),
                        "menuArea":[cx/f-work.x,y/f+HEIGHT-BOTTOM_PAD-work.y,work.w,work.h]
                    }));
                }
                let _=done.send(Some(frame));
            }).is_err() {return;}
            let Ok(frame)=wait.recv() else {return};
            last=frame;
        }
    });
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
        #[cfg(windows)]
        {
            let shown=c.motion.map(|m|m.shown).unwrap_or(c.prefs.box_scale);
            c.motion=Some(DragMotion::new(shown,Instant::now()));
        }
        c.drag_from = Some((gx, gy));
        c.drag_gen += 1;
        c.drag_gen
    };
    #[cfg(windows)]
    captured_frames(app,gen,(gx,gy));
    #[cfg(not(windows))]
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
            let Some(m) = monitor_at(&app,cx,cy) else {continue};
            let f = window_factor(&w);
            let (tx,ty) = origin_for_grab((cx,cy),(gx,gy),f);
            let areas: Vec<Area> = monitors(&app).0.iter().map(area_of).collect();
            let (x,y) = drag_position(tx,ty,area_of(&m),&areas,scale,f);
            if last_set != Some((x, y)) || win_pos(&w) != Some((x,y)) {
                // A queued move must not overwrite a newer drag or the final drop.
                let report = cfg!(windows) || last_place.elapsed() >= Duration::from_millis(33);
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
    let (grab,scale) = {
        let s=shared(&app);
        let mut c=s.core.lock().unwrap();
        (c.drag_from.take(), c.motion.map(|m|m.initial).unwrap_or(c.prefs.box_scale))
    };
    let Some(grab)=grab else { return };
    let Some(w)=window(&app) else { return };
    let cursor=desktop_cursor(&app,&w).or_else(|| {
        let (x,y)=win_pos(&w)?;
        let f=window_factor(&w);
        Some((x+grab.0*f,y+grab.1*f))
    });
    let Some(cursor)=cursor else {return};
    let Some(m)=monitor_at(&app,cursor.0,cursor.1) else {return};
    let area=area_of(&m);
    let f=window_factor(&w);
    let previous=scale;
    let scale=select_monitor(&app,&m);
    let grab=resized_grab(grab,previous,scale);
    let (x,y)=origin_for_grab(cursor,grab,f);
    let (x,y)=constrain(x,y,area,scale,f);
    drag_trace::record(serde_json::json!({"event":"release","cursor":cursor,"target":[x,y],"dpi":f}));
    #[cfg(windows)]
    if let Some(from)=win_pos(&w) {
        let state=shared(&app);
        let mut c=state.core.lock().unwrap();
        if let Some(motion)=c.motion.as_mut() {
            if (motion.shown-scale).abs()>0.0001 || (from.0-x).abs()>3. || (from.1-y).abs()>3. {
                motion.release(from,(x,y),scale,Instant::now());
                drop(c);
                drag_trace::finish(&app);
                return;
            }
        }
        c.motion=None;
    }
    set_win_pos(&w,x,y);
    drag_trace::bounds(&w,"settled");
    drag_trace::finish(&app);
    tell_prefs(&app);
    save_position(&shared(&app),&w);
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
        let mut last: Option<(i64, i64, i64, i64)> = None;
        let mut was_inside = false;
        loop {
            tokio::time::sleep(Duration::from_millis(16)).await;
            let Some(w) = window(&app) else { continue };
            if shared(&app).core.lock().unwrap().drag_from.is_some() { last=None; continue; }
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
            let key = (x.round() as i64, y.round() as i64, wx.round() as i64, wy.round() as i64);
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
            layout_ready,
            log_line,
            drag_trace::trace_enabled,
            drag_trace::trace_layout,
            control,
            set_volume,
            minimize,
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
                    layout_ready: false,
                    prefs: Prefs::default(),
                    active_monitor: None,
                    last: None,
                    intro: false,
                    intro_gen: 0,
                    minimized: false,
                    drag_from: None,
                    motion: None,
                    drag_gen: 0,
                }),
                provider: provider.clone(),
                tray: Mutex::new(None),
                data_dir,
            };
            let mut prefs = load_prefs(&shared_state);
            // Seed all attached screens before the first resize changes the old global size.
            for m in monitors(&handle).0 {
                prefs.monitor_scales.entry(monitor_key(&m)).or_insert(prefs.box_scale);
            }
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
                let (x, y) = saved_position(&handle, &shared(&handle)).unwrap_or_else(|| default_position(&handle));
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
