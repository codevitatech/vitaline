//! Menu bar / system tray icon.
//!
//! The icon is the Vitaline V, drawn at runtime by `mark.rs` in the bar's own
//! colour, with a red badge while the overall status is failed. Passing,
//! running and waiting show no colour.

use std::sync::OnceLock;

use parking_lot::Mutex;
use tauri::image::Image;
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{TrayIcon, TrayIconBuilder};
use tauri::{AppHandle, Emitter, Manager};

use crate::model::{tone_of, DisplayMode, Snapshot, Tone};
use crate::state::AppState;
use crate::{mark, notch, widget};

pub const TRAY_ID: &str = "vitaline";
pub const TOGGLE_EVENT: &str = "notch://toggle";

/// The "Widget mode" item, kept so its checkmark can follow a mode change that
/// happened somewhere else (the settings window, either surface's own button).
/// muda flips the mark itself when the item is CLICKED; every other path has to
/// come back through `sync_mode`.
static MODE_ITEM: OnceLock<CheckMenuItem<tauri::Wry>> = OnceLock::new();

/// The (colour, failed) pair of the icon on show, so that a poll which changes
/// neither does not redraw and set it again.
static SHOWN: Mutex<Option<([u8; 3], bool)>> = Mutex::new(None);

pub fn build(app: &AppHandle) -> tauri::Result<()> {
    let on_widget = app.state::<AppState>().config.read().display_mode == DisplayMode::Widget;

    // Deliberately not "Show / hide notch" any more: which surface this acts
    // on depends on the mode, and naming one of them was misleading.
    let toggle = MenuItem::with_id(app, "toggle", "Show / hide", true, None::<&str>)?;
    let mode = CheckMenuItem::with_id(app, "mode", "Widget mode", true, on_widget, None::<&str>)?;
    let refresh = MenuItem::with_id(app, "refresh", "Refresh now", true, None::<&str>)?;
    let settings = MenuItem::with_id(app, "settings", "Settings…", true, None::<&str>)?;
    let separator = PredefinedMenuItem::separator(app)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;

    let menu = Menu::with_items(
        app,
        &[&toggle, &mode, &refresh, &settings, &separator, &quit],
    )?;
    let _ = MODE_ITEM.set(mode);

    // The item starts with its image: without one, Linux points at a file that
    // is not written yet and Windows adds an empty slot.
    let colour = mark_colour(None, false);

    TrayIconBuilder::with_id(TRAY_ID)
        .icon(mark_image(colour, false))
        .icon_as_template(true)
        .tooltip("Vitaline")
        .menu(&menu)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "toggle" => toggle_surface(app),
            "mode" => switch_mode(app),
            "refresh" => {
                let app = app.clone();
                tauri::async_runtime::spawn(async move {
                    crate::refresh::refresh_and_publish(&app).await;
                });
            }
            "settings" => {
                let _ = notch::open_settings(app);
            }
            "quit" => {
                crate::log::line("tray Quit selected");
                app.exit(0);
            }
            _ => {}
        })
        .build(app)?;
    *SHOWN.lock() = Some((colour, false));

    Ok(())
}

/// Acts on whichever surface the current mode uses.
fn toggle_surface(app: &AppHandle) {
    // The mode is copied out in its OWN statement on purpose. Matching on
    // `config.read()` directly keeps the read guard alive across the arms, and
    // the widget path takes the same lock again further down -- a recursive
    // read that deadlocks as soon as any thread is waiting to write. The same
    // trap is documented at `notch::replace`.
    let mode = app.state::<AppState>().config.read().display_mode;
    match mode {
        DisplayMode::Notch => toggle_notch(app),
        DisplayMode::Widget => toggle_widget(app),
    }
}

/// Shows the notch if it's hidden; tells the frontend to "open then close" if it's visible.
fn toggle_notch(app: &AppHandle) {
    let Some(window) = notch::window(app) else {
        return;
    };
    match window.is_visible() {
        Ok(true) => {
            let _ = app.emit(TOGGLE_EVENT, ());
        }
        _ => {
            // Plain show() isn't enough: it drops out of the notch space while hidden.
            notch::reveal(app);
        }
    }
}

