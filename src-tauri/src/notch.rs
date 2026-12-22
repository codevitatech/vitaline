//! The notch window's position and platform-specific behavior.
//!
//! The window is borderless and transparent; it sticks to the middle of the
//! top edge of the screen. The frontend measures the content's real height
//! and reports it here via `set_notch_size`, and we re-center it.

use tauri::{AppHandle, Manager, WebviewWindow};
#[cfg(not(target_os = "macos"))]
use tauri::{PhysicalPosition, PhysicalSize};

pub const LABEL: &str = "notch";
pub const SETTINGS_LABEL: &str = "settings";

/// Pill dimensions at startup; must match COLLAPSED_WIDTH in the frontend.
pub const INITIAL_WIDTH: u32 = 268;
pub const INITIAL_HEIGHT: u32 = 34;

/// Event emitted to the frontend when the cursor enters/leaves the notch (bool).
/// Emitted on macOS (see `watch_cursor`) and Windows (see `watch_display`); on
/// Linux hover is driven by the webview's own mouse events.
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub const HOVER_EVENT: &str = "notch://hover";

pub fn window(app: &AppHandle) -> Option<WebviewWindow> {
    app.get_webview_window(LABEL)
}

/// The parts of the config that decide WHERE the window goes, as opposed to
/// how big it is. Grouped so `place` doesn't grow another positional `i32`
/// every time a placement setting is added -- two adjacent bare integers at a
/// call site is exactly how they end up swapped.
///
/// `horizontal_offset` is only read off a screen without a physical notch, so
/// on macOS the field is dead in the same way `HoverRect`'s are on Windows;
/// the lint is gated for the same reason.
#[cfg_attr(target_os = "macos", allow(dead_code))]
#[derive(Clone, Copy, Debug)]
pub struct Placement {
    pub top_offset: i32,
    pub horizontal_offset: i32,
}

impl Placement {
    pub fn of(config: &crate::model::AppConfig) -> Self {
        Self {
            top_offset: config.top_offset,
            horizontal_offset: config.horizontal_offset,
        }
    }
}

/// The notch's location on screen, relative to the primary screen's TOP-LEFT
/// corner (Quartz orientation, y increases downward) -- the same space as
/// `CGEventGetLocation`. `place_macos` updates this on every placement, the
/// cursor watcher reads it.
#[cfg(target_os = "macos")]
static HOT_ZONE: parking_lot::Mutex<Option<(f64, f64, f64, f64)>> = parking_lot::Mutex::new(None);

/// The notch's location on screen in PHYSICAL pixels (the virtual desktop,
/// the same space as `cursor_position()`). `place` updates it on every
/// placement, the loop in `watch_display` reads it.
#[cfg(windows)]
static HOT_ZONE: parking_lot::Mutex<Option<Zone>> = parking_lot::Mutex::new(None);

/// The panel's VISIBLE rectangle inside the window, in logical points
/// relative to the window's TOP-LEFT corner.
///
/// The window is deliberately bigger than the panel: it carries `SPRING_SLACK`
/// on every side so the opening spring's overshoot doesn't clip, and it stays
/// large for the whole closing animation (`useLaggingShrink`). None of that
/// excess is painted -- it's transparent. So the hover zone has to be derived
/// from the panel, not from the window frame; using the frame made the panel
/// open while the cursor was still tens of points BELOW the notch.
///
/// The panel's top edge is always the window's top edge (`.panel { top: 0 }`),
/// so there's no `top` field.
///
/// `place_macos` and the Windows placement (`notch_frame`, `hover_zone`) read
/// these fields: the hover zone they describe exists for the cursor watchers.
/// On Linux the value is still carried around -- stored in `LAST_GEOMETRY`,
/// handed back to `place` -- but never looked into, which is dead code as far
/// as rustc is concerned. Gated rather than allowed outright so a field that
/// stops being read everywhere still gets reported.
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HoverRect {
    /// Distance from the window's left edge to the panel's left edge.
    pub left: f64,
    pub width: f64,
    pub height: f64,
}

/// The last geometry the FRONTEND reported: logical (width, height) plus the
/// panel rect inside it.
///
/// `reveal` and the settings path have to re-place the window without being
/// able to ask anyone what should currently be on screen. They used to fall
/// back to `INITIAL_*`, which CLOBBERED the real pill: after Hide -> Show the
/// window came back 268x34, so the ears were clipped off and the hover zone
/// was the startup placeholder. The notch sat there dead until something else
/// happened to resize it -- which is exactly what a second click on the tray
/// item did (the window is visible by then, so `toggle_notch` pins the panel
/// open instead of revealing it, and THAT re-reports the real size).
static LAST_GEOMETRY: parking_lot::Mutex<Option<(u32, u32, HoverRect)>> =
    parking_lot::Mutex::new(None);

/// Whether the macOS notch window is on screen: set by `reveal`, cleared by
/// `conceal`, and set in `lib.rs` where the window is first shown without
/// `reveal`. It is stored on the main thread right beside the real `show` or
/// `hide`, so that the two keep one order when `reveal` and `conceal` come from
/// different threads. `watch_cursor` reads it, so that a hidden notch emits no
/// hover.
/// (Windows asks the system instead, see `notch_visible`.)
#[cfg(target_os = "macos")]
pub static NOTCH_SHOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// One tick of a cursor watcher. `active`: the notch is on screen and in use.
/// `inside`: whether the cursor is in the hover zone, `None` if not read.
/// Returns the new `was_inside` and the value to emit. A notch that is not
/// active emits the one leave it owes and then nothing; without that leave a
/// panel open at that moment would still be open when the notch comes back,
/// since there is no DOM mouseleave to close it (see `watch_cursor`).
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
fn hover_step(active: bool, was_inside: bool, inside: Option<bool>) -> (bool, Option<bool>) {
    if !active {
        return (false, was_inside.then_some(false));
    }
    match inside {
        Some(inside) => (inside, (inside != was_inside).then_some(inside)),
        None => (was_inside, None),
    }
}

/// Watches the cursor and emits `HOVER_EVENT` when it enters the notch.
///
/// WHY THIS IS NEEDED: the panel's `onMouseEnter` relies on WKWebView's
/// NSTrackingArea, and WebKit sets that up with `activeInActiveApp` -- meaning
/// while the user is in ANOTHER app (which is the whole point of the notch),
/// the webview sees no mouse movement at all, and hovering over the notch
/// does nothing. (BoringNotch works because SwiftUI's `.onHover` sets up its
/// tracking area with `activeAlways`; there's no way for us to change that in
/// WKWebView.)
///
/// The fix is to watch the cursor externally. `CGEventCreate`/`CGEventGetLocation`
/// are safe from any thread, need no extra permission, and work even when the
/// app isn't active. Since `place_macos` caches the window's frame, we don't
/// need to hit the main thread on every tick.
#[cfg(target_os = "macos")]
pub fn watch_cursor(app: AppHandle) {
    use std::ffi::c_void;
    use std::sync::atomic::Ordering;
    use std::time::Duration;
    use tauri::Emitter;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGPoint {
        x: f64,
        y: f64,
    }

    extern "C" {
        fn CGEventCreate(source: *mut c_void) -> *mut c_void;
        fn CGEventGetLocation(event: *mut c_void) -> CGPoint;
        fn CFRelease(cf: *mut c_void);
    }

    /// The cursor's position relative to the primary screen's top-left.
    fn cursor() -> Option<CGPoint> {
        // SAFETY: CGEventCreate(NULL) produces a standalone event; we read
        // the returned pointer and release it right away. Both are
        // thread-safe Quartz APIs.
        unsafe {
            let event = CGEventCreate(std::ptr::null_mut());
            if event.is_null() {
                return None;
            }
            let point = CGEventGetLocation(event);
            CFRelease(event);
            Some(point)
        }
    }

    tauri::async_runtime::spawn(async move {
        // ~16 Hz: smooth enough for hover, negligible CPU cost.
        let mut ticker = tokio::time::interval(Duration::from_millis(60));
        let mut was_inside = false;

        loop {
            ticker.tick().await;

            // Hidden (Hide, widget mode) the notch is off screen, but its
            // webview keeps running (so showing it again is instant), so a
            // hover event would still open and resize a window nobody can see.
            let notch_mode = app
                .try_state::<crate::state::AppState>()
                .map(|state| state.config.read().display_mode == crate::model::DisplayMode::Notch)
                .unwrap_or(true);
            let active = notch_mode && NOTCH_SHOWN.load(Ordering::Acquire);

            let inside = active
                .then(|| {
                    let (x, y, w, h) = (*HOT_ZONE.lock())?;
                    let point = cursor()?;
                    Some(point.x >= x && point.x <= x + w && point.y >= y && point.y <= y + h)
                })
                .flatten();

            let (next, emit) = hover_step(active, was_inside, inside);
            was_inside = next;
            if let Some(inside) = emit {
                let _ = app.emit(HOVER_EVENT, inside);
            }
        }
    });
}

/// Resizes the window to the given logical size and places it at the top
/// center of the screen.
///
/// The window is ALWAYS centered horizontally on screen; since the notch is
/// also centered on screen, the window's exact center equals the notch's
/// exact center. The panel's own alignment (asymmetric ears, expand
/// animation) is done in CSS relative to this fixed center -- so there's only
/// ever one thing moving during the animation.
///
/// `hover` is the panel's visible rectangle inside the window; it defines the
/// cursor watcher's target zone on macOS. `None` means "the whole window",
/// which is only right before the frontend has reported a real panel size.
///
/// Returns the space the frontend lays the visible panel out in (see
/// `NotchSpace`); zeros on macOS. On Windows the last reported region (see
/// `remember_region`) is applied: the part of the window that is painted and
/// clickable.
// See `metrics` for why the `return` inside the macOS block stays.
#[allow(clippy::needless_return)]
pub fn place(
    window: &WebviewWindow,
    width: u32,
    height: u32,
    placement: Placement,
    hover: Option<HoverRect>,
) -> NotchSpace {
    // Only a report that carries a panel rect comes from the frontend, and
    // only those describe a real on-screen state worth replaying later.
    if let Some(hover) = hover {
        *LAST_GEOMETRY.lock() = Some((width, height, hover));
    }

    // On macOS, size and position are given together in a SINGLE `setFrame:`
    // call; see `place_macos`. A separate `set_size` call causes a race there.
    #[cfg(target_os = "macos")]
    {
        place_macos(
            window,
            width as f64,
            height as f64,
            placement.top_offset as f64,
            hover,
        );
        return NotchSpace::default();
    }

    #[cfg(not(target_os = "macos"))]
    {
        // The notch always stays on the main screen; that's where the menu
        // bar / taskbar live.
        let Some(monitor) = primary_monitor(window) else {
            crate::log::line("place: no monitor found, skipping placement");
            return NotchSpace::default();
        };
        let area = WorkArea::of(&monitor);
        let frame = notch_frame(
            area,
            monitor.scale_factor(),
            (width, height),
            WINDOW_SLACK,
            placement,
        );

        // Size and position both in the PRIMARY monitor's physical pixels.
        // The size used to be logical, which Windows scales by the monitor
        // the window is on at that moment: after the primary display changed
        // or a monitor was unplugged, the bar came out at the other screen's
        // scale until the next report.
        //
        // Moving to a monitor of another scale makes Windows rescale the
        // window on arrival, so then the position goes first and the size
        // after it. Otherwise the size goes first, as it always has: during
        // the open and close animation the order decides which edge leads
        // for one frame, and this keeps that unchanged.
        let crossing = window
            .current_monitor()
            .ok()
            .flatten()
            .is_some_and(|current| current.scale_factor() != monitor.scale_factor());
        let position = PhysicalPosition::new(frame.x, frame.y);
        let size = PhysicalSize::new(frame.width, frame.height);
        if crossing {
            let _ = window.set_position(position);
            let _ = window.set_size(size);
        } else {
            let _ = window.set_size(size);
            let _ = window.set_position(position);
        }

        #[cfg(windows)]
        {
            *LAST_PLACEMENT.lock() = Some(placement);
            *LAST_PRIMARY.lock() = Some(DisplayKey::of(&monitor));
            *HOT_ZONE.lock() = Some(hover_zone(frame, monitor.scale_factor(), hover));
            apply_region(
                window,
                region_rect(
                    frame,
                    area,
                    monitor.scale_factor(),
                    WINDOW_SLACK,
                    *REGION.lock(),
                ),
            );
            PLACE_GENERATION.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        }

        notch_space(area, monitor.scale_factor(), frame, placement)
    }
}

/// The primary monitor, or the window's own when there is none.
#[cfg(not(target_os = "macos"))]
fn primary_monitor(window: &WebviewWindow) -> Option<tauri::Monitor> {
    window
        .primary_monitor()
        .ok()
        .flatten()
        .or_else(|| window.current_monitor().ok().flatten())
}

/// A monitor's work area in physical pixels: the screen minus the taskbar.
#[cfg_attr(target_os = "macos", allow(dead_code))]
#[derive(Clone, Copy, Debug)]
struct WorkArea {
    x: i32,
    y: i32,
    width: u32,
}

#[cfg(not(target_os = "macos"))]
impl WorkArea {
    fn of(monitor: &tauri::Monitor) -> Self {
        // The WORK AREA, not the full monitor: a taskbar docked to the left
        // or right edge shifts where "the left edge of the screen" is, and a
        // left-aligned notch would otherwise start underneath it.
        let area = monitor.work_area();
        Self {
            x: area.position.x,
            y: area.position.y,
            width: area.size.width,
        }
    }
}

/// The notch window's frame on screen, in physical pixels.
#[cfg_attr(target_os = "macos", allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Frame {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

/// Transparent margin on each side of the Windows window, which the opening
/// spring's overshoot and the shadow use. MUST equal `SPRING_SLACK` in
/// `Notch.tsx`. Linux has no slack: its window is the panel.
#[cfg_attr(target_os = "macos", allow(dead_code))]
const WINDOW_SLACK: f64 = if cfg!(windows) { 26.0 } else { 0.0 };

/// Logical px an expanded panel keeps around its visible rect at rest, for its
/// shadow (`0 4px 12px` in `styles.css`; the bottom reaches 16).
#[cfg_attr(not(windows), allow(dead_code))]
const SHADOW_PAD: f64 = 16.0;

/// What the frontend needs to position the visible panel inside the window
/// itself (Windows), in logical px relative to the window's left edge: the
/// work area's horizontal extent, and where the bar wants its centre (the work
/// area's centre plus `horizontalOffset`). The panel's left for a width `w` is
/// `clamp(center - w / 2, areaLeft, areaRight - w)`; both the window and the
/// panel are clamped by the same rule, so they agree.
///
/// macOS returns zeros: its frontend does not read this.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NotchSpace {
    pub area_left: f64,
    pub area_right: f64,
    pub center: f64,
}

/// Where the notch-less bar goes: `size` is the logical window size the
/// frontend reported, `scale` the work area's monitor scale.
///
/// On Windows the window is ALWAYS as wide as the OPEN panel plus `slack` on
/// each side, and it is the open panel that is centred, nudged and clamped.
/// The window's x and width therefore never change while the panel opens and
/// closes: the webview shows a stale frame for a few ms after a native
/// resize, and with a changing x or width that frame showed a sliver of the
/// collapsed bar at the window's end. The frontend places the visible
/// panel inside the window (`NotchSpace`). The window may stick out past the
/// screen edge by its transparent slack. With `slack` 0 the window is the
/// panel.
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn notch_frame(
    area: WorkArea,
    scale: f64,
    size: (u32, u32),
    slack: f64,
    placement: Placement,
) -> Frame {
    let width = (size.0 as f64 * scale).round() as u32;
    let height = (size.1 as f64 * scale).round() as u32;
    let slack = (slack * scale).round() as i32;
    // How much room is left over once the open panel is laid down. Negative
    // if it is wider than the work area, which `clamp` below then resolves in
    // favor of the left edge.
    let free = area.width as i32 - (width as i32 - 2 * slack);
    let offset = (placement.horizontal_offset as f64 * scale).round() as i32;

    // Centered, then nudged. The offset is measured from the center rather
    // than from an edge so that `0` means what the app has always done; see
    // `AppConfig::horizontal_offset`.
    //
    // Clamped into the work area afterwards, which is what makes an extreme
    // value usable rather than dangerous: the user doesn't have to work out
    // the exact pixel that puts the bar against the right edge, they can ask
    // for far more than the screen has and land flush. It also keeps the bar
    // on screen while the panel GROWS.
    Frame {
        x: area.x + (free / 2 + offset).clamp(0, free.max(0)) - slack,
        y: area.y + (placement.top_offset as f64 * scale).round() as i32,
        width,
        height,
    }
}

/// The space the frontend lays the panel out in, for the frame `notch_frame`
/// gave.
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn notch_space(area: WorkArea, scale: f64, frame: Frame, placement: Placement) -> NotchSpace {
    let offset = (placement.horizontal_offset as f64 * scale).round();
    let local = |x: f64| (x - frame.x as f64) / scale;
    NotchSpace {
        area_left: local(area.x as f64),
        area_right: local(area.x as f64 + area.width as f64),
        center: local(area.x as f64 + area.width as f64 / 2.0 + offset),
    }
}

/// The rectangle of the window that is painted and takes clicks (`SetWindowRgn`
/// on Windows), in physical pixels relative to the window.
///
/// `region` is the frontend's visible extent (logical, window-relative: the
/// union of the shapes still on screen), whether a spring is running, and
/// whether the panel is expanded. At rest the collapsed bar's region is
/// exactly that extent, so nothing around it takes clicks. An expanded panel
/// has a shadow (`0 4px 12px`), so it keeps `SHADOW_PAD` on the left, right
/// and bottom. During a spring the region grows by `spring_slack` there
/// instead (the caller passes `WINDOW_SLACK`; a parameter so the tests mean
/// the same on every platform), for the overshoot and the shadow. Either way it is clamped to the
/// work area horizontally (never over another monitor or a taskbar) and to
/// the window. `None`: the whole window, clamped the same way.
#[cfg_attr(not(windows), allow(dead_code))]
fn region_rect(
    frame: Frame,
    area: WorkArea,
    scale: f64,
    spring_slack: f64,
    region: Option<(HoverRect, bool, bool)>,
) -> (i32, i32, i32, i32) {
    let lo = (area.x - frame.x).max(0);
    let hi = (area.x + area.width as i32 - frame.x)
        .min(frame.width as i32)
        .max(lo);
    let Some((rect, spring, expanded)) = region else {
        return (lo, 0, hi, frame.height as i32);
    };
    let slack = if spring {
        (spring_slack * scale).round() as i32
    } else if expanded {
        (SHADOW_PAD * scale).round() as i32
    } else {
        0
    };
    let left = ((rect.left * scale).round() as i32 - slack).clamp(lo, hi);
    let right = (((rect.left + rect.width) * scale).round() as i32 + slack).clamp(left, hi);
    let bottom = ((rect.height * scale).round() as i32 + slack).clamp(0, frame.height as i32);
    (left, 0, right, bottom)
}