/// Plain show/hide -- the widget has no collapsed state to toggle into.
fn toggle_widget(app: &AppHandle) {
    let visible = widget::window(app)
        .and_then(|window| window.is_visible().ok())
        .unwrap_or(false);
    if let Err(err) = widget::set_visible(app, !visible) {
        crate::log::line(&format!("tray: widget could not be toggled: {err}"));
    }
}

/// Flips the mode from the tray. muda has already flipped the item's checkmark
/// by the time this runs, so the mark is re-set from the value that was
/// actually persisted -- a failed save leaves the menu honest.
fn switch_mode(app: &AppHandle) {
    let current = app.state::<AppState>().config.read().display_mode;
    let next = match current {
        DisplayMode::Notch => DisplayMode::Widget,
        DisplayMode::Widget => DisplayMode::Notch,
    };

    {
        let state = app.state::<AppState>();
        state.config.write().display_mode = next;
    }
    let config = app.state::<AppState>().config.read().clone();
    if let Err(err) = crate::config::save(app, &config) {
        crate::log::line(&format!("tray: display mode could not be saved: {err}"));
    }

    // Emitted for the settings window, whose mode radio would otherwise show
    // a value that's no longer true.
    let _ = app.emit(crate::commands::CONFIG_EVENT, config);
    widget::apply_mode(app);
}

/// Puts the tray's checkmark back in step with the config. Called from
/// `widget::apply_mode`, which every mode change funnels through.
pub fn sync_mode(mode: DisplayMode) {
    if let Some(item) = MODE_ITEM.get() {
        let _ = item.set_checked(mode == DisplayMode::Widget);
    }
}

/// Refreshes the tray icon and tooltip text to match the current status.
pub fn update(app: &AppHandle, snapshot: &Snapshot) {
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return;
    };

    set_mark(&tray, tone_of(&snapshot.overall) == Tone::Bad);
    let _ = tray.set_tooltip(Some(tooltip(snapshot)));

    // On macOS we can write a short summary next to the icon; on other
    // platforms the tray title isn't shown.
    #[cfg(target_os = "macos")]
    {
        let failed = count(snapshot, Tone::Bad);
        let running = count(snapshot, Tone::Busy);
        let title = if failed > 0 {
            format!("{failed} ✗")
        } else if running > 0 {
            format!("{running} ●")
        } else {
            String::new()
        };
        let _ = tray.set_title(Some(title));
    }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn count(snapshot: &Snapshot, want: Tone) -> usize {
    snapshot
        .projects
        .iter()
        .filter(|p| {
            let status = if p.error.is_some() {
                "failed"
            } else {
                p.pipeline.as_ref().map_or("none", |pl| pl.status.as_str())
            };
            tone_of(status) == want
        })
        .count()
}

fn tooltip(snapshot: &Snapshot) -> String {
    if snapshot.projects.is_empty() {
        return "Vitaline — no watched projects".to_string();
    }

    let mut lines = vec![format!("Vitaline — {}", snapshot.overall)];
    for entry in snapshot.projects.iter().take(8) {
        let name = entry
            .project
            .label
            .clone()
            .or_else(|| entry.pipeline.as_ref().map(|p| p.project_name.clone()))
            .unwrap_or_else(|| entry.project.id.clone());
        let status = entry
            .error
            .as_deref()
            .map(|_| "error")
            .or(entry.pipeline.as_ref().map(|p| p.status.as_str()))
            .unwrap_or("no pipeline");
        lines.push(format!("{name}: {status}"));
    }
    lines.join("\n")
}