/// The hover target in physical pixels of the virtual desktop.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq)]
struct Zone {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

/// The panel's visible rectangle on screen: the reported `HoverRect` offset
/// by the window's position and scaled. The transparent slack around the
/// panel is NOT part of it. `None` (no report yet): the whole window.
#[cfg_attr(not(windows), allow(dead_code))]
fn hover_zone(frame: Frame, scale: f64, hover: Option<HoverRect>) -> Zone {
    match hover {
        Some(rect) => Zone {
            x: frame.x as f64 + (rect.left * scale).round(),
            y: frame.y as f64,
            width: (rect.width * scale).round(),
            height: (rect.height * scale).round(),
        },
        None => Zone {
            x: frame.x as f64,
            y: frame.y as f64,
            width: frame.width as f64,
            height: frame.height as f64,
        },
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn zone_contains(zone: Zone, x: f64, y: f64) -> bool {
    x >= zone.x && x <= zone.x + zone.width && y >= zone.y && y <= zone.y + zone.height
}

/// The placement `place` last applied: the saved one, or the one the
/// settings sliders are previewing. `watch_display` re-applies this, so it
/// never pulls a live preview back to the saved value.
#[cfg(windows)]
static LAST_PLACEMENT: parking_lot::Mutex<Option<Placement>> = parking_lot::Mutex::new(None);

/// Bumped by every `place`. A check that read `LAST_PLACEMENT` before a newer
/// placement (a settings slider being dragged) sees the change and does not
/// re-place with the stale one.
#[cfg(windows)]
static PLACE_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The primary monitor `place` last used: its work area and scale.
#[cfg(windows)]
static LAST_PRIMARY: parking_lot::Mutex<Option<DisplayKey>> = parking_lot::Mutex::new(None);

/// What identifies the primary display for placement: its work area (physical
/// pixels) and its scale.
#[cfg(windows)]
#[derive(Clone, Copy, Debug, PartialEq)]
struct DisplayKey {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    scale: f64,
}

#[cfg(windows)]
impl DisplayKey {
    fn of(monitor: &tauri::Monitor) -> Self {
        let area = monitor.work_area();
        Self {
            x: area.position.x,
            y: area.position.y,
            width: area.size.width,
            height: area.size.height,
            scale: monitor.scale_factor(),
        }
    }
}

/// Puts the bar back where it belongs when the displays change under it.
///
/// Nothing in the app re-placed the bar after the primary display changed, a
/// monitor was unplugged or the taskbar moved, until the frontend reported a
/// new size (a hover): it sat on the old screen, or for a few seconds at the
/// other screen's scale.
///
/// The notch window's own `Moved` and `ScaleFactorChanged` events trigger a
/// full check (`check_frame`) within 150 ms, one per burst. They do not cover
/// every case: Tauri passes on no event for `WM_DISPLAYCHANGE`, and when the
/// primary display changes the window does not move at all, only the
/// coordinate origin does. So once a second the primary monitor's work area
/// and scale are compared with the ones `place` last used (one main-thread
/// call), and only a difference runs the full check. The cursor watcher
/// takes this tick over, so Windows keeps one notch loop.
///
/// The same loop is the Windows hover source, as `watch_cursor` is on macOS:
/// every 60 ms it reads the cursor and emits `HOVER_EVENT` when it enters or
/// leaves the panel's visible rectangle (`HOT_ZONE`). Unlike the webview's
/// own mouse events it works while another app is focused, and it is not
/// confused by the panel's edges sweeping past a still cursor while it
/// springs.
#[cfg(windows)]
pub fn watch_display(app: AppHandle) {
    use std::sync::atomic::Ordering;
    use std::time::Duration;
    use tauri::WindowEvent;

    if let Some(window) = window(&app) {
        let handle = app.clone();
        window.on_window_event(move |event| {
            let relevant = matches!(
                event,
                WindowEvent::Moved(_) | WindowEvent::ScaleFactorChanged { .. }
            );
            // One check per burst: a display change sends dozens of `Moved`
            // events, and a re-place sends more. The check runs off the event
            // loop, since it asks the main thread for the monitor and frame.
            if relevant && !CHECK_QUEUED.swap(true, Ordering::AcqRel) {
                let handle = handle.clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    CHECK_QUEUED.store(false, Ordering::Release);
                    check_frame(&handle, "window event");
                });
            }
        });
    }

    tauri::async_runtime::spawn(async move {
        use tauri::Emitter;

        // ~16 Hz, like the macOS watcher; every 16th tick (~1 s) also runs
        // the display check, so there is one Windows notch loop.
        let mut ticker = tokio::time::interval(Duration::from_millis(60));
        let mut tick: u32 = 0;
        let mut was_inside = false;
        loop {
            ticker.tick().await;
            tick = tick.wrapping_add(1);
            if tick % 16 == 0 && primary_changed(&app) {
                check_frame(&app, "display check");
            }

            // Idle in widget mode and while hidden (see `hover_step`).
            let active = in_notch_mode(&app) && notch_visible();
            let inside = active
                .then(|| {
                    let zone = (*HOT_ZONE.lock())?;
                    let (x, y) = cursor_position()?;
                    Some(zone_contains(zone, x, y))
                })
                .flatten();

            let (next, emit) = hover_step(active, was_inside, inside);
            was_inside = next;
            if let Some(inside) = emit {
                let _ = app.emit(HOVER_EVENT, inside);
            }
        }
    });
}

/// Whether the notch window is shown. `IsWindowVisible` only reads the
/// window's style, so unlike Tauri's `is_visible` or `hwnd()` it needs no
/// main-thread hop per tick, and a hidden notch (Hide, widget mode) never emits hover.
#[cfg(windows)]
fn notch_visible() -> bool {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible;

    let hwnd = NOTCH_HWND.load(std::sync::atomic::Ordering::Acquire);
    // Not placed yet: not shown either.
    if hwnd == 0 {
        return false;
    }
    // SAFETY: `IsWindowVisible` accepts any handle and is safe to call from
    // any thread; a stale handle just gives FALSE.
    unsafe { IsWindowVisible(hwnd as HWND) != 0 }
}

/// The cursor on the virtual desktop in physical pixels, the unit of
/// `HOT_ZONE`. The process is per-monitor-DPI aware (tao sets it up), so
/// `GetCursorPos` is not virtualised.
#[cfg(windows)]
fn cursor_position() -> Option<(f64, f64)> {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;

    let mut point = POINT { x: 0, y: 0 };
    // SAFETY: `point` is a valid, writable POINT for the call's duration.
    if unsafe { GetCursorPos(&mut point) } == 0 {
        return None;
    }
    Some((point.x as f64, point.y as f64))
}

/// Whether the primary display differs from the one `place` last used.
#[cfg(windows)]
fn primary_changed(app: &AppHandle) -> bool {
    if !in_notch_mode(app) {
        return false;
    }
    let Some(last) = *LAST_PRIMARY.lock() else {
        return false;
    };
    let Some(window) = window(app) else {
        return false;
    };
    primary_monitor(&window).is_some_and(|monitor| DisplayKey::of(&monitor) != last)
}

#[cfg(windows)]
fn in_notch_mode(app: &AppHandle) -> bool {
    app.try_state::<crate::state::AppState>()
        .map(|state| state.config.read().display_mode == crate::model::DisplayMode::Notch)
        .unwrap_or(false)
}

/// Set while an event-triggered check is waiting to run.
#[cfg(windows)]
static CHECK_QUEUED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Re-places the bar if its frame is not the one `place` would give it now.
#[cfg(windows)]
fn check_frame(app: &AppHandle, source: &str) {
    use std::sync::atomic::Ordering;

    let generation = PLACE_GENERATION.load(Ordering::Acquire);
    if !in_notch_mode(app) {
        return;
    }
    let Some(window) = window(app) else {
        return;
    };
    if !window.is_visible().unwrap_or(false) {
        return;
    }
    // Windows minimizes the window when a monitor comes back, and the
    // bar cannot be restored by hand: it has no taskbar button. Restoring
    // (SW_RESTORE) may give it the focus for a moment; that only happens
    // after Windows minimized it. Mode and visibility are read again right
    // before, so a notch the user just switched off is not shown again.
    if window.is_minimized().unwrap_or(false)
        && in_notch_mode(app)
        && window.is_visible().unwrap_or(false)
    {
        crate::log::line("notch: was minimized, restoring");
        let _ = window.unminimize();
    }
    // Copied out in their own statements: `replace` locks both.
    let geometry = *LAST_GEOMETRY.lock();
    let placement = *LAST_PLACEMENT.lock();
    let (Some((width, height, _)), Some(placement)) = (geometry, placement) else {
        return;
    };
    let Some(monitor) = primary_monitor(&window) else {
        return;
    };
    let wanted = notch_frame(
        WorkArea::of(&monitor),
        monitor.scale_factor(),
        (width, height),
        WINDOW_SLACK,
        placement,
    );
    let (Ok(position), Ok(size)) = (window.outer_position(), window.outer_size()) else {
        return;
    };
    let actual = Frame {
        x: position.x,
        y: position.y,
        width: size.width,
        height: size.height,
    };
    // A newer placement (a settings slider) since this check began wins.
    if !same_frame(actual, wanted) && PLACE_GENERATION.load(Ordering::Acquire) == generation {
        crate::log::line(&format!(
            "notch: re-placed by the {source} ({actual:?} -> {wanted:?})"
        ));
        replace(&window, placement);
    }
}

/// Within a pixel: rounding of the scale may differ by one.
#[cfg_attr(not(windows), allow(dead_code))]
fn same_frame(a: Frame, b: Frame) -> bool {
    (a.x - b.x).abs() <= 1
        && (a.y - b.y).abs() <= 1
        && a.width.abs_diff(b.width) <= 1
        && a.height.abs_diff(b.height) <= 1
}

/// Re-applies the last geometry the frontend reported.
///
/// For callers that need to re-place the window (revealing it, a changed top
/// offset) but have no business changing its SIZE. Falls back to the startup
/// pill only if the frontend has never reported -- i.e. only before its first
/// render, where that placeholder is in fact correct.
pub fn replace(window: &WebviewWindow, placement: Placement) -> NotchSpace {
    // Copy the value out into its OWN statement first. Matching on
    // `*LAST_GEOMETRY.lock()` directly keeps the guard alive across the whole
    // match -- arms included -- and `place` locks the same mutex, so a
    // parking_lot (non-reentrant) lock deadlocks the caller. It froze the app
    // on Hide -> Show.
    let last = *LAST_GEOMETRY.lock();
    let space = match last {
        Some((width, height, hover)) => place(window, width, height, placement, Some(hover)),
        None => place(window, INITIAL_WIDTH, INITIAL_HEIGHT, placement, None),
    };
    // Nobody asked the frontend for a size, so it does not know the panel's
    // room changed (a moved slider, another display): tell it.
    #[cfg(windows)]
    {
        use tauri::Emitter;
        let _ = window.emit(SPACE_EVENT, space);
    }
    space
}

/// Windows: emitted to the notch webview when `replace` changed its `NotchSpace`.
#[cfg(windows)]
pub const SPACE_EVENT: &str = "notch://space";

/// The part of the window that is painted and takes clicks, as the frontend
/// last reported it (logical, window-relative). `place` applies it again at
/// the current scale, so a scale change cannot leave a stale region.
#[cfg(windows)]
static REGION: parking_lot::Mutex<Option<(HoverRect, bool, bool)>> = parking_lot::Mutex::new(None);

/// The notch window's handle, stored at the first placement (0 until then).
#[cfg(windows)]
static NOTCH_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// The region (physical pixels) last handed to the system, to skip a repeat.
#[cfg(windows)]
static APPLIED_REGION: parking_lot::Mutex<Option<(i32, i32, i32, i32)>> =
    parking_lot::Mutex::new(None);

/// Remembers the region the frontend reported (the visible extent, whether a
/// spring is running, whether the panel is expanded); the next `place`
/// applies it.
pub fn remember_region(region: Option<HoverRect>, spring: bool, expanded: bool) {
    #[cfg(windows)]
    if let Some(region) = region {
        *REGION.lock() = Some((region, spring, expanded));
    }
    #[cfg(not(windows))]
    let _ = (region, spring, expanded);
}

/// Windows: clips the window to `rect` (left, top, right, bottom in physical
/// pixels). Outside it nothing is painted and clicks fall through to the
/// window underneath: the window is wider than the panel so that the open
/// panel never needs a resize (see `notch_frame`).
#[cfg(windows)]
fn apply_region(window: &WebviewWindow, rect: (i32, i32, i32, i32)) {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::Graphics::Gdi::{CreateRectRgn, DeleteObject, SetWindowRgn};

    // `hwnd()` waits on the main thread, so it is asked once and kept for the
    // cursor loop (`notch_visible`).
    let mut hwnd = NOTCH_HWND.load(std::sync::atomic::Ordering::Acquire);
    if hwnd == 0 {
        let Ok(handle) = window.hwnd() else { return };
        // A raw pointer is not `Send`; carry the handle's value instead.
        hwnd = handle.0 as isize;
        NOTCH_HWND.store(hwnd, std::sync::atomic::Ordering::Release);
    }
    if *APPLIED_REGION.lock() == Some(rect) {
        return;
    }
    let queued = window.run_on_main_thread(move || {
        // SAFETY: `hwnd` is this window's own handle and the window outlives
        // the app's event loop; this runs on the main thread, which owns it.
        // `CreateRectRgn` returns a fresh region (or null, checked). On
        // success `SetWindowRgn` takes ownership of it, so it must not be
        // freed or reused; on failure it is still ours and is deleted.
        unsafe {
            install_no_caption(hwnd as HWND);
            let region = CreateRectRgn(rect.0, rect.1, rect.2, rect.3);
            if region.is_null() {
                log_region_failure("CreateRectRgn");
                return;
            }
            if SetWindowRgn(hwnd as HWND, region, 1) == 0 {
                DeleteObject(region);
                log_region_failure("SetWindowRgn");
                return;
            }
        }
        // Only a region the system accepted counts as applied, so a failure
        // is tried again with the next report.
        *APPLIED_REGION.lock() = Some(rect);
    });
    let _ = queued;
}

/// Logs the first region failure only; a failing call would repeat on every
/// report otherwise.
#[cfg(windows)]
fn log_region_failure(call: &str) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static LOGGED: AtomicBool = AtomicBool::new(false);
    if !LOGGED.swap(true, Ordering::AcqRel) {
        crate::log::line(&format!(
            "notch: {call} failed, the window keeps its region"
        ));
    }
}

/// Id of our window subclass (any fixed value; one per window and procedure).
#[cfg(windows)]
const NO_CAPTION_SUBCLASS_ID: usize = 0x7669_7461;

/// Stops Windows painting a classic caption (icon, title, buttons) over the
/// panel.
///
/// tao leaves `WS_CAPTION | WS_SYSMENU` on an undecorated window and hands
/// `WM_NCACTIVATE` to `DefWindowProc`. As long as DWM renders the non-client
/// area that draws nothing, but a window region (`SetWindowRgn`) turns DWM's
/// rendering off, so on every (de)activation -- a click elsewhere after
/// pinning -- `DefWindowProc` painted the basic caption. The notch has no
/// non-client area, so painting it is suppressed here.
///
/// SAFETY (callers): `hwnd` is this process's notch window and this runs on
/// the thread that owns it (the main thread).
#[cfg(windows)]
unsafe fn install_no_caption(hwnd: windows_sys::Win32::Foundation::HWND) {
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows_sys::Win32::UI::Shell::SetWindowSubclass;

    // Subclasses chain and the last one installed runs first, so ours sees
    // every message before tao's. Once is enough: the window never changes.
    static INSTALLED: AtomicBool = AtomicBool::new(false);
    if INSTALLED.swap(true, Ordering::AcqRel) {
        return;
    }
    // SAFETY: valid hwnd on its own thread (see above); `no_caption_proc` has
    // the `SUBCLASSPROC` signature and ABI and outlives the window.
    if unsafe { SetWindowSubclass(hwnd, Some(no_caption_proc), NO_CAPTION_SUBCLASS_ID, 0) } == 0 {
        INSTALLED.store(false, Ordering::Release);
    }
}

/// The subclass procedure: `WM_NCACTIVATE` goes on with lParam -1 ("do not
/// repaint the non-client area"; tao still reads wParam to track focus),
/// `WM_NCPAINT` is swallowed, the rest is untouched.
#[cfg(windows)]
unsafe extern "system" fn no_caption_proc(
    hwnd: windows_sys::Win32::Foundation::HWND,
    msg: u32,
    wparam: usize,
    lparam: isize,
    _id: usize,
    _data: usize,
) -> isize {
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{WM_NCACTIVATE, WM_NCDESTROY, WM_NCPAINT};

    // SAFETY: Windows calls this on the window's thread with its own hwnd;
    // `DefSubclassProc` passes the message down the chain, and the subclass
    // is removed on `WM_NCDESTROY` as the documentation requires.
    unsafe {
        match msg {
            WM_NCACTIVATE => DefSubclassProc(hwnd, msg, wparam, -1),
            WM_NCPAINT => 0,
            WM_NCDESTROY => {
                RemoveWindowSubclass(hwnd, Some(no_caption_proc), NO_CAPTION_SUBCLASS_ID);
                DefSubclassProc(hwnd, msg, wparam, lparam)
            }
            _ => DefSubclassProc(hwnd, msg, wparam, lparam),
        }
    }
}

/// macOS: sizes and positions the window directly in Cocoa's (NSScreen/NSWindow,
/// point-based) coordinate system, in a SINGLE `setFrame:` call.
///
/// This solves three separate problems at once:
///
/// 1) tao's `set_position` (see `util::window_position`) mixes up
///    `CGDisplay::main().pixels_high()` (Quartz, PIXELS) with the logical
///    (point) y value we send it; on scaled ("more space") resolutions the
///    result drifts from the real screen height.
///
/// 2) A race condition appears if size and position are given in SEPARATE
///    calls. `set_size` and the positioning here each go through the main
///    thread queue separately; if the size is processed AFTER, AppKit's
///    `setContentSize:` keeps the top-LEFT corner fixed and pushes the window
///    up. As the panel closed from 214pt down to 38pt, the notch would jump
///    exactly 176pt (=214-38) upward, off the top of the screen: "opened,
///    expanded, then vanished but still running". Giving the frame in one
///    atomic call ends this.
///
/// 3) `-setFrameTopLeftPoint:` (the method tao uses, and the first one we
///    tried) squeezes the window under the menu bar. `setFrame:` also goes
///    through `constrainFrameRect:toScreen:`; `allow_frames_over_menu_bar`
///    neutralizes that too.
///
/// NOTE: since the window is borderless, the frame size equals the content size.
#[cfg(target_os = "macos")]
fn place_macos(
    window: &WebviewWindow,
    width: f64,
    height: f64,
    top_offset: f64,
    hover: Option<HoverRect>,
) {
    let main_thread_window = window.clone();
    let _ = window.run_on_main_thread(move || {
        use objc2::runtime::AnyObject;
        use objc2::{class, msg_send};
        use objc2_foundation::{NSPoint, NSRect, NSSize};

        let Ok(ptr) = main_thread_window.ns_window() else {
            crate::log::line("place_macos: ns_window() failed");
            return;
        };
        if ptr.is_null() {
            crate::log::line("place_macos: ns_window() returned a null pointer");
            return;
        }

        // SAFETY: run_on_main_thread guarantees we're on the main thread.
        // `screen`, `frame`, and `setFrame:display:` exist on every NSWindow.
        unsafe {
            let ns_window = ptr as *mut AnyObject;

            // Index 0 of `NSScreen.screens` is always the screen physically
            // carrying the menu bar (the one listed first in System Settings
            // > Displays) -- that's the screen the notch can be on.
            // `NSScreen.mainScreen` is something DIFFERENT: "the screen
            // holding the key window"; since our window is never key, this
            // usually returned the wrong (external) monitor and moved the
            // notch there. `.screen` is also unreliable when `ns_window`
            // hasn't been placed on any screen yet; so we try screen 0
            // first, and only fall back to the window's own screen if that's
            // unavailable too.
            let screens: *mut AnyObject = msg_send![class!(NSScreen), screens];
            let mut screen: *mut AnyObject = if !screens.is_null() {
                msg_send![screens, objectAtIndex: 0usize]
            } else {
                std::ptr::null_mut()
            };
            if screen.is_null() {
                screen = msg_send![ns_window, screen];
            }
            if screen.is_null() {
                crate::log::line("place_macos: no screen found");
                return;
            }

            let screen_frame: NSRect = msg_send![screen, frame];
            let x = screen_frame.origin.x + (screen_frame.size.width - width) / 2.0;
            // Bottom-left corner (Cocoa's origin): top edge = top of screen -
            // top_offset, bottom-left = top edge - height.
            let y = screen_frame.origin.y + screen_frame.size.height - top_offset - height;

            let frame = NSRect::new(NSPoint::new(x, y), NSSize::new(width, height));
            let _: () = msg_send![ns_window, setFrame: frame, display: true];

            // The cursor watcher's target zone (see `watch_cursor`). Converted
            // to Quartz orientation: primary screen's top-left is (0,0), y
            // increases downward.
            //
            // The zone tracks the PANEL, not the window: the window carries
            // transparent slack on every side (see `HoverRect`), and hovering
            // empty air used to open the panel.
            //
            // We extend it downward by HOVER_SKIRT. The notch itself is a
            // physical hole: the cursor can never enter it FROM ABOVE, it
            // always approaches from below, and it's invisible while it's
            // behind the notch. Without this skirt, targeting the notch is
            // nearly impossible. It's kept small on purpose -- every point
            // here is a point of screen where the panel opens without the
            // cursor having reached the notch.
            const HOVER_SKIRT: f64 = 8.0;
            let panel = hover.unwrap_or(HoverRect {
                left: 0.0,
                width,
                height,
            });
            let top_down_y = screen_frame.size.height - (y + height);
            *HOT_ZONE.lock() = Some((
                x + panel.left,
                top_down_y,
                panel.width,
                panel.height + HOVER_SKIRT,
            ));

            // Did it actually land where we wanted? If the constraint comes
            // back (e.g. an AppKit update), log it -- this should never fire.
            let applied: NSRect = msg_send![ns_window, frame];
            if (applied.origin.x - x).abs() > 0.5 || (applied.origin.y - y).abs() > 0.5 {
                crate::log::line(&format!(
                    "place_macos: constraint override detected, wanted=({x},{y}) got=({},{})",
                    applied.origin.x, applied.origin.y
                ));
            }
        }
    });
}