/// The V's colour on the current bar. The bar's theme is read here, on every
/// refresh, so a theme change is picked up without a timer of its own. `tray`
/// is only needed for a failed icon on macOS.
#[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
fn mark_colour(tray: Option<&TrayIcon>, failed: bool) -> [u8; 3] {
    // A macOS template image is painted by the system (black on a light menu
    // bar, white on a dark one) but has no colours, so the badged icon cannot
    // be one and takes the bar's colour itself.
    #[cfg(target_os = "macos")]
    let (platform, dark_bar) = (
        mark::Platform::MacOs,
        failed && tray.is_some_and(menu_bar_is_dark),
    );
    #[cfg(windows)]
    let (platform, dark_bar) = (
        mark::Platform::Windows,
        mark::taskbar_is_dark(system_uses_light_theme()),
    );
    #[cfg(not(any(target_os = "macos", windows)))]
    let (platform, dark_bar) = (mark::Platform::Linux, true);

    mark::v_colour(platform, dark_bar)
}

fn mark_image(colour: [u8; 3], failed: bool) -> Image<'static> {
    let size = mark::ICON_SIZE;
    let buffer = mark::render(size, mark::ICON_MARGIN, colour, failed);
    Image::new_owned(buffer, size as u32, size as u32)
}

/// Redraws the icon if the bar's colour or the failed state has changed.
fn set_mark(tray: &TrayIcon, failed: bool) {
    let colour = mark_colour(Some(tray), failed);
    // Held across the set, so two refreshes finishing together cannot leave
    // `SHOWN` disagreeing with the icon. The tray calls hop to the main thread,
    // which is safe because only the async refresh comes here.
    let mut shown = SHOWN.lock();
    if *shown == Some((colour, failed)) {
        return;
    }
    // Image and template flag together: set one after the other, macOS draws
    // the icon twice and it flickers. Elsewhere the flag does nothing.
    match tray.set_icon_with_as_template(Some(mark_image(colour, failed)), !failed) {
        Ok(()) => *shown = Some((colour, failed)),
        Err(err) => crate::log::line(&format!("tray: icon could not be set: {err}")),
    }
}

/// Whether the menu bar draws its contents light-on-dark. Asked of the status
/// item's button, because the menu bar's tint follows the wallpaper and can
/// differ from the app's theme. `false` if there is no status item to ask.
#[cfg(target_os = "macos")]
fn menu_bar_is_dark(tray: &TrayIcon) -> bool {
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;

    tray.with_inner_tray_icon(|inner| {
        let item = inner.ns_status_item()?;
        // SAFETY: documented AppKit getters, run on the main thread by
        // `with_inner_tray_icon`. The name is read before its NSString drops.
        unsafe {
            let button: Option<Retained<AnyObject>> = msg_send![&*item, button];
            let appearance: Option<Retained<AnyObject>> = msg_send![&*button?, effectiveAppearance];
            let name: Option<Retained<AnyObject>> = msg_send![&*appearance?, name];
            let name = name?;
            let utf8: *const std::ffi::c_char = msg_send![&*name, UTF8String];
            if utf8.is_null() {
                return None;
            }
            // NSAppearanceNameDarkAqua, NSAppearanceNameVibrantDark, and their
            // high-contrast variants.
            let name = std::ffi::CStr::from_ptr(utf8).to_string_lossy();
            Some(name.contains("Dark"))
        }
    })
    .ok()
    .flatten()
    .unwrap_or(false)
}

/// The taskbar's theme switch, or `None` when the value is not there.
#[cfg(windows)]
fn system_uses_light_theme() -> Option<u32> {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};

    let wide = |text: &str| text.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let key = wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let name = wide("SystemUsesLightTheme");
    let mut value = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: both strings are NUL-terminated and outlive the call, and `value`
    // and `size` describe the same four writable bytes.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&mut value as *mut u32).cast(),
            &mut size,
        )
    };
    (status == 0).then_some(value)
}

/// Writes a temporary tooltip to the tray while the app is starting.
pub fn set_starting(app: &AppHandle) {
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let _ = tray.set_tooltip(Some("Vitaline — connecting…"));
    }
}