/// The screen's actual notch dimensions (logical points).
///
/// On notch-less screens `has_notch` is false and width/height fall back to
/// reasonable defaults derived from the menu bar.
#[derive(Clone, Copy, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NotchMetrics {
    pub has_notch: bool,
    /// Width of the physical notch (a hole, not pixels).
    pub notch_width: f64,
    /// Height of the physical notch.
    pub notch_height: f64,
    /// Height of the menu bar strip.
    pub menu_bar_height: f64,
}

impl Default for NotchMetrics {
    fn default() -> Self {
        Self {
            has_notch: false,
            notch_width: 0.0,
            notch_height: 0.0,
            menu_bar_height: 24.0,
        }
    }
}

/// Reads the primary screen's notch dimensions. Always returns the default outside macOS.
// There's no `else` for `#[cfg]`, so a function that does one thing on macOS
// and another everywhere else is written as two blocks, and the first one ends
// in `return`. On macOS the second block is compiled out, which is why clippy
// sees a `return` as the last thing in the function and calls it needless --
// it is right about that, and it would still be right if the two blocks ever
// drifted apart. The `return` stays because it is what makes "the macOS path
// ends here" true no matter what gets added after these blocks later, and
// because reshaping macOS-only control flow is not something the Windows side
// of this project can compile, let alone test.
#[allow(clippy::needless_return)]
pub fn metrics(window: &WebviewWindow) -> NotchMetrics {
    #[cfg(target_os = "macos")]
    {
        return metrics_macos(window);
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = window;
        NotchMetrics::default()
    }
}

#[cfg(target_os = "macos")]
fn metrics_macos(window: &WebviewWindow) -> NotchMetrics {
    use std::sync::mpsc;

    let (tx, rx) = mpsc::channel();
    let main_thread_window = window.clone();
    let dispatched = window.run_on_main_thread(move || {
        let _ = main_thread_window;
        // SAFETY: run_on_main_thread guarantees we're on the main thread.
        let value = unsafe { read_metrics() };
        let _ = tx.send(value);
    });

    if dispatched.is_err() {
        return NotchMetrics::default();
    }
    // Don't lock up the UI if the main thread fails to process the message for some reason.
    rx.recv_timeout(std::time::Duration::from_secs(2))
        .unwrap_or_default()
}

#[cfg(target_os = "macos")]
unsafe fn read_metrics() -> NotchMetrics {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_foundation::NSRect;

    let screens: *mut AnyObject = msg_send![class!(NSScreen), screens];
    if screens.is_null() {
        return NotchMetrics::default();
    }
    let screen: *mut AnyObject = msg_send![screens, objectAtIndex: 0usize];
    if screen.is_null() {
        return NotchMetrics::default();
    }

    let frame: NSRect = msg_send![screen, frame];
    let (safe_top, left_w, right_w, menu_bar_height) = notch_geometry(screen, frame);

    let notch_width = if left_w > 0.0 && right_w > 0.0 {
        frame.size.width - left_w - right_w
    } else {
        0.0
    };

    NotchMetrics {
        has_notch: safe_top > 0.0 && notch_width > 0.0,
        notch_width,
        notch_height: safe_top.max(0.0),
        menu_bar_height,
    }
}

/// Reads the screen's raw notch dimensions:
/// `(safeAreaInsets.top, left ear width, right ear width, menu bar height)`.
///
/// `safeAreaInsets.top` is the notch's height on notched Macs (0 on
/// notch-less ones); `auxiliaryTopLeftArea` / `auxiliaryTopRightArea` are the
/// "ear" regions of the menu bar to the LEFT and RIGHT of the notch. The
/// notch's actual width = screen width - left ear - right ear. BoringNotch
/// uses exactly this same approach (see sizing/matters.swift). Both APIs are
/// macOS 12.1+, so they're guarded with `responds_to`; we return 0 otherwise.
#[cfg(target_os = "macos")]
unsafe fn notch_geometry(
    screen: *mut objc2::runtime::AnyObject,
    screen_frame: objc2_foundation::NSRect,
) -> (f64, f64, f64, f64) {
    use objc2::encode::{Encode, Encoding};
    use objc2::runtime::AnyObject;
    use objc2::{msg_send, sel};
    use objc2_foundation::NSRect;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct NSEdgeInsets {
        top: f64,
        left: f64,
        bottom: f64,
        right: f64,
    }

    // SAFETY: NSEdgeInsets is a plain C struct made of four CGFloats.
    unsafe impl Encode for NSEdgeInsets {
        const ENCODING: Encoding = Encoding::Struct(
            "NSEdgeInsets",
            &[
                Encoding::Double,
                Encoding::Double,
                Encoding::Double,
                Encoding::Double,
            ],
        );
    }

    let cls = (&*(screen as *const AnyObject)).class();

    let safe_top = if cls.responds_to(sel!(safeAreaInsets)) {
        let insets: NSEdgeInsets = msg_send![screen, safeAreaInsets];
        insets.top
    } else {
        0.0
    };

    let (left_w, right_w) = if cls.responds_to(sel!(auxiliaryTopLeftArea))
        && cls.responds_to(sel!(auxiliaryTopRightArea))
    {
        let left: NSRect = msg_send![screen, auxiliaryTopLeftArea];
        let right: NSRect = msg_send![screen, auxiliaryTopRightArea];
        (left.size.width, right.size.width)
    } else {
        (0.0, 0.0)
    };

    let visible: NSRect = msg_send![screen, visibleFrame];
    let menu_bar_height = (screen_frame.origin.y + screen_frame.size.height)
        - (visible.origin.y + visible.size.height);

    (safe_top, left_w, right_w, menu_bar_height)
}

/// BoringNotch's core trick: moving the window into a **dedicated CGS Space**.
///
/// No matter how high `NSWindow.level` is raised, AppKit still keeps the
/// window below the menu bar/notch. BoringNotch gets around this by opening a
/// hidden space with `CGSSpaceCreate` at absolute level `i32::MAX` and adding
/// the window to it (see boringNotch/private/CGSSpace.swift and
/// managers/NotchSpaceManager.swift). Since that space's level sits above the
/// layer the menu bar is drawn on, the window genuinely sits inside the notch
/// and can receive mouse events.
///
/// The symbols live in SkyLight.framework (also visible via CoreGraphics) and
/// are a private API, so they're resolved at runtime via `dlsym` rather than
/// at link time: if they disappear in some future OS version, the app won't
/// crash, this trick just gets disabled.
#[cfg(target_os = "macos")]
mod cgs {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use std::ffi::{c_char, c_int, c_void, CString};
    use std::sync::OnceLock;

    extern "C" {
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void;
    }
    const RTLD_NOW: c_int = 2;
    const SKYLIGHT: &str =
        "/System/Library/PrivateFrameworks/SkyLight.framework/Versions/A/SkyLight";

    /// Exactly matches BoringNotch's Swift signatures (proven to work there):
    /// connection and level are pointer-sized, the space id is a u64.
    type DefaultConnection = unsafe extern "C" fn() -> u64;
    type SpaceCreate = unsafe extern "C" fn(u64, isize, *const c_void) -> u64;
    type SpaceSetAbsoluteLevel = unsafe extern "C" fn(u64, u64, isize);
    type ShowSpaces = unsafe extern "C" fn(u64, *mut AnyObject);
    type WindowsToSpaces = unsafe extern "C" fn(u64, *mut AnyObject, *mut AnyObject);

    unsafe fn lookup(name: &str) -> *mut c_void {
        let sym = CString::new(name).unwrap();
        // First check symbols already loaded in the process; otherwise load
        // SkyLight explicitly.
        let found = dlsym(std::ptr::null_mut(), sym.as_ptr());
        if !found.is_null() {
            return found;
        }
        let path = CString::new(SKYLIGHT).unwrap();
        let handle = dlopen(path.as_ptr(), RTLD_NOW);
        if handle.is_null() {
            return std::ptr::null_mut();
        }
        dlsym(handle, sym.as_ptr())
    }

    /// (connection, space id) -- created once per process.
    static SPACE: OnceLock<Option<(u64, u64)>> = OnceLock::new();

    unsafe fn space() -> Option<(u64, u64)> {
        *SPACE.get_or_init(|| {
            let conn_fn = lookup("_CGSDefaultConnection");
            let create_fn = lookup("CGSSpaceCreate");
            let level_fn = lookup("CGSSpaceSetAbsoluteLevel");
            let show_fn = lookup("CGSShowSpaces");
            if conn_fn.is_null() || create_fn.is_null() || level_fn.is_null() || show_fn.is_null() {
                crate::log::line("cgs: symbols not found, skipping the notch space trick");
                return None;
            }

            let conn = std::mem::transmute::<*mut c_void, DefaultConnection>(conn_fn)();
            // Flag must be 1; passing 0 makes Finder draw desktop icons in this space.
            let space = std::mem::transmute::<*mut c_void, SpaceCreate>(create_fn)(
                conn,
                1,
                std::ptr::null(),
            );
            if space == 0 {
                crate::log::line("cgs: CGSSpaceCreate returned 0");
                return None;
            }
            std::mem::transmute::<*mut c_void, SpaceSetAbsoluteLevel>(level_fn)(
                conn,
                space,
                i32::MAX as isize,
            );
            std::mem::transmute::<*mut c_void, ShowSpaces>(show_fn)(conn, number_array(space));

            crate::log::line(&format!(
                "cgs: space created id={space} (level={})",
                i32::MAX
            ));
            Some((conn, space))
        })
    }

    /// A single-element `NSArray<NSNumber>` -- the CGS functions expect
    /// CFArray, and NSArray is toll-free bridged.
    unsafe fn number_array(value: u64) -> *mut AnyObject {
        let number: *mut AnyObject = msg_send![class!(NSNumber), numberWithUnsignedLongLong: value];
        msg_send![class!(NSArray), arrayWithObject: number]
    }

    unsafe fn move_window(ns_window: *mut AnyObject, symbol: &str, verb: &str) {
        let Some((conn, space)) = space() else { return };
        let func = lookup(symbol);
        if func.is_null() {
            crate::log::line(&format!("cgs: {symbol} not found"));
            return;
        }
        let window_number: isize = msg_send![ns_window, windowNumber];
        std::mem::transmute::<*mut c_void, WindowsToSpaces>(func)(
            conn,
            number_array(window_number as u64),
            number_array(space),
        );
        crate::log::line(&format!("cgs: window {window_number} space {space} {verb}"));
    }

    /// Adds the window to the notch space.
    pub unsafe fn join(ns_window: *mut AnyObject) {
        move_window(ns_window, "CGSAddWindowsToSpaces", "joined");
    }

    /// Removes the window from the notch space.
    ///
    /// Must be called BEFORE hiding. `orderOut:` drops the window's space
    /// membership on its own accord; if that membership is left half-done,
    /// showing the window again leaves it visible in both the normal space
    /// and our space, and it stops receiving mouse events ("doesn't expand
    /// after show/hide"). BoringNotch explicitly removes it too, with
    /// `undelegateWindow`, for the same reason.
    pub unsafe fn leave(ns_window: *mut AnyObject) {
        move_window(ns_window, "CGSRemoveWindowsFromSpaces", "left");
    }
}

/// Hides the notch.
///
/// A plain `hide()` is NOT enough: `orderOut:` leaves the window's membership
/// in the dedicated notch space half-finished, so when it's shown again it's
/// visible but doesn't receive mouse events ("doesn't expand after
/// show/hide"). We explicitly leave the space before hiding.
// See `metrics` for why the `return` inside the macOS block stays.
#[allow(clippy::needless_return)]
pub fn conceal(app: &AppHandle) {
    let Some(window) = window(app) else {
        return;
    };

    #[cfg(target_os = "macos")]
    {
        let main_thread_window = window.clone();
        let _ = window.run_on_main_thread(move || {
            let Ok(ptr) = main_thread_window.ns_window() else {
                return;
            };
            if ptr.is_null() {
                return;
            }
            // SAFETY: run_on_main_thread guarantees we're on the main thread.
            unsafe { cgs::leave(ptr as *mut objc2::runtime::AnyObject) };
            let _ = main_thread_window.hide();
            NOTCH_SHOWN.store(false, std::sync::atomic::Ordering::Release);
        });
        return;
    }

    #[cfg(not(target_os = "macos"))]
    let _ = window.hide();
}

/// Makes the notch visible.
///
/// A plain `show()` is NOT enough: while hidden, the window drops out of the
/// dedicated CGS space, and showing it again brought it back below the menu
/// bar, unstyled ("after clicking Hide, the notch never showed up again").
/// So after showing it, the level/space/position are re-applied.
pub fn reveal(app: &AppHandle) {
    let Some(window) = window(app) else {
        return;
    };
    let state = app.state::<crate::state::AppState>();
    let (show_on_all_spaces, placement) = {
        let config = state.config.read();
        (config.show_on_all_spaces, Placement::of(&config))
    };

    // macOS: the flag goes with the `show` (see `NOTCH_SHOWN`). Both are queued
    // ahead of what follows, so the order is the same from any thread.
    #[cfg(target_os = "macos")]
    {
        let main_thread_window = window.clone();
        let _ = window.run_on_main_thread(move || {
            let _ = main_thread_window.show();
            NOTCH_SHOWN.store(true, std::sync::atomic::Ordering::Release);
        });
    }
    #[cfg(not(target_os = "macos"))]
    let _ = window.show();
    apply_behaviour(&window, show_on_all_spaces);

    // Restore the size it had before it was hidden. Hiding does NOT unmount
    // the webview, so the frontend has no reason to re-report anything on the
    // way back -- its own state didn't change. Placing the startup pill here
    // was therefore permanent, not "only the first frame".
    replace(&window, placement);
}

/// Window behaviors applied on every startup and settings change.
pub fn apply_behaviour(window: &WebviewWindow, show_on_all_spaces: bool) {
    let _ = window.set_always_on_top(true);
    let _ = window.set_visible_on_all_workspaces(show_on_all_spaces);
    let _ = window.set_skip_taskbar(true);

    #[cfg(target_os = "macos")]
    raise_above_menu_bar(window);
}

/// On macOS, `alwaysOnTop` still stays below the menu bar. To actually sit
/// inside the notch, we raise the window's level to NSStatusWindowLevel (25).
///
/// This is the app's only Objective-C touchpoint; if it fails to compile,
/// emptying this function's body is enough for the rest of the app to keep
/// working (the notch just stays below the menu bar).
///
/// IMPORTANT: AppKit calls can only be made from the main thread.
/// `apply_behaviour` is also called from async commands like `save_config` /
/// `set_token`, which run in Tauri's background thread pool; calling
/// `msg_send` directly from there brought the whole app down with "not
/// called from main thread" (SIGABRT). `run_on_main_thread` hands the work
/// off to the event loop instead.
#[cfg(target_os = "macos")]
fn raise_above_menu_bar(window: &WebviewWindow) {
    let main_thread_window = window.clone();
    let _ = window.run_on_main_thread(move || {
        let window = main_thread_window;
        use objc2::msg_send;
        use objc2::runtime::AnyObject;

        // Same as BoringNotch: NSMainMenuWindowLevel (24) + 3.
        const NOTCH_WINDOW_LEVEL: isize = 27;

        let Ok(ptr) = window.ns_window() else {
            crate::log::line("raise_above_menu_bar: ns_window() failed");
            return;
        };
        if ptr.is_null() {
            crate::log::line("raise_above_menu_bar: ns_window() returned a null pointer");
            return;
        }

        // SAFETY: run_on_main_thread guarantees we're on the main thread;
        // ns_window() returns a valid NSWindow pointer, and setLevel: exists
        // on every NSWindow.
        unsafe {
            let ns_window = ptr as *mut AnyObject;
            let _: () = msg_send![ns_window, setLevel: NOTCH_WINDOW_LEVEL];
            allow_frames_over_menu_bar(&*ns_window);
            cgs::join(ns_window);
        }
    });
}

/// On `setFrame:`/`setContentSize:` calls, AppKit pushes the window BELOW the
/// menu bar via `-constrainFrameRect:toScreen:` (exactly 39pt down, on our
/// setup). Neither the window level nor the CGS space changes this; the
/// constraint lives inside NSWindow itself. BoringNotch never runs into this
/// because it uses `NSPanel` + `.nonactivatingPanel`; since tao hands us a
/// plain `NSWindow`, we get to the same result by neutralizing the method.
///
/// We use `class_replaceMethod`: it replaces the class's method table in
/// place, without touching any object's `isa`. (isa-swizzling, tried earlier,
/// collided with the isa swap tao/wry already does for KVO and sent the app
/// into a crash loop.)
#[cfg(target_os = "macos")]
unsafe fn allow_frames_over_menu_bar(ns_window: &objc2::runtime::AnyObject) {
    use objc2::encode::Encode;
    use objc2::ffi;
    use objc2::rc::autoreleasepool;
    use objc2::runtime::{AnyClass, AnyObject, MethodImplementation, Sel};
    use objc2::sel;
    use objc2_foundation::NSRect;
    use std::ffi::CString;
    use std::sync::Once;

    /// Returns the given rect unchanged: no constraint applied at all.
    extern "C-unwind" fn unconstrained(
        _this: &AnyObject,
        _cmd: Sel,
        frame: NSRect,
        _screen: *mut AnyObject,
    ) -> NSRect {
        frame
    }

    static ONCE: Once = Once::new();

    ONCE.call_once(|| {
        autoreleasepool(|_| {
            // The object's class can be `NSKVONotifying_TaoWindow` because of
            // KVO; the method has to be written onto the real base class (TaoWindow).
            let mut cls: &AnyClass = ns_window.class();
            while cls.name().to_string_lossy().starts_with("NSKVONotifying_") {
                match cls.superclass() {
                    Some(sup) => cls = sup,
                    None => break,
                }
            }

            let types = CString::new(format!(
                "{}{}{}{}{}",
                <NSRect as Encode>::ENCODING,
                <*mut AnyObject as Encode>::ENCODING,
                <Sel as Encode>::ENCODING,
                <NSRect as Encode>::ENCODING,
                <*mut AnyObject as Encode>::ENCODING,
            ))
            .unwrap();

            let imp = (unconstrained as extern "C-unwind" fn(_, _, _, _) -> _).__imp();

            // SAFETY: `cls` is a valid class obtained at runtime, and
            // `unconstrained`'s signature exactly matches
            // `-constrainFrameRect:toScreen:`.
            unsafe {
                ffi::class_replaceMethod(
                    cls as *const AnyClass as *mut AnyClass,
                    sel!(constrainFrameRect:toScreen:),
                    imp,
                    types.as_ptr(),
                );
            }

            crate::log::line(&format!(
                "allow_frames_over_menu_bar: constrainFrameRect neutralized on class {}",
                cls.name().to_string_lossy()
            ));
        });
    });
}

/// Opens the settings window; brings it to front if it's already open.
pub fn open_settings(app: &AppHandle) -> tauri::Result<()> {
    if let Some(window) = app.get_webview_window(SETTINGS_LABEL) {
        // If the window once loaded blank (got stuck on about:blank), it
        // used to stay white forever: we used to unconditionally reuse it.
        // Now we destroy the broken window and rebuild it instead.
        let healthy = window
            .url()
            .map(|u| {
                let u = u.as_str();
                u.contains("settings.html")
            })
            .unwrap_or(false);

        if healthy {
            let _ = window.unminimize();
            let _ = window.show();
            let _ = window.set_focus();
            return Ok(());
        }

        crate::log::line("settings window loaded blank, rebuilding it");
        let _ = window.destroy();
    }

    let settings = tauri::WebviewWindowBuilder::new(
        app,
        SETTINGS_LABEL,
        tauri::WebviewUrl::App("settings.html".into()),
    )
    .title("Vitaline — Settings")
    .inner_size(780.0, 760.0)
    .min_inner_size(560.0, 420.0)
    .resizable(true)
    .build()?;

    // The horizontal slider moves the notch live, without saving anything
    // (`commands::preview_notch_offset`). If this window goes away without a
    // Save, the bar is left wherever the slider was last dragged and only a
    // restart would put it back -- so the saved position is restored here.
    //
    // Registered per BUILD, not per open: the reuse path above returns before
    // reaching this, and closing the settings window destroys it, so each
    // live window gets exactly one handler.
    let handle = app.clone();
    settings.on_window_event(move |event| {
        if !matches!(event, tauri::WindowEvent::Destroyed) {
            return;
        }
        // `try_state` and a guard that ends with the statement: this runs on
        // a window event, where a panic would take the app down and a lock
        // held across `replace` would be one more chance to deadlock.
        let Some(state) = handle.try_state::<crate::state::AppState>() else {
            return;
        };
        let placement = Placement::of(&state.config.read());
        if let Some(window) = window(&handle) {
            replace(&window, placement);
        }
    });

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAPTOP: WorkArea = WorkArea {
        x: 0,
        y: 0,
        width: 2560,
    };

    fn at(top_offset: i32, horizontal_offset: i32) -> Placement {
        Placement {
            top_offset,
            horizontal_offset,
        }
    }

    fn frame(x: i32, y: i32, width: u32, height: u32) -> Frame {
        Frame {
            x,
            y,
            width,
            height,
        }
    }

    /// The frame for a window that IS the panel (no slack): the values
    /// measured on Windows, and what Linux gets.
    fn frame_of(area: WorkArea, scale: f64, size: (u32, u32), placement: Placement) -> Frame {
        notch_frame(area, scale, size, 0.0, placement)
    }

    /// A Windows window: the open panel (`open` wide) plus 26 of slack.
    fn window_of(area: WorkArea, scale: f64, open: u32, placement: Placement) -> Frame {
        notch_frame(area, scale, (open + 52, 66), 26.0, placement)
    }

    fn panel(left: f64, width: f64, height: f64) -> Option<HoverRect> {
        Some(HoverRect {
            left,
            width,
            height,
        })
    }

    #[test]
    fn a_notch_hidden_under_the_cursor_emits_one_leave() {
        assert_eq!(hover_step(false, true, None), (false, Some(false)));
        assert_eq!(hover_step(false, false, None), (false, None));
    }

    #[test]
    fn a_hidden_notch_stays_silent_whatever_the_cursor_does() {
        for inside in [None, Some(true), Some(false)] {
            assert_eq!(
                hover_step(false, false, inside),
                (false, None),
                "{inside:?}"
            );
        }
    }

    #[test]
    fn a_notch_shown_again_under_the_cursor_emits_an_enter() {
        let (was_inside, _) = hover_step(false, true, None);
        assert_eq!(hover_step(true, was_inside, Some(true)), (true, Some(true)));
    }

    #[test]
    fn a_shown_notch_emits_only_changes() {
        for (was, inside, expected) in [
            (false, Some(false), (false, None)),
            (false, Some(true), (true, Some(true))),
            (true, Some(true), (true, None)),
            (true, Some(false), (false, Some(false))),
            // No reading (no zone or cursor yet): nothing changes.
            (true, None, (true, None)),
        ] {
            assert_eq!(hover_step(true, was, inside), expected, "{was} {inside:?}");
        }
    }

    // The expected values are the rects measured on Windows.

    #[test]
    fn centred_on_the_work_area_at_its_scale() {
        assert_eq!(
            frame_of(LAPTOP, 1.25, (240, 66), at(0, 0)),
            frame(1130, 0, 300, 83)
        );
        assert_eq!(
            frame_of(LAPTOP, 1.25, (900, 66), at(0, 0)),
            frame(717, 0, 1125, 83)
        );
        let uhd = WorkArea {
            x: 0,
            y: 0,
            width: 3840,
        };
        assert_eq!(
            frame_of(uhd, 1.5, (240, 66), at(0, 0)),
            frame(1740, 0, 360, 99)
        );
        let plain = WorkArea {
            x: 0,
            y: 0,
            width: 1920,
        };
        assert_eq!(
            frame_of(plain, 1.0, (240, 66), at(0, 0)),
            frame(840, 0, 240, 66)
        );
    }

    #[test]
    fn offsets_are_scaled_and_clamped_flush_to_the_edges() {
        assert_eq!(frame_of(LAPTOP, 1.25, (240, 66), at(0, -5000)).x, 0);
        assert_eq!(frame_of(LAPTOP, 1.25, (240, 66), at(0, 5000)).x, 2260);
        assert_eq!(frame_of(LAPTOP, 1.25, (900, 66), at(0, 5000)).x, 1435);
        // A small nudge is scaled: 100 logical px is 125 physical.
        assert_eq!(frame_of(LAPTOP, 1.25, (240, 66), at(0, 100)).x, 1255);
        assert_eq!(frame_of(LAPTOP, 1.25, (240, 66), at(400, 0)).y, 500);
    }

    #[test]
    fn a_work_area_that_does_not_start_at_zero() {
        // The laptop below a primary 4K screen, and a taskbar on the left.
        let below = WorkArea {
            x: 585,
            y: 2160,
            width: 2560,
        };
        assert_eq!(
            frame_of(below, 1.25, (240, 66), at(0, 0)),
            frame(1715, 2160, 300, 83)
        );
        let left_of_primary = WorkArea {
            x: -1920,
            y: 0,
            width: 1920,
        };
        assert_eq!(
            frame_of(left_of_primary, 1.0, (240, 66), at(0, -5000)).x,
            -1920
        );
        assert_eq!(
            frame_of(left_of_primary, 1.0, (240, 66), at(0, 5000)).x,
            -240
        );
    }

    #[test]
    fn a_work_area_above_the_primary_or_below_a_top_taskbar() {
        // The 4K screen above the laptop, as seen with it as the primary, and a
        // taskbar docked at the top (the work area starts 48 px down).
        let above = WorkArea {
            x: -586,
            y: -2160,
            width: 3840,
        };
        assert_eq!(
            frame_of(above, 1.5, (240, 66), at(0, 0)),
            frame(1154, -2160, 360, 99)
        );
        assert_eq!(frame_of(above, 1.5, (240, 66), at(10, 0)).y, -2145);
        let under_taskbar = WorkArea {
            x: 0,
            y: 48,
            width: 1920,
        };
        assert_eq!(
            frame_of(under_taskbar, 1.0, (240, 66), at(0, 0)),
            frame(840, 48, 240, 66)
        );
    }

    #[test]
    fn a_window_wider_than_the_work_area_starts_at_its_left_edge() {
        let small = WorkArea {
            x: 100,
            y: 0,
            width: 800,
        };
        for offset in [-5000, 0, 5000] {
            assert_eq!(
                frame_of(small, 1.0, (900, 66), at(0, offset)).x,
                100,
                "{offset}"
            );
        }
    }

    #[test]
    fn frames_a_pixel_apart_are_the_same() {
        let a = frame(1130, 0, 300, 83);
        assert!(same_frame(a, frame(1131, 0, 299, 82)));
        assert!(!same_frame(a, frame(1132, 0, 300, 83)));
        assert!(!same_frame(a, frame(1130, 0, 360, 99)));
    }

    #[test]
    fn the_window_is_placed_for_the_open_panel() {
        // 700 wide open, 26 of slack each side: 752.
        let centred = window_of(LAPTOP, 1.0, 700, at(0, 0));
        assert_eq!(centred, frame((2560 - 700) / 2 - 26, 0, 752, 66));
        // Clamped: the OPEN panel is flush, so the window sticks out by the slack.
        assert_eq!(window_of(LAPTOP, 1.0, 700, at(0, -5000)).x, -26);
        assert_eq!(window_of(LAPTOP, 1.0, 700, at(0, 5000)).x, 2560 - 700 - 26);
        // At 125 % the slack is 33 physical px (32.5 rounded).
        let scaled = window_of(LAPTOP, 1.25, 700, at(0, 0));
        assert_eq!(scaled.width, (752.0f64 * 1.25) as u32);
        // 940 wide: the open panel is 940 - 2 * 33 = 874.
        assert_eq!(scaled.x, (2560 - 874) / 2 - 33);
    }

    #[test]
    fn the_window_does_not_move_with_the_bar_width() {
        // Only the open panel decides it: the same open width, any collapsed one.
        let a = window_of(LAPTOP, 1.0, 900, at(0, 120));
        let b = notch_frame(LAPTOP, 1.0, (952, 300), 26.0, at(0, 120));
        assert_eq!((a.x, a.width), (b.x, b.width));
    }

    /// The frontend's rule for the panel's left, in window px.
    fn panel_left(space: NotchSpace, width: f64) -> f64 {
        (space.center - width / 2.0).clamp(
            space.area_left,
            (space.area_right - width).max(space.area_left),
        )
    }

    #[test]
    fn the_panel_left_follows_the_window_for_every_width() {
        for (scale, offset) in [
            (1.0, 0),
            (1.25, 100),
            (1.5, -5000),
            (1.0, 5000),
            (1.25, -80),
        ] {
            let area = LAPTOP;
            let frame = window_of(area, scale, 700, at(0, offset));
            let space = notch_space(area, scale, frame, at(0, offset));
            // The open panel sits at the slack, whatever the clamp did.
            let open = panel_left(space, 700.0);
            assert!((open - 26.0).abs() <= 1.0, "{scale} {offset}: {open}");
            // A collapsed bar is clamped to the screen, not to the window.
            let bar = panel_left(space, 240.0);
            let on_screen = frame.x as f64 / scale + bar;
            let screen = area.x as f64 / scale;
            assert!(on_screen >= screen - 1.0, "{scale} {offset}");
            assert!(
                on_screen + 240.0 <= (area.x as f64 + area.width as f64) / scale + 1.0,
                "{scale} {offset}"
            );
        }
    }

    #[test]
    fn a_collapsed_bar_reaches_the_edge_the_open_panel_cannot() {
        let space = notch_space(
            LAPTOP,
            1.0,
            window_of(LAPTOP, 1.0, 700, at(0, 5000)),
            at(0, 5000),
        );
        // Screen right edge is area_right; the bar ends flush against it.
        assert_eq!(panel_left(space, 240.0) + 240.0, space.area_right);
        assert_eq!(panel_left(space, 700.0) + 700.0, space.area_right);
        let left = notch_space(
            LAPTOP,
            1.0,
            window_of(LAPTOP, 1.0, 700, at(0, -5000)),
            at(0, -5000),
        );
        assert_eq!(panel_left(left, 240.0), left.area_left);
    }

    /// A 240 bar in the middle of a 752 window on the laptop: window x 1154,
    /// the panel at 26..266 inside it, 34 high.
    fn bar_region(spring: bool) -> Option<(HoverRect, bool, bool)> {
        panel(26.0, 240.0, 34.0).map(|rect| (rect, spring, false))
    }

    #[test]
    fn at_rest_the_region_is_the_visible_panel_only() {
        let f = frame(1154, 0, 752, 60);
        assert_eq!(
            region_rect(f, LAPTOP, 1.0, 26.0, bar_region(false)),
            (26, 0, 266, 34)
        );
        // Scaled, rounded.
        let f = frame(1154, 0, 940, 75);
        assert_eq!(
            region_rect(f, LAPTOP, 1.25, 26.0, bar_region(false)),
            (33, 0, 333, 43)
        );
    }

    #[test]
    fn an_expanded_panel_keeps_room_for_its_shadow_at_rest() {
        let f = frame(1154, 0, 752, 326);
        let open = |expanded| {
            Some((
                HoverRect {
                    left: 26.0,
                    width: 700.0,
                    height: 300.0,
                },
                false,
                expanded,
            ))
        };
        // Collapsed: nothing around it. Expanded: 16 left, right and below.
        assert_eq!(
            region_rect(f, LAPTOP, 1.0, 26.0, open(false)),
            (26, 0, 726, 300)
        );
        assert_eq!(
            region_rect(f, LAPTOP, 1.0, 26.0, open(true)),
            (10, 0, 742, 316)
        );
        // Scaled like the rest.
        let f = frame(1154, 0, 940, 408);
        let (left, _, _, bottom) = region_rect(f, LAPTOP, 1.25, 26.0, open(true));
        assert_eq!((left, bottom), (33 - 20, 375 + 20));
        // Against a clamped edge the pad stops at the work area.
        let f = frame(-26, 0, 752, 326);
        assert_eq!(
            region_rect(f, LAPTOP, 1.0, 26.0, open(true)),
            (26, 0, 742, 316)
        );
    }

    #[test]
    fn during_a_spring_the_region_adds_the_slack() {
        let f = frame(1154, 0, 752, 60);
        // The union of the shapes (here the open one, 0..752 at 300 high) is
        // what the frontend reports; Rust adds 26 left, right and below.
        let open = Some((
            HoverRect {
                left: 26.0,
                width: 700.0,
                height: 300.0,
            },
            true,
            true,
        ));
        let f_open = frame(1154, 0, 752, 326);
        assert_eq!(
            region_rect(f_open, LAPTOP, 1.0, 26.0, open),
            (0, 0, 752, 326)
        );
        assert_eq!(
            region_rect(f, LAPTOP, 1.0, 26.0, bar_region(true)),
            (0, 0, 292, 60)
        );
    }

    #[test]
    fn the_region_never_leaves_the_work_area_or_the_window() {
        // A bar flush against the left edge: the window sticks out by 26.
        let f = frame(-26, 0, 752, 60);
        let flush = panel(26.0, 240.0, 34.0).map(|rect| (rect, true, false));
        // Springing, the left slack would reach 26 px past the screen: clamped.
        assert_eq!(region_rect(f, LAPTOP, 1.0, 26.0, flush), (26, 0, 292, 60));
        // Right edge, with a second monitor to the right of the work area.
        let f = frame(2560 - 700 - 26, 0, 752, 60);
        let bar = panel(486.0, 240.0, 34.0).map(|rect| (rect, true, false));
        let (_, _, right, _) = region_rect(f, LAPTOP, 1.0, 26.0, bar);
        assert_eq!(right, 726);
        // Work area that is not at 0 (a taskbar on the left).
        let area = WorkArea {
            x: 48,
            y: 0,
            width: 1872,
        };
        let f = frame(22, 0, 752, 60);
        let (left, _, _, _) = region_rect(f, area, 1.0, 26.0, flush);
        assert_eq!(left, 26);
        // No report yet: the window, clamped the same way.
        assert_eq!(region_rect(f, area, 1.0, 26.0, None), (26, 0, 752, 60));
    }

    fn zone_for(area: WorkArea, scale: f64, size: (u32, u32), hover: Option<HoverRect>) -> Zone {
        let frame = notch_frame(area, scale, size, 26.0, at(0, 0));
        hover_zone(frame, scale, hover)
    }

    #[test]
    fn the_hover_zone_is_the_panel_at_each_scale() {
        // A 240 bar centred in a 752 window: it starts 256 px in.
        for (scale, width) in [(1.0, 240.0), (1.25, 300.0), (1.5, 360.0)] {
            let zone = zone_for(LAPTOP, scale, (752, 66), panel(256.0, 240.0, 40.0));
            assert_eq!(zone.width, width, "{scale}");
            assert_eq!(zone.height, (40.0 * scale).round(), "{scale}");
            assert_eq!(zone.x + zone.width / 2.0, 1280.0, "{scale}");
        }
    }

    #[test]
    fn the_slack_does_not_open_the_zone() {
        let zone = zone_for(LAPTOP, 1.0, (752, 66), panel(256.0, 240.0, 40.0));
        // Panel spans 1160..1400, y 0..40.
        assert_eq!(zone.x, 1160.0);
        assert!(zone_contains(zone, 1280.0, 10.0));
        assert!(zone_contains(zone, 1160.0, 0.0));
        assert!(!zone_contains(zone, 1150.0, 10.0));
        assert!(!zone_contains(zone, 1410.0, 10.0));
        assert!(!zone_contains(zone, 1280.0, 50.0));
    }

    #[test]
    fn the_zone_follows_a_work_area_that_does_not_start_at_zero() {
        let below = WorkArea {
            x: 585,
            y: 2160,
            width: 2560,
        };
        let zone = zone_for(below, 1.25, (752, 66), panel(256.0, 240.0, 40.0));
        assert_eq!(zone.y, 2160.0);
        assert_eq!(zone.x + zone.width / 2.0, 585.0 + 1280.0);
        assert!(zone_contains(zone, 585.0 + 1280.0, 2165.0));
        assert!(!zone_contains(zone, 1280.0, 5.0));
    }

    #[test]
    fn without_a_report_the_zone_is_the_whole_window() {
        let frame = frame(100, 0, 268, 34);
        assert_eq!(
            hover_zone(frame, 1.0, None),
            Zone {
                x: 100.0,
                y: 0.0,
                width: 268.0,
                height: 34.0
            }
        );
    }
}
