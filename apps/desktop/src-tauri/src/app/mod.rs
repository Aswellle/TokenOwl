use crate::commands;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tauri::{
    AppHandle, Emitter, Manager, State,
    menu::{MenuBuilder, MenuEvent, MenuItemBuilder},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
};
use tauri_plugin_updater::UpdaterExt;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowPosition {
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Default)]
struct RuntimeState {
    bubble_position: Option<WindowPosition>,
}

/// Geometry the dashboard needs to start its expansion from the bubble.
///
/// The two windows are separate native surfaces, so the "morph" is a handoff:
/// Rust reports where the bubble sits (in dashboard-window coordinates, which
/// is what the webview can draw against) and the dashboard grows out of that
/// point while the bubble fades. Sending the rect rather than a bare point
/// keeps the origin correct on multi-monitor setups and after a drag.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct MorphAnchor {
    /// Bubble center X in dashboard client coordinates (CSS pixels).
    x: f64,
    /// Bubble center Y in dashboard client coordinates (CSS pixels).
    y: f64,
    /// Bubble diameter in CSS pixels.
    diameter: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct UpdateInfo {
    version: String,
    notes: Option<String>,
    published_at: Option<String>,
}

#[tauri::command]
fn get_bubble_position(state: State<'_, Arc<Mutex<RuntimeState>>>) -> Option<WindowPosition> {
    state.lock().ok()?.bubble_position.clone()
}

#[tauri::command]
fn save_bubble_position(
    position: WindowPosition,
    state: State<'_, Arc<Mutex<RuntimeState>>>,
) -> Result<(), String> {
    let mut runtime = state
        .lock()
        .map_err(|_| "runtime state unavailable".to_string())?;
    runtime.bubble_position = Some(position);
    Ok(())
}

/// Where the bubble currently sits, expressed in dashboard-window CSS pixels.
///
/// Both windows report *physical* positions, so the math is: bubble center in
/// physical space → subtract the dashboard's client origin (its outer position
/// plus decorations, which are none here) → divide by the scale factor of the
/// dashboard's monitor. Falls back to the bubble's saved position when the
/// window is not realized yet (e.g. the tray opened the dashboard first).
///
/// `clamp_to_dashboard` keeps the anchor inside the dashboard's rect: a
/// collapse toward a bubble parked far off the dashboard would otherwise
/// shrink toward a point the user cannot see, reading as a plain pop-out.
fn morph_anchor(app: &AppHandle, clamp_to_dashboard: bool) -> Option<MorphAnchor> {
    let bubble = app.get_webview_window("bubble")?;
    let dashboard = app.get_webview_window("main")?;
    let bubble_position = bubble.outer_position().ok()?;
    let bubble_size = bubble.outer_size().ok()?;
    let dashboard_position = dashboard.outer_position().ok()?;
    let dashboard_size = dashboard.outer_size().ok()?;
    let scale = dashboard.scale_factor().ok()?;
    let scale = if scale > 0.0 { scale } else { 1.0 };

    let bubble_center_x = f64::from(bubble_position.x) + f64::from(bubble_size.width) / 2.0;
    let bubble_center_y = f64::from(bubble_position.y) + f64::from(bubble_size.height) / 2.0;
    let dashboard_origin_x = f64::from(dashboard_position.x);
    let dashboard_origin_y = f64::from(dashboard_position.y);

    let mut x = (bubble_center_x - dashboard_origin_x) / scale;
    let mut y = (bubble_center_y - dashboard_origin_y) / scale;
    if clamp_to_dashboard {
        let width = f64::from(dashboard_size.width) / scale;
        let height = f64::from(dashboard_size.height) / scale;
        let (clamped_x, clamped_y) = clamp_anchor_to_rect(x, y, width, height);
        x = clamped_x;
        y = clamped_y;
    }

    Some(MorphAnchor {
        x,
        y,
        diameter: f64::from(bubble_size.width) / scale,
    })
}

/// Centers a window of `size` on `center`, clamped so it stays fully inside
/// the monitor rect (`bounds_origin` + `bounds_size`). A monitor smaller than
/// the window aligns the window to the monitor origin instead. Pure so the
/// geometry stays unit-testable without a live window.
fn centered_origin(
    center: (i32, i32),
    size: (i32, i32),
    bounds_origin: (i32, i32),
    bounds_size: (i32, i32),
) -> (i32, i32) {
    let x = center.0 - size.0 / 2;
    let y = center.1 - size.1 / 2;
    let max_x = if bounds_size.0 > size.0 {
        bounds_origin.0 + (bounds_size.0 - size.0)
    } else {
        bounds_origin.0
    };
    let max_y = if bounds_size.1 > size.1 {
        bounds_origin.1 + (bounds_size.1 - size.1)
    } else {
        bounds_origin.1
    };
    (
        x.clamp(bounds_origin.0, max_x),
        y.clamp(bounds_origin.1, max_y),
    )
}

/// Clamps a morph anchor into the dashboard's client rect. Pure, unit-tested.
fn clamp_anchor_to_rect(x: f64, y: f64, width: f64, height: f64) -> (f64, f64) {
    (x.clamp(0.0, width), y.clamp(0.0, height))
}

/// Moves the dashboard so the bubble's center lands inside it (centered when
/// the monitor is large enough), which is what makes the expand morph's origin
/// circle a real point on the dashboard surface instead of a spot off-window
/// where the animation would be invisible and the window would just pop in.
fn center_dashboard_on_bubble(dashboard: &tauri::WebviewWindow, bubble: &tauri::WebviewWindow) {
    let Ok(bubble_position) = bubble.outer_position() else {
        return;
    };
    let Ok(bubble_size) = bubble.outer_size() else {
        return;
    };
    let Ok(dashboard_size) = dashboard.outer_size() else {
        return;
    };
    let monitor = bubble
        .current_monitor()
        .ok()
        .flatten()
        .or_else(|| dashboard.current_monitor().ok().flatten());
    let Some(monitor) = monitor else {
        return;
    };
    let center = (
        bubble_position.x + i32::try_from(bubble_size.width).unwrap_or(0) / 2,
        bubble_position.y + i32::try_from(bubble_size.height).unwrap_or(0) / 2,
    );
    let size = (
        i32::try_from(dashboard_size.width).unwrap_or(0),
        i32::try_from(dashboard_size.height).unwrap_or(0),
    );
    // Center within the work area, not the raw monitor: a dashboard centered
    // against the full screen sits half under the taskbar on Windows and
    // under the Dock on macOS, hiding the app's own bottom dock.
    let area = monitor.work_area();
    let bounds_origin = (area.position.x, area.position.y);
    let bounds_size = (
        i32::try_from(area.size.width).unwrap_or(0),
        i32::try_from(area.size.height).unwrap_or(0),
    );
    let (x, y) = centered_origin(center, size, bounds_origin, bounds_size);
    let _ = dashboard.set_position(tauri::PhysicalPosition::new(x, y));
}

/// Pure geometry for fitting a window into a monitor's work area: the size
/// shrinks to the area (never below `min`, never above the area) and the
/// origin centers inside the area. Logical units on both sides keep DPI out
/// of the arithmetic; the caller converts at the window boundary.
///
/// This is what keeps the app's own bottom dock visible at the default
/// startup size on Windows (taskbar) and macOS (menu bar + Dock): without it
/// the configured 760x720 lands wherever the OS drops it and the dock row
/// can be born underneath the system bar.
fn fit_into_work_area(
    size: (f64, f64),
    min: (f64, f64),
    area_size_logical: (f64, f64),
) -> (f64, f64) {
    let clamp_axis = |wanted: f64, low: f64, area: f64| -> f64 {
        if area <= 0.0 {
            return wanted;
        }
        wanted.min(area).max(low.min(area))
    };
    (
        clamp_axis(size.0, min.0, area_size_logical.0),
        clamp_axis(size.1, min.1, area_size_logical.1),
    )
}

/// Moves and sizes the dashboard so it sits fully inside the current
/// monitor's work area (the screen minus taskbar / menu bar / Dock), centered
/// there. Returns false when no monitor could be resolved yet — the window is
/// created before the compositor reports one, so callers retry instead of
/// leaving the OS's own placement (which ignores the taskbar) in charge.
#[allow(clippy::cast_possible_truncation)] // sizes are rounded before the cast
fn fit_dashboard_into_work_area(window: &tauri::WebviewWindow) -> bool {
    let Some(monitor) = window
        .current_monitor()
        .ok()
        .flatten()
        .or_else(|| window.primary_monitor().ok().flatten())
    else {
        return false;
    };
    let area = monitor.work_area();
    let area_origin = (area.position.x, area.position.y);
    let area_size_px = (
        i32::try_from(area.size.width).unwrap_or(0),
        i32::try_from(area.size.height).unwrap_or(0),
    );
    let scale = monitor.scale_factor();
    if scale <= 0.0 || area_size_px.0 <= 0 || area_size_px.1 <= 0 {
        return false;
    }
    let area_size_logical = (
        f64::from(area_size_px.0) / scale,
        f64::from(area_size_px.1) / scale,
    );
    // The config's logical window rect and its minimums.
    let fitted = fit_into_work_area(
        DASHBOARD_DEFAULT_SIZE,
        DASHBOARD_MIN_SIZE,
        area_size_logical,
    );
    let fitted_px = (
        (fitted.0 * scale).round() as i32,
        (fitted.1 * scale).round() as i32,
    );
    let center = (
        area_origin.0 + area_size_px.0 / 2,
        area_origin.1 + area_size_px.1 / 2,
    );
    let (x, y) = centered_origin(center, fitted_px, area_origin, area_size_px);
    let _ = window.set_size(tauri::LogicalSize::new(fitted.0, fitted.1));
    let _ = window.set_position(tauri::PhysicalPosition::new(x, y));
    true
}

/// The dashboard's logical default and minimum window sizes.
///
/// These are the single source of truth for the window geometry: the config
/// file declares the same numbers (a window is created before this code runs),
/// and the double-click handler below restores exactly this default. The
/// minimum is not cosmetic — below roughly 560×480 the request cards, the
/// settings rows and the heatmap lose the room their layout needs.
const DASHBOARD_DEFAULT_SIZE: (f64, f64) = (760.0, 720.0);
const DASHBOARD_MIN_SIZE: (f64, f64) = (560.0, 480.0);

/// The physical size the dashboard was last restored to.
///
/// The double-click cycle compares against this rather than recomputing the
/// default from monitor metrics: the OS reports a window's inner size in
/// physical pixels while the webview lays out at its own scale, and a DPI
/// conversion on the way back drifts by a few pixels on a scaled display.
/// Remembering the exact rect we applied makes "is this the default size?" an
/// identity check instead of arithmetic.
#[derive(Debug, Default)]
struct DashboardGeometry {
    default_physical: Option<(u32, u32)>,
}

impl DashboardGeometry {
    /// Records the rect the window was just restored to.
    fn remember(&mut self, window: &tauri::WebviewWindow) {
        if let Ok(size) = window.inner_size() {
            self.default_physical = Some((size.width, size.height));
        }
    }

    /// Whether `size` is the rect the last restore produced. Falls back to the
    /// configured default when no restore has happened yet (a fresh launch).
    fn is_default(&self, window: &tauri::WebviewWindow, size: (u32, u32)) -> bool {
        let expected = self.default_physical.unwrap_or_else(|| {
            let scale = window.scale_factor().unwrap_or(1.0);
            let scale = if scale > 0.0 { scale } else { 1.0 };
            let default = default_dashboard_size(window);
            (
                logical_to_physical(default.0, scale),
                logical_to_physical(default.1, scale),
            )
        });
        same_size(expected, size)
    }
}

/// A logical length in physical pixels, saturating instead of wrapping for a
/// nonsensical scale factor.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // clamped first
fn logical_to_physical(logical: f64, scale: f64) -> u32 {
    let physical = (logical * scale).round();
    if physical.is_finite() && physical > 0.0 {
        physical.min(f64::from(u32::MAX)) as u32
    } else {
        0
    }
}

/// Whether two physical sizes are the same window rect, allowing for the
/// window manager's rounding. Pure so the cycle's policy is unit-testable
/// without a live window.
fn same_size(a: (u32, u32), b: (u32, u32)) -> bool {
    a.0.abs_diff(b.0) <= 2 && a.1.abs_diff(b.1) <= 2
}

/// The size a double click restores on this monitor: the configured default,
/// shrunk to the work area when the screen cannot hold it.
fn default_dashboard_size(window: &tauri::WebviewWindow) -> (f64, f64) {
    let Some(monitor) = window
        .current_monitor()
        .ok()
        .flatten()
        .or_else(|| window.primary_monitor().ok().flatten())
    else {
        return DASHBOARD_DEFAULT_SIZE;
    };
    let scale = monitor.scale_factor();
    if scale <= 0.0 {
        return DASHBOARD_DEFAULT_SIZE;
    }
    let area = monitor.work_area();
    let area_logical = (
        f64::from(area.size.width) / scale,
        f64::from(area.size.height) / scale,
    );
    fit_into_work_area(DASHBOARD_DEFAULT_SIZE, DASHBOARD_MIN_SIZE, area_logical)
}

/// Applies the minimum size to the live window.
///
/// `tauri.conf.json` declares it, but a frameless transparent window can be
/// created before tao installs the size constraint, and the OS then lets the
/// user drag the frame down until the layout has no room left. Re-applying the
/// minimum at setup makes the clamp real.
///
/// The minimum never exceeds the monitor's work area: a short screen (a small
/// laptop at 150% scaling leaves well under 480 logical pixels) would
/// otherwise declare a minimum the window cannot satisfy, and the OS would
/// fight every resize.
fn apply_dashboard_size_limits(window: &tauri::WebviewWindow) {
    let mut min = DASHBOARD_MIN_SIZE;
    if let Ok(Some(monitor)) = window.current_monitor() {
        let scale = monitor.scale_factor();
        if scale > 0.0 {
            let area = monitor.work_area();
            let area_logical = (
                f64::from(area.size.width) / scale,
                f64::from(area.size.height) / scale,
            );
            if area_logical.0 > 0.0 {
                min.0 = min.0.min(area_logical.0);
            }
            if area_logical.1 > 0.0 {
                min.1 = min.1.min(area_logical.1);
            }
        }
    }
    let _ = window.set_min_size(Some(tauri::LogicalSize::new(min.0, min.1)));
}

/// Restores the dashboard to its default size, centered in the work area.
fn reset_dashboard_size(window: &tauri::WebviewWindow) {
    if window.is_maximized().unwrap_or(false) {
        let _ = window.unmaximize();
    }
    apply_dashboard_size_limits(window);
    if !fit_dashboard_into_work_area(window) {
        // No monitor resolved yet: fall back to the plain default size so the
        // click still does something visible.
        let _ = window.set_size(tauri::LogicalSize::new(
            DASHBOARD_DEFAULT_SIZE.0,
            DASHBOARD_DEFAULT_SIZE.1,
        ));
    }
}

/// Handles a double click on the titlebar's non-interactive area.
///
/// The webview no longer uses `data-tauri-drag-region` for the header: that
/// built-in handler only toggles maximize, so a window the user had resized
/// to an arbitrary size bounced between maximized and that arbitrary size and
/// never came back to the shipped default. This command owns the whole cycle.
#[tauri::command]
fn titlebar_double_click(
    app: AppHandle,
    geometry: State<'_, Arc<Mutex<DashboardGeometry>>>,
) -> Result<(), String> {
    let dashboard = app
        .get_webview_window("main")
        .ok_or_else(|| "dashboard window unavailable".to_string())?;

    // A maximized window always restores, so the user can never get stuck.
    if dashboard.is_maximized().unwrap_or(false) {
        reset_dashboard_size(&dashboard);
        if let Ok(mut geometry) = geometry.lock() {
            geometry.remember(&dashboard);
        }
        return dashboard.set_focus().map_err(|error| error.to_string());
    }

    let size = dashboard.inner_size().map_err(|error| error.to_string())?;
    let at_default = geometry
        .lock()
        .is_ok_and(|geometry| geometry.is_default(&dashboard, (size.width, size.height)));

    if at_default {
        dashboard.maximize().map_err(|error| error.to_string())
    } else {
        reset_dashboard_size(&dashboard);
        if let Ok(mut geometry) = geometry.lock() {
            geometry.remember(&dashboard);
        }
        dashboard.set_focus().map_err(|error| error.to_string())
    }
}

/// Restores the default size on demand (used by the titlebar's close-light
/// neighbours and available to the UI without a double click).
#[tauri::command]
fn reset_dashboard_window(
    app: AppHandle,
    geometry: State<'_, Arc<Mutex<DashboardGeometry>>>,
) -> Result<(), String> {
    let dashboard = app
        .get_webview_window("main")
        .ok_or_else(|| "dashboard window unavailable".to_string())?;
    reset_dashboard_size(&dashboard);
    if let Ok(mut geometry) = geometry.lock() {
        geometry.remember(&dashboard);
    }
    dashboard.set_focus().map_err(|error| error.to_string())
}

/// Retries the work-area fit until the compositor reports a monitor.
///
/// The window exists before its monitor does, so a single attempt at setup
/// time races the compositor: a lost race left the default 760×720 wherever
/// the OS dropped it, with the app's own bottom dock under the taskbar. The
/// first miss hides the window (so the wrong placement is never shown) and
/// the loop shows it again on success or when the retries run out — an oddly
/// placed dashboard still beats an invisible one.
fn fit_dashboard_when_monitor_ready(window: tauri::WebviewWindow) {
    tauri::async_runtime::spawn(async move {
        let mut hidden = false;
        for attempt in 0..20 {
            if fit_dashboard_into_work_area(&window) {
                if hidden {
                    let _ = window.show();
                }
                return;
            }
            if attempt == 0 {
                hidden = window.hide().is_ok();
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        if hidden {
            let _ = window.show();
        }
    });
}

/// Whether the bubble window is currently visible, so the dashboard knows if
/// it should play the expand-from-bubble morph or just open normally (tray,
/// second launch, deep link).
fn bubble_is_visible(app: &AppHandle) -> bool {
    app.get_webview_window("bubble")
        .and_then(|bubble| bubble.is_visible().ok())
        .unwrap_or(false)
}

#[tauri::command]
fn open_dashboard(app: AppHandle) -> Result<(), String> {
    let from_bubble = bubble_is_visible(&app);
    let dashboard = app
        .get_webview_window("main")
        .ok_or_else(|| "dashboard window unavailable".to_string())?;

    if !from_bubble {
        // Opened by the tray, a second launch, or a deep link: no morph, the
        // window simply appears with its normal frame shadow.
        let _ = dashboard.set_shadow(true);
        dashboard.show().map_err(|error| error.to_string())?;
        dashboard.set_focus().map_err(|error| error.to_string())?;
        return Ok(());
    }

    // Expand-from-bubble: an OS window region grows from the bubble's circle.
    // The region clips the acrylic material and the webview content together —
    // a CSS clip-path cannot clip the OS material layer, which is exactly what
    // used to leave a blank material rectangle behind the reveal. Positioning
    // and region are applied while the window is still hidden, so there is no
    // frame where the full-size surface flashes first.
    let Some(bubble) = app.get_webview_window("bubble") else {
        let _ = dashboard.set_shadow(true);
        dashboard.show().map_err(|error| error.to_string())?;
        dashboard.set_focus().map_err(|error| error.to_string())?;
        return Ok(());
    };
    center_dashboard_on_bubble(&dashboard, &bubble);
    let _ = dashboard.set_shadow(false);
    let Some(anchor) = morph_anchor(&app, false) else {
        let _ = dashboard.set_shadow(true);
        dashboard.show().map_err(|error| error.to_string())?;
        dashboard.set_focus().map_err(|error| error.to_string())?;
        return Ok(());
    };
    // The bubble fades itself out on this event while the panel grows over it.
    let region = morph_region_geometry(&dashboard, &anchor);
    let _ = app.emit("window:morph-from-bubble", anchor);
    dashboard.show().map_err(|error| error.to_string())?;
    dashboard.set_focus().map_err(|error| error.to_string())?;
    if let Some((center, start_radius, end_radius)) = region {
        let fading_bubble = bubble.clone();
        spawn_region_morph(
            dashboard.clone(),
            center,
            start_radius,
            end_radius,
            std::time::Duration::from_millis(380),
            move || {
                let _ = fading_bubble.hide();
                let _ = dashboard.set_shadow(true);
            },
        );
    } else {
        fading_bubble_hide(&app);
    }
    Ok(())
}

/// Best-effort bubble hide for the no-geometry fallback path.
fn fading_bubble_hide(app: &AppHandle) {
    if let Some(bubble) = app.get_webview_window("bubble") {
        let _ = bubble.hide();
    }
}

#[tauri::command]
fn hide_dashboard(app: AppHandle) -> Result<(), String> {
    let dashboard = app
        .get_webview_window("main")
        .ok_or_else(|| "dashboard window unavailable".to_string())?;
    dashboard.hide().map_err(|error| error.to_string())
}

#[tauri::command]
fn minimize_dashboard(app: AppHandle) -> Result<(), String> {
    let dashboard = app
        .get_webview_window("main")
        .ok_or_else(|| "dashboard window unavailable".to_string())?;
    dashboard.minimize().map_err(|error| error.to_string())
}

/// Collapses the dashboard into the floating bubble window at its saved
/// position (or the bottom-right corner of the current monitor on first use).
#[tauri::command]
fn show_bubble(app: AppHandle, state: State<'_, Arc<Mutex<RuntimeState>>>) -> Result<(), String> {
    let bubble = app
        .get_webview_window("bubble")
        .ok_or_else(|| "bubble window unavailable".to_string())?;

    // tao rewrites a window's ex-style from its cached flags on show, which
    // wipes the tool-window bit from setup; the OS minimum-width clamp the bit
    // exempts us from then re-inflates the window on first paint. Re-apply the
    // style and the configured size while the window is still hidden.
    apply_tool_window_style(&bubble);
    let _ = bubble.set_size(tauri::LogicalSize::new(
        BUBBLE_LOGICAL_SIZE,
        BUBBLE_LOGICAL_SIZE,
    ));

    let saved = state
        .lock()
        .ok()
        .and_then(|runtime| runtime.bubble_position.clone());

    let position = saved.or_else(|| {
        app.try_state::<Arc<commands::AppRuntime>>()
            .and_then(|runtime| {
                let runtime = Arc::clone(runtime.inner());
                runtime.load_bubble_position().ok().flatten()
            })
            .map(|(x, y)| WindowPosition { x, y })
    });

    match position {
        Some(pos) => {
            let _ = bubble.set_position(tauri::PhysicalPosition::new(
                coordinate_to_i32(pos.x),
                coordinate_to_i32(pos.y),
            ));
        }
        None => place_bubble_bottom_right(&bubble),
    }
    // The bubble is placed before it is shown so it materializes at its
    // docked spot, not wherever it was left. It appears immediately (opaque,
    // covering the collapse endpoint) while the dashboard's window region
    // shrinks into it; the region task hides the dashboard at the end.
    bubble.show().map_err(|error| error.to_string())?;
    // The dashboard shrinks toward the bubble; when the bubble is parked far
    // outside the dashboard's rect the raw anchor would be off-window, so the
    // collapse target is clamped to the nearest point on the dashboard.
    if let Some(anchor) = morph_anchor(&app, true) {
        let region = app
            .get_webview_window("main")
            .and_then(|dashboard| morph_region_geometry(&dashboard, &anchor));
        let _ = app.emit("window:morph-to-bubble", anchor);
        if let (Some(dashboard), Some((center, start_radius, end_radius))) =
            (app.get_webview_window("main"), region)
        {
            // The square DWM shadow would outline the shrinking rect; the
            // region shape replaces it until the next plain open.
            let _ = dashboard.set_shadow(false);
            let collapsing = dashboard.clone();
            spawn_region_morph(
                dashboard,
                center,
                start_radius,
                end_radius,
                std::time::Duration::from_millis(300),
                move || {
                    let _ = collapsing.hide();
                },
            );
        }
    }
    Ok(())
}

/// Reads the bubble window's current position and stores it for the next
/// `show_bubble`, so the frontend never needs position permissions. The
/// position is snapped to the nearest screen edge within reach, so a drag
/// near any border makes the bubble hug that edge persistently.
#[tauri::command]
fn persist_bubble_position(
    app: AppHandle,
    state: State<'_, Arc<Mutex<RuntimeState>>>,
) -> Result<(), String> {
    let bubble = app
        .get_webview_window("bubble")
        .ok_or_else(|| "bubble window unavailable".to_string())?;
    let position = bubble.outer_position().map_err(|error| error.to_string())?;
    let (snapped_x, snapped_y) = snap_to_edge(&bubble, position.x, position.y);
    // Move the window onto the snap target so what the user sees matches
    // what will be restored on the next `show_bubble`.
    bubble
        .set_position(tauri::PhysicalPosition::new(snapped_x, snapped_y))
        .map_err(|error| error.to_string())?;
    let x = f64::from(snapped_x);
    let y = f64::from(snapped_y);
    let mut runtime = state
        .lock()
        .map_err(|_| "runtime state unavailable".to_string())?;
    runtime.bubble_position = Some(WindowPosition { x, y });

    if let Some(runtime) = app.try_state::<Arc<commands::AppRuntime>>() {
        let runtime = Arc::clone(runtime.inner());
        runtime
            .save_bubble_position(x, y)
            .map_err(|error| error.to_string())?;
    }

    Ok(())
}

/// Distance beyond which a dragged position no longer snaps to an edge.
const EDGE_SNAP_THRESHOLD_PX: f64 = 48.0;

/// The bubble's logical footprint. Its width is also the morph anchor's
/// diameter, and the window is re-requested at this size after the OS width
/// clamp is lifted; tauri.conf.json declares the same numbers for the window
/// itself. Change all of them together.
const BUBBLE_LOGICAL_SIZE: f64 = 56.0;

/// Snaps a physical position to the nearest monitor edge per axis when it is
/// within [`EDGE_SNAP_THRESHOLD_PX`]. Dragging near a border (or corner)
/// therefore docks the bubble flush against it, on any of the four edges.
fn snap_to_edge(bubble: &tauri::WebviewWindow, x: i32, y: i32) -> (i32, i32) {
    let Ok(Some(monitor)) = bubble.current_monitor() else {
        return (x, y);
    };
    let Ok(size) = bubble.outer_size() else {
        return (x, y);
    };
    let monitor_origin = monitor.position();
    let monitor_size = monitor.size();
    let width = i32::try_from(size.width).unwrap_or(0);
    let height = i32::try_from(size.height).unwrap_or(0);
    let monitor_width = i32::try_from(monitor_size.width).unwrap_or(i32::MAX);
    let monitor_height = i32::try_from(monitor_size.height).unwrap_or(i32::MAX);
    let left = monitor_origin.x;
    let top = monitor_origin.y;
    let right = monitor_origin.x + monitor_width - width;
    let bottom = monitor_origin.y + monitor_height - height;

    let mut snapped_x = x;
    let mut snapped_y = y;
    let distance_left = (x - left).abs();
    let distance_right = (right - x).abs();
    if distance_left <= distance_right {
        if f64::from(distance_left) <= EDGE_SNAP_THRESHOLD_PX {
            snapped_x = left;
        }
    } else if f64::from(distance_right) <= EDGE_SNAP_THRESHOLD_PX {
        snapped_x = right;
    }
    let distance_top = (y - top).abs();
    let distance_bottom = (bottom - y).abs();
    if distance_top <= distance_bottom {
        if f64::from(distance_top) <= EDGE_SNAP_THRESHOLD_PX {
            snapped_y = top;
        }
    } else if f64::from(distance_bottom) <= EDGE_SNAP_THRESHOLD_PX {
        snapped_y = bottom;
    }
    (snapped_x, snapped_y)
}

fn place_bubble_bottom_right(bubble: &tauri::WebviewWindow) {
    let Ok(Some(monitor)) = bubble.current_monitor() else {
        return;
    };
    let Ok(size) = bubble.outer_size() else {
        return;
    };
    let monitor_size = monitor.size();
    let monitor_position = monitor.position();
    let margin = coordinate_to_i32(24.0 * monitor.scale_factor());
    let width = i32::try_from(size.width).unwrap_or(320);
    let height = i32::try_from(size.height).unwrap_or(480);
    let monitor_width = i32::try_from(monitor_size.width).unwrap_or(i32::MAX);
    let monitor_height = i32::try_from(monitor_size.height).unwrap_or(i32::MAX);
    let x = monitor_position.x + monitor_width - width - margin;
    let y = monitor_position.y + monitor_height - height - margin;
    let _ = bubble.set_position(tauri::PhysicalPosition::new(x, y));
}

/// Converts a saved physical coordinate to `i32`, saturating instead of
/// wrapping. Persisted values come from `outer_position()` and are whole
/// pixels, so the clamped cast never loses meaningful precision.
fn coordinate_to_i32(value: f64) -> i32 {
    if value.is_nan() {
        return 0;
    }
    let clamped = value.clamp(f64::from(i32::MIN), f64::from(i32::MAX));
    #[allow(clippy::cast_possible_truncation)] // clamped to the i32 range first
    let result = clamped.round() as i32;
    result
}

/// Windows clamps every ordinary top-level window to the system minimum
/// tracking width (`SM_CXMINTRACK`, ~136 logical px), which silently grew the
/// 56-logical-px bubble to ~135 logical px of mostly transparent, click-eating
/// surface. `WS_EX_TOOLWINDOW` windows are exempt from that clamp — and from
/// Alt-Tab, which is where a floating widget belongs anyway — so the bubble
/// window gets the style applied once at creation, while it is still hidden.
///
/// The crate-wide `unsafe_code` lint stays; this is the only raw-FFI site and
/// it needs a targeted allow: tao's `skip_taskbar` only calls
/// `ITaskbarList::DeleteTab`, which does not lift the OS minimum-width clamp,
/// so two `user32` style calls are the entire surface.
#[allow(unsafe_code)]
#[cfg(windows)]
fn apply_tool_window_style(window: &tauri::WebviewWindow) {
    #[allow(unsafe_code)]
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetWindowLongPtrW(hwnd: isize, index: i32) -> isize;
        fn SetWindowLongPtrW(hwnd: isize, index: i32, value: isize) -> isize;
    }

    const GWL_EXSTYLE: i32 = -20;
    const WS_EX_TOOLWINDOW: isize = 0x0080;

    let Ok(hwnd) = window.hwnd() else {
        return;
    };
    // HWND handles are pointer-sized; the raw user32 API takes them as isize.
    #[allow(clippy::cast_possible_wrap)]
    let hwnd = hwnd.0 as usize as isize;
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | WS_EX_TOOLWINDOW);
    }
}

#[cfg(not(windows))]
fn apply_tool_window_style(_window: &tauri::WebviewWindow) {}

/// Pure ease-out cubic for the region morph: motion starts immediately
/// (responsive to the click) and decelerates into the endpoint. Used by the
/// Windows region animation; other platforms fall back to the plain handoff.
#[cfg(windows)]
fn ease_out_cubic(t: f64) -> f64 {
    let clamped = t.clamp(0.0, 1.0);
    1.0 - (1.0 - clamped).powi(3)
}

/// Circle radius of the morph at normalized time `t`, interpolating
/// `start → end` with the eased progress. Pure, unit-tested.
#[cfg(windows)]
fn region_radius_at(t: f64, start: f64, end: f64) -> f64 {
    start + (end - start) * ease_out_cubic(t)
}

/// Region-morph step count for a `duration`: ~16 ms per frame while the OS
/// allows animation, exactly one step (the end state) when the accessibility
/// switch turns animation off. Never zero — a zero-step loop would leave the
/// window region unowned.
#[cfg(windows)]
fn morph_step_count(duration: std::time::Duration, animation_enabled: bool) -> u32 {
    if !animation_enabled {
        return 1;
    }
    u32::try_from(duration.as_millis() / 16).unwrap_or(1).max(1)
}

/// The morph's circle geometry for one window and anchor: center in
/// window-relative physical pixels, the starting radius (the bubble), and the
/// ending radius (a circle that clears every window corner). None when the
/// window geometry is not realized yet.
fn morph_region_geometry(
    window: &tauri::WebviewWindow,
    anchor: &MorphAnchor,
) -> Option<((i32, i32), f64, f64)> {
    #[allow(clippy::cast_possible_truncation)]
    fn to_i32(v: f64) -> i32 {
        v.round() as i32
    }

    let scale = window.scale_factor().ok()?;
    let scale = if scale > 0.0 { scale } else { 1.0 };
    let outer = window.outer_position().ok()?;
    let inner = window.inner_position().ok()?;
    let size = window.outer_size().ok()?;
    // The anchor is in client CSS pixels; the region is window-relative.
    #[allow(clippy::cast_possible_wrap)]
    let client_offset = (inner.x - outer.x, inner.y - outer.y);
    let center = (
        client_offset.0 + to_i32(anchor.x * scale),
        client_offset.1 + to_i32(anchor.y * scale),
    );
    #[allow(clippy::cast_possible_wrap)]
    let (width, height) = (
        i32::try_from(size.width).unwrap_or(0),
        i32::try_from(size.height).unwrap_or(0),
    );
    let dx = center.0.max(width - center.0);
    let dy = center.1.max(height - center.1);
    let end_radius = f64::from(dx * dx + dy * dy).sqrt() * 1.02;
    let start_radius = anchor.diameter / 2.0 * scale;
    Some((center, start_radius, end_radius))
}

/// Monotonic owner token for the window-region morph.
///
/// Expand and collapse each spawn their own stepping task. Without an owner,
/// a rapid collapse can start while the expand task is still mid-flight, and
/// the older task's final `SetWindowRgn(.., 0, ..)` (or a late step) then
/// overwrites the newer shape — the hidden dashboard was observed keeping a
/// full-size elliptical region after an interrupted expand. Only the newest
/// task may touch the region or run its completion hook.
#[cfg(windows)]
static MORPH_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(windows)]
#[derive(Clone, Copy)]
struct MorphEpoch(u64);

#[cfg(windows)]
impl MorphEpoch {
    fn begin() -> Self {
        Self(MORPH_EPOCH.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1)
    }

    fn is_current(self) -> bool {
        MORPH_EPOCH.load(std::sync::atomic::Ordering::SeqCst) == self.0
    }
}

/// The window-region morph owns the whole handoff on the Rust side: a
/// `SetWindowRgn` circle clips the window's material AND content together
/// (a CSS clip-path cannot clip the OS acrylic layer, which is what left a
/// blank material rectangle behind the shrinking panel). Steps run on the
/// async runtime; `on_done` fires at the end, before the region is cleared.
#[cfg(windows)]
#[allow(unsafe_code)]
fn spawn_region_morph(
    window: tauri::WebviewWindow,
    center: (i32, i32),
    start_radius: f64,
    end_radius: f64,
    duration: std::time::Duration,
    on_done: impl FnOnce() + Send + 'static,
) {
    // Claimed synchronously: the task that starts last must win even if the
    // runtime schedules the two bodies out of order.
    let epoch = MorphEpoch::begin();
    tauri::async_runtime::spawn(async move {
        #[allow(unsafe_code)]
        #[link(name = "gdi32")]
        unsafe extern "system" {
            fn CreateEllipticRgn(left: i32, top: i32, right: i32, bottom: i32) -> isize;
            fn DeleteObject(object: isize) -> bool;
        }
        #[allow(unsafe_code)]
        #[link(name = "user32")]
        unsafe extern "system" {
            fn SetWindowRgn(hwnd: isize, region: isize, redraw: i32) -> i32;
        }
        let Ok(hwnd) = window.hwnd() else { return };
        #[allow(clippy::cast_possible_wrap)]
        let hwnd = hwnd.0 as usize as isize;
        // "Show animations in Windows" is the OS-wide reduced-motion switch:
        // WebView2 maps it to `prefers-reduced-motion` for the webviews, and
        // the native region morph must honor it the same way instead of
        // animating for ~300 ms after the user asked the system not to.
        let steps = morph_step_count(duration, client_area_animation_enabled());
        for step in 1..=steps {
            if !epoch.is_current() {
                return;
            }
            let t = f64::from(step) / f64::from(steps);
            let radius = region_radius_at(t, start_radius, end_radius);
            #[allow(clippy::cast_possible_truncation)]
            let r = radius.round() as i32;
            #[allow(unsafe_code)]
            unsafe {
                let region =
                    CreateEllipticRgn(center.0 - r, center.1 - r, center.0 + r, center.1 + r);
                if region != 0 {
                    // The system owns the region once set; delete only on
                    // a failed set.
                    if SetWindowRgn(hwnd, region, 1) == 0 {
                        DeleteObject(region);
                    }
                }
            }
            if steps > 1 {
                tokio::time::sleep(std::time::Duration::from_millis(16)).await;
            }
        }
        // A newer morph owns the window now: its own hook and clear will run,
        // and this task's stale hook would fight it.
        if !epoch.is_current() {
            return;
        }
        on_done();
        if epoch.is_current() {
            #[allow(unsafe_code)]
            unsafe {
                SetWindowRgn(hwnd, 0, 1);
            }
        }
    });
}

/// Non-Windows fallback: the platform has no region animation yet, so the
/// handoff completes immediately and the plain show/hide path takes over.
#[cfg(not(windows))]
fn spawn_region_morph(
    _window: tauri::WebviewWindow,
    _center: (i32, i32),
    _start_radius: f64,
    _end_radius: f64,
    _duration: std::time::Duration,
    on_done: impl FnOnce() + Send + 'static,
) {
    on_done();
}

/// Windows' "Show animations in Windows" accessibility setting
/// (`SPI_GETCLIENTAREAANIMATION`). Defaults to enabled when the query fails,
/// so a broken query can never silently freeze the shell animations off.
#[cfg(windows)]
fn client_area_animation_enabled() -> bool {
    #[allow(unsafe_code)]
    #[link(name = "user32")]
    unsafe extern "system" {
        fn SystemParametersInfoW(
            action: u32,
            ui_param: u32,
            pv_param: *mut i32,
            win_ini: u32,
        ) -> i32;
    }
    const SPI_GETCLIENTAREAANIMATION: u32 = 0x1042;
    let mut value: i32 = 1;
    #[allow(unsafe_code)]
    let ok = unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, &raw mut value, 0) };
    ok == 0 || value != 0
}

/// Re-applies the bubble's tool-window style and configured size.
///
/// tao rewrites a window's ex-style from its cached flags on every flag diff —
/// show, hide, and topmost changes each do it — which wipes the bit applied at
/// setup and lets the OS minimum-width clamp inflate the window again on the
/// next paint. The bubble's webview calls this right after it becomes visible,
/// once those flag writes have settled, so the style and the 56×56 logical
/// size stick for the whole visible session.
#[tauri::command]
fn stabilize_bubble_window(app: AppHandle) -> Result<(), String> {
    let bubble = app
        .get_webview_window("bubble")
        .ok_or_else(|| "bubble window unavailable".to_string())?;
    apply_tool_window_style(&bubble);
    let _ = bubble.set_size(tauri::LogicalSize::new(
        BUBBLE_LOGICAL_SIZE,
        BUBBLE_LOGICAL_SIZE,
    ));
    Ok(())
}

/// The two global hotkeys the app registers.
///
/// `Alt+Shift+T` toggles between the dashboard and the bubble — the single
/// action a user reaches for while working in another app. `Alt+Shift+R`
/// refreshes every account without opening the dashboard first. Both are
/// global (they work while `TokenOwl` is unfocused) and deliberately avoid
/// `Ctrl+Shift` combinations that Windows reserves for input-language
/// switching and that many editors already use.
const HOTKEY_TOGGLE: &str = "Alt+Shift+T";
const HOTKEY_REFRESH: &str = "Alt+Shift+R";

/// Registers the global hotkeys, tolerating a failed registration.
///
/// A hotkey another application already owns fails to register; that must not
/// abort startup — the app is fully usable from the tray and the bubble. The
/// failure is reported to stderr once so a user who presses the hotkey and
/// sees nothing can find out why.
fn setup_shortcuts(app: &AppHandle) {
    use tauri_plugin_global_shortcut::{
        Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState,
    };

    let toggle = Shortcut::new(Some(Modifiers::ALT | Modifiers::SHIFT), Code::KeyT);
    let refresh = Shortcut::new(Some(Modifiers::ALT | Modifiers::SHIFT), Code::KeyR);
    let toggle_for_handler = toggle;
    let refresh_for_handler = refresh;

    let result = app.plugin(
        tauri_plugin_global_shortcut::Builder::new()
            .with_handler(move |app, shortcut, event| {
                if event.state() != ShortcutState::Pressed {
                    return;
                }
                if shortcut == &toggle_for_handler {
                    toggle_dashboard(app);
                } else if shortcut == &refresh_for_handler {
                    refresh_all_accounts(app);
                }
            })
            .build(),
    );

    if let Err(error) = result {
        eprintln!("global shortcuts unavailable: {error}");
        return;
    }

    if let Err(error) = app.global_shortcut().register(toggle) {
        eprintln!("{HOTKEY_TOGGLE} could not be registered: {error}");
    }
    if let Err(error) = app.global_shortcut().register(refresh) {
        eprintln!("{HOTKEY_REFRESH} could not be registered: {error}");
    }
}

/// Shows the dashboard when the bubble (or nothing) is in front, and collapses
/// back to the bubble when the dashboard already has focus.
fn toggle_dashboard(app: &AppHandle) {
    let dashboard_visible = app
        .get_webview_window("main")
        .and_then(|window| window.is_visible().ok())
        .unwrap_or(false);
    if dashboard_visible {
        let _ = show_bubble(app.clone(), app.state::<Arc<Mutex<RuntimeState>>>());
    } else {
        let _ = open_dashboard(app.clone());
    }
}

/// Refreshes every account from the background task. `refresh_accounts`
/// emits `quota:updated` itself, so both windows redraw exactly once.
fn refresh_all_accounts(app: &AppHandle) {
    let Some(runtime) = app.try_state::<Arc<commands::AppRuntime>>() else {
        return;
    };
    let runtime = Arc::clone(runtime.inner());
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(error) = commands::refresh_accounts(&runtime, Some(&handle), None).await {
            eprintln!("hotkey refresh failed: {error}");
        }
    });
}

#[cfg(desktop)]
#[tauri::command]
async fn updater_check(app: AppHandle) -> Result<Option<UpdateInfo>, String> {
    if !updater_runtime_enabled() {
        return Err("the updater is disabled in debug builds".to_owned());
    }
    let update = app
        .updater()
        .map_err(|error| error.to_string())?
        .check()
        .await
        .map_err(|error| error.to_string())?;
    Ok(update.map(|update| UpdateInfo {
        version: update.version,
        notes: update.body,
        published_at: update.date.map(|date| date.to_string()),
    }))
}

#[cfg(desktop)]
#[tauri::command]
async fn updater_install(app: AppHandle) -> Result<(), String> {
    if !updater_runtime_enabled() {
        return Err("the updater is disabled in debug builds".to_owned());
    }
    let update = app
        .updater()
        .map_err(|error| error.to_string())?
        .check()
        .await
        .map_err(|error| error.to_string())?;
    let Some(update) = update else {
        return Err("no update is available".to_owned());
    };
    update
        .download_and_install(|_chunk_length, _content_length| {}, || {})
        .await
        .map_err(|error| error.to_string())?;
    app.restart();
}

fn setup_tray(app: &tauri::App) -> tauri::Result<()> {
    // The accelerators are display hints: the plugin already owns these keys
    // globally, so the menu shows them rather than binding a second handler.
    let open = MenuItemBuilder::with_id("open", "Open Dashboard")
        .accelerator(HOTKEY_TOGGLE)
        .build(app)?;
    let quit = MenuItemBuilder::with_id("quit", "Quit TokenOwl").build(app)?;
    let menu = MenuBuilder::new(app).items(&[&open, &quit]).build()?;

    let mut tray = TrayIconBuilder::new()
        .menu(&menu)
        .tooltip("TokenOwl")
        // Left click opens the dashboard through the handler below; popping
        // the menu over it (the builder's default) would fight that action.
        // Right click keeps the menu.
        .show_menu_on_left_click(false)
        .on_menu_event(
            |app: &AppHandle, event: MenuEvent| match event.id().as_ref() {
                "open" => {
                    let _ = open_dashboard(app.clone());
                }
                "quit" => app.exit(0),
                _ => {}
            },
        )
        .on_tray_icon_event(|tray: &tauri::tray::TrayIcon, event: TrayIconEvent| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                let _ = open_dashboard(tray.app_handle().clone());
            }
        });
    // Without an icon the tray entry renders as an empty slot on Windows and
    // is effectively invisible; the app icon is the tray icon.
    if let Some(icon) = app.default_window_icon().cloned() {
        tray = tray.icon(icon);
    }
    tray.build(app)?;

    Ok(())
}

/// Opt-in QA drills, selected by environment variables so ordinary runs are
/// untouched. `TOKENOWL_UPDATER_DRILL=1` exercises the real updater flow
/// (endpoint check → download → signature verify → install → restart) a few
/// seconds after startup; `TOKENOWL_TEST_BANNER=1` sends one synthetic
/// notification through the production dispatch chain to verify the OS
/// banner appears on screen. Both drills are meaningful on release builds —
/// debug builds have no updater plugin at all.
fn start_drill_hooks(app: &AppHandle) {
    if std::env::var("TOKENOWL_UPDATER_DRILL").is_ok_and(|value| value == "1") {
        let handle = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            updater_drill(handle).await;
        });
    }
    if std::env::var("TOKENOWL_TEST_BANNER").is_ok_and(|value| value == "1") {
        let handle = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(6)).await;
            let state = handle.state::<Arc<commands::AppRuntime>>();
            commands::run_test_banner_drill(state.inner(), &handle);
        });
    }
}

#[cfg(desktop)]
async fn updater_drill(app: AppHandle) {
    use tauri_plugin_updater::UpdaterExt;
    tracing::info!(target: "drill", "updater drill: checking endpoint");
    let update = match app.updater() {
        Ok(updater) => match updater.check().await {
            Ok(Some(update)) => update,
            Ok(None) => {
                tracing::info!(target: "drill", "updater drill: endpoint reported no update");
                return;
            }
            Err(error) => {
                tracing::error!(target: "drill", error = %error, "updater drill: check failed");
                return;
            }
        },
        Err(error) => {
            tracing::error!(target: "drill", error = %error, "updater drill: updater unavailable");
            return;
        }
    };
    tracing::info!(target: "drill", version = %update.version, "updater drill: downloading and installing");
    if let Err(error) = update.download_and_install(|_, _| {}, || {}).await {
        tracing::error!(target: "drill", error = %error, "updater drill: install failed");
        return;
    }
    tracing::info!(target: "drill", "updater drill: signature verified and installed; restarting");
    app.restart();
}

/// How often the system proxy is resolved again. Windows offers no cheap
/// change notification for it, and reading three registry values costs
/// nothing; a downloaded setup script is reused for minutes, not re-fetched.
#[cfg(windows)]
const SYSTEM_PROXY_POLL: std::time::Duration = std::time::Duration::from_secs(10);

/// How long the first account refresh waits for the system proxy's first
/// resolution. It normally lands within milliseconds; the bound only matters
/// when a setup script cannot be fetched, and the refresh then goes ahead.
#[cfg(windows)]
const FIRST_RESOLUTION_WAIT: std::time::Duration = std::time::Duration::from_secs(6);

/// Keeps the system proxy current: resolves it as the app starts and then on
/// a short cadence, so switching the system proxy — or the proxy tool behind
/// it — reaches the next request without a restart, and the settings page
/// learns of each change.
#[cfg(windows)]
fn start_system_proxy_task(app: &AppHandle) {
    use crate::networking::system_proxy;

    let Some(runtime) = app.try_state::<Arc<commands::AppRuntime>>() else {
        return;
    };
    let proxy_state = Arc::clone(&runtime.proxy_state);
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut script = system_proxy::ScriptCache::default();
        loop {
            let resolution = system_proxy::resolve(&mut script).await;
            if proxy_state.set_system(resolution) {
                let _ = handle.emit("system-proxy:updated", ());
            }
            tokio::time::sleep(SYSTEM_PROXY_POLL).await;
        }
    });
}

fn start_background_tasks(app: &AppHandle) {
    let handle = app.clone();

    tauri::async_runtime::spawn(async move {
        // The first refresh may already need the system proxy, and a request
        // sent before its first resolution would go direct and fail. Give
        // that resolution a moment instead of racing it. Only Windows
        // resolves the system proxy here.
        #[cfg(windows)]
        if let Some(runtime) = handle.try_state::<Arc<commands::AppRuntime>>() {
            runtime
                .proxy_state
                .wait_for_first_resolution(FIRST_RESOLUTION_WAIT)
                .await;
        }
        loop {
            // The plan decides which accounts are actually due: per-provider
            // defaults, the user's cadence preference, the opt-in adaptive
            // policy, and failure backoff all feed one due time per account.
            // A not-yet-due account is not refreshed; the loop wakes at the
            // earliest due time (or 30 s later when something is due now).
            // Update checks deliberately do NOT ride this loop: its sleep
            // can shrink to the 60 s refresh floor, which used to turn a
            // tray-resident instance into a once-a-minute GitHub heartbeat.
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |duration| duration.as_secs());
            let planned = handle
                .try_state::<Arc<commands::AppRuntime>>()
                .map(|runtime| (Arc::clone(runtime.inner()), runtime.background_plan(now)));
            let mut sleep_duration = std::time::Duration::from_secs(600);
            match planned {
                Some((runtime, Ok(plan))) => {
                    let due = plan.due;
                    sleep_duration = plan.sleep;
                    if !due.is_empty()
                        && let Err(error) =
                            commands::refresh_accounts_list(&runtime, Some(&handle), due, false)
                                .await
                    {
                        tracing::warn!("background refresh failed: {error}");
                    }
                }
                Some((_, Err(error))) => {
                    tracing::warn!("background refresh plan failed: {error}");
                }
                None => {}
            }
            // The loop needs no shutdown signal: it is a child of the async
            // runtime, which the process tears down whole on exit.
            tokio::time::sleep(sleep_duration).await;
        }
    });
}

/// Keeps the opt-in local-agent usage sources current without a window
/// driving them. The loop scans at a low, configurable cadence
/// (`commands::scan_interval`) whether or not the dashboard is visible, so
/// the numbers are current the moment a window opens; before it existed the
/// panel polled the scan command every 20 s only while it was on screen.
/// Only enabled sources are read — with none enabled the loop idles and
/// touches no agent file — and new records reach the webview as
/// `local-usage:updated`. The scan itself runs off the main thread inside
/// `commands::scan_sources`.
fn start_local_usage_task(app: &AppHandle) {
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            let Some(runtime) = handle
                .try_state::<Arc<commands::AppRuntime>>()
                .map(|runtime| Arc::clone(runtime.inner()))
            else {
                break;
            };
            let enabled = match commands::enabled_local_usage_sources(&runtime) {
                Ok(enabled) => enabled,
                Err(error) => {
                    tracing::warn!("local usage opt-in state unreadable: {error}");
                    Vec::new()
                }
            };
            let mut stored = 0usize;
            if !enabled.is_empty() {
                match commands::scan_sources(Arc::clone(&runtime), None).await {
                    Ok(views) => stored = views.iter().map(|view| view.new_events).sum(),
                    Err(error) => {
                        tracing::warn!("background local usage scan failed: {error}");
                    }
                }
            }
            if stored > 0 {
                let _ = handle.emit(commands::LOCAL_USAGE_UPDATED_EVENT, stored);
            }
            tokio::time::sleep(commands::next_scan_delay(&runtime, enabled.len())).await;
        }
    });
}

/// How long after startup the first release probe waits, and how often a
/// running release build re-probes afterwards.
///
/// Update checks used to ride the background refresh loop, so a
/// tray-resident instance fetched the release manifest up to once a minute
/// and the release's download counter mostly measured heartbeats instead of
/// people. They are now an independent, low-frequency task: one check
/// shortly after startup, then one per day. The settings page's manual
/// "检查更新" button stays on-demand, and the background refresh loop is
/// free to wake at its own cadence.
const UPDATE_FIRST_CHECK_DELAY: std::time::Duration = std::time::Duration::from_secs(30);
const UPDATE_CHECK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// Whether this build may talk to the production updater at all.
///
/// Debug builds never do: no plugin, no startup probe, and the check/install
/// commands answer with a clear error. Test suites launch dozens of real
/// processes; without this gate every one of them would be counted as a
/// release download. Release builds keep the real updater, including the
/// `TOKENOWL_UPDATER_DRILL` QA drill.
fn updater_runtime_enabled() -> bool {
    !cfg!(debug_assertions)
}

/// Owns the release build's low-frequency update probes. Checks run strictly
/// sequentially inside this one task, so no concurrency guard is needed.
fn start_updater_task(app: &AppHandle) {
    if !updater_runtime_enabled() {
        return;
    }
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        // Let startup work (database open, first refresh) settle before the
        // first network probe.
        tokio::time::sleep(UPDATE_FIRST_CHECK_DELAY).await;
        loop {
            emit_update_if_available(&handle);
            tokio::time::sleep(UPDATE_CHECK_INTERVAL).await;
        }
    });
}

fn emit_update_if_available(app: &AppHandle) {
    if !updater_runtime_enabled() {
        return;
    }
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let Ok(updater) = handle.updater() else {
            return;
        };
        let Ok(Some(update)) = updater.check().await else {
            return;
        };
        let _ = handle.emit(
            "app:update-available",
            UpdateInfo {
                version: update.version,
                notes: update.body,
                published_at: update.date.map(|date| date.to_string()),
            },
        );
    });
}

/// Resolves the directory that holds the database, exports, and community
/// packs.
///
/// Debug builds accept `TOKENOWL_TEST_DATA_DIR` so the native end-to-end
/// harness can own a disposable application directory; release builds ignore
/// the variable entirely and always use the platform app-data location. A
/// relative override is rejected rather than silently resolved against the
/// process working directory.
fn data_directory(app: &tauri::App) -> Result<std::path::PathBuf, std::io::Error> {
    let directory = if cfg!(debug_assertions) {
        match std::env::var_os("TOKENOWL_TEST_DATA_DIR") {
            Some(value) if !value.is_empty() => {
                let path = std::path::PathBuf::from(value);
                if !path.is_absolute() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "TOKENOWL_TEST_DATA_DIR must be an absolute path",
                    ));
                }
                path
            }
            _ => app
                .path()
                .app_data_dir()
                .map_err(|error| std::io::Error::other(error.to_string()))?,
        }
    } else {
        app.path()
            .app_data_dir()
            .map_err(|error| std::io::Error::other(error.to_string()))?
    };
    std::fs::create_dir_all(&directory)?;
    Ok(directory)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
/// Starts the `TokenOwl` desktop application.
/// Builds the Tauri builder with the desktop plugin set.
///
/// The updater plugin ships in release builds only: a dev or test binary
/// must never heartbeat the production release endpoint, where every check
/// is a counted GitHub download and one native test run launches dozens of
/// processes.
fn tauri_builder() -> tauri::Builder<tauri::Wry> {
    // The single-instance plugin must be registered first: a second launch
    // forwards its argv to this process and exits, so there is never a second
    // tray, scheduler, or SQLite writer. The callback surfaces the existing
    // dashboard instead of leaving the second launch silent.
    #[cfg(desktop)]
    let builder =
        tauri::Builder::default().plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            let _ = open_dashboard(app.clone());
        }));
    #[cfg(not(desktop))]
    let builder = tauri::Builder::default();
    let builder = builder
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_global_shortcut::Builder::new().build());
    if updater_runtime_enabled() {
        builder.plugin(tauri_plugin_updater::Builder::new().build())
    } else {
        builder
    }
}

/// Starts the `TokenOwl` desktop application.
///
/// # Panics
///
/// Panics when the Tauri runtime fails to start, which is fatal for the process.
#[allow(clippy::too_many_lines)]
pub fn run() {
    tauri_builder()
        .setup(|app| {
            let database_path = data_directory(app)?.join("tokenowl.sqlite3");
            let runtime =
                commands::AppRuntime::new(database_path).map_err(std::io::Error::other)?;
            // Retry credential deletions a previous run left queued before
            // anything else touches the credential store.
            runtime.run_startup_cleanup();
            app.manage(Arc::new(runtime));
            app.manage(Arc::new(Mutex::new(RuntimeState::default())));
            app.manage(Arc::new(Mutex::new(DashboardGeometry::default())));
            // tao registers only a 16px ICON_SMALL from the embedded resource
            // and never an ICON_BIG, so the taskbar (and Alt-Tab) upscale the
            // 16px bitmap and render the app icon blurry on any scaled display.
            // Handing every window a high-resolution icon makes each shell
            // surface downscale from real pixels instead.
            let window_icon = tauri::include_image!("icons/128x128@2x.png");
            for label in ["main", "bubble"] {
                if let Some(window) = app.get_webview_window(label) {
                    let _ = window.set_icon(window_icon.clone());
                    if label == "bubble" {
                        apply_tool_window_style(&window);
                        // The OS width clamp runs at creation, before the
                        // style above exists; re-requesting the configured
                        // size now that the clamp is lifted brings the window
                        // down to its real 56×56 logical footprint.
                        let _ = window.set_size(tauri::LogicalSize::new(
                            BUBBLE_LOGICAL_SIZE,
                            BUBBLE_LOGICAL_SIZE,
                        ));
                    } else {
                        // Re-assert the minimum on the live window: the config
                        // value can be lost before the OS clamp is installed.
                        apply_dashboard_size_limits(&window);
                        // The dashboard must be born inside the work area so
                        // its bottom dock is visible at the default size —
                        // the OS's own placement ignores the taskbar/Dock.
                        // The compositor may not report a monitor yet, so the
                        // fit retries in the background.
                        fit_dashboard_when_monitor_ready(window.clone());
                    }
                }
            }
            setup_tray(app)?;
            setup_shortcuts(app.handle());
            // Keeps the system proxy current where the app resolves it.
            #[cfg(windows)]
            start_system_proxy_task(app.handle());
            start_background_tasks(app.handle());
            start_local_usage_task(app.handle());
            start_updater_task(app.handle());
            start_drill_hooks(app.handle());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_bubble_position,
            save_bubble_position,
            open_dashboard,
            hide_dashboard,
            minimize_dashboard,
            show_bubble,
            stabilize_bubble_window,
            persist_bubble_position,
            titlebar_double_click,
            reset_dashboard_window,
            commands::accounts_list,
            commands::accounts_create,
            commands::account_target_is_lan,
            commands::accounts_delete,
            commands::accounts_update_credential,
            commands::accounts_export_config,
            commands::accounts_import_preview,
            commands::accounts_import_pick_file,
            commands::agent_import_preview,
            commands::agent_import_lan_consent,
            commands::agent_import_commit,
            commands::magpie_settings_get,
            commands::magpie_settings_set,
            commands::magpie_sync,
            commands::magpie_reset_cursor,
            commands::magpie_backfill,
            commands::magpie_activity,
            commands::magpie_clear,
            commands::accounts_refresh,
            commands::account_endpoint_test,
            commands::diagnostics_preview,
            commands::diagnostics_export,
            commands::refresh_settings_get,
            commands::refresh_settings_set,
            commands::manifest_profiles,
            commands::lan_consent_begin,
            commands::proxy_get,
            commands::proxy_set,
            commands::proxy_routing_get,
            commands::proxy_routing_set,
            commands::proxy_system_get,
            commands::lan_trust_list,
            commands::lan_trust_add,
            commands::lan_trust_remove,
            commands::dock_state_get,
            commands::dock_state_set,
            commands::local_usage_sources_get,
            commands::local_usage_source_set,
            commands::local_usage_scan,
            commands::local_usage_summary,
            commands::local_usage_clear,
            commands::history_export,
            commands::notifications_list,
            commands::notifications_mark_read,
            commands::notification_preferences_get,
            commands::notification_preferences_set,
            commands::history_summary,
            commands::usage_windows,
            commands::history_breakdown,
            commands::provider_matrix,
            commands::open_project_page,
            #[cfg(desktop)]
            updater_check,
            #[cfg(desktop)]
            updater_install,
        ])
        .on_window_event(|window, event| {
            // A tray-resident app must not lose its only dashboard to
            // Alt+F4: once the window is destroyed, "Open Dashboard" has
            // nothing to show and the only recovery is quitting. Hiding
            // keeps the webview alive; the tray and the bubble both bring
            // it back through open_dashboard.
            if let tauri::WindowEvent::CloseRequested { api, .. } = event
                && window.label() == "main"
            {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running TokenOwl");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_builds_never_run_the_release_updater() {
        // Test binaries are debug builds: the updater must be compiled out
        // so a native test run cannot pollute release download counts.
        // Flipping `updater_runtime_enabled` means consciously updating this
        // guard together with the release drill's expectations.
        assert!(!updater_runtime_enabled());
    }

    #[test]
    fn update_checks_never_ride_the_refresh_loop() {
        // The refresh loop may wake as often as every 60 s; the updater must
        // stay an independent, low-frequency task. These bounds fail loudly
        // if someone couples the two again.
        assert!(UPDATE_CHECK_INTERVAL >= std::time::Duration::from_secs(6 * 60 * 60));
        assert!(UPDATE_FIRST_CHECK_DELAY >= std::time::Duration::from_secs(1));
    }

    #[test]
    #[allow(clippy::cast_possible_truncation)] // the values are whole pixels
    fn the_declared_window_geometry_matches_the_config_file() {
        // The window is created from tauri.conf.json before any Rust runs, so
        // a drift between the config and these constants would silently give
        // the double-click reset a different size than the app starts with.
        let config = include_str!("../../tauri.conf.json");
        for expected in [
            format!("\"width\": {}", DASHBOARD_DEFAULT_SIZE.0 as i64),
            format!("\"height\": {}", DASHBOARD_DEFAULT_SIZE.1 as i64),
            format!("\"minWidth\": {}", DASHBOARD_MIN_SIZE.0 as i64),
            format!("\"minHeight\": {}", DASHBOARD_MIN_SIZE.1 as i64),
        ] {
            assert!(
                config.contains(&expected),
                "tauri.conf.json is missing {expected}"
            );
        }
    }

    #[test]
    fn fit_into_work_area_shrinks_and_respects_minimums() {
        // The default fits untouched.
        assert_eq!(
            fit_into_work_area((760.0, 720.0), (560.0, 480.0), (1280.0, 1032.0)),
            (760.0, 720.0)
        );
        // A short work area (small laptop minus taskbar) shrinks the height
        // to fill it — the minimum never wins over the area.
        assert_eq!(
            fit_into_work_area((760.0, 720.0), (560.0, 480.0), (1280.0, 640.0)),
            (760.0, 640.0)
        );
        // Tiny area: the height follows the area even under the minimum —
        // visibility beats the minimum size — while the width still fits.
        assert_eq!(
            fit_into_work_area((760.0, 720.0), (560.0, 480.0), (900.0, 400.0)),
            (760.0, 400.0)
        );
        // Degenerate area leaves the wanted size alone.
        assert_eq!(
            fit_into_work_area((760.0, 720.0), (560.0, 480.0), (0.0, 0.0)),
            (760.0, 720.0)
        );
    }

    #[test]
    fn the_double_click_cycle_only_maximizes_from_the_remembered_default() {
        // A hand-resized window is never mistaken for the default, so the
        // first double click always restores instead of maximizing.
        let default = (1140u32, 1008u32);
        assert!(!same_size(default, (1470, 840)));
        assert!(!same_size(default, (1280, 672)));
        assert!(same_size(default, default));
        // The window manager may round by a pixel or two; that must still
        // count as the default or the second click would restore forever.
        assert!(same_size(default, (default.0 + 2, default.1 - 2)));
        assert!(!same_size(default, (default.0 + 3, default.1)));
    }

    #[test]
    fn centered_origin_honors_a_work_area_offset() {
        // Work area starts below a top-anchored menu bar and ends above a
        // bottom Dock: centering must stay inside that band, not the screen.
        let (x, y) = centered_origin((640, 540), (760, 720), (0, 48), (1280, 984));
        assert_eq!(x, 260);
        assert_eq!(y, 48 + (984 - 720) / 2);
    }

    #[cfg(windows)]
    #[test]
    fn a_new_morph_epoch_supersedes_the_previous_owner() {
        // Rapid expand→collapse used to let the older task's final clear
        // overwrite the newer shape; only the latest owner may touch the
        // region now.
        let first = MorphEpoch::begin();
        let second = MorphEpoch::begin();
        assert!(!first.is_current());
        assert!(second.is_current());
    }

    #[test]
    fn centered_origin_puts_the_bubble_center_at_the_window_center() {
        // A 760×720 dashboard centered on a bubble at (1000, 500); the
        // monitor is tall enough for the window to fit without clamping.
        let (x, y) = centered_origin((1000, 500), (760, 720), (0, 0), (1920, 1080));
        assert_eq!((x, y), (620, 140));
    }

    #[test]
    fn centered_origin_clamps_to_the_monitor_bounds() {
        // A bubble parked at the far bottom-right would push the dashboard
        // off-monitor; the clamp keeps it fully on screen.
        let (x, y) = centered_origin((1900, 1050), (760, 720), (0, 0), (1920, 1080));
        assert_eq!((x, y), (1160, 360));
    }

    #[test]
    fn centered_origin_aligns_to_the_monitor_origin_when_the_monitor_is_smaller() {
        let (x, y) = centered_origin((400, 300), (760, 720), (0, 0), (640, 480));
        assert_eq!((x, y), (0, 0));
    }

    #[test]
    fn centered_origin_respects_the_monitor_origin_offset() {
        // Second monitor placed to the right of the primary.
        let (x, y) = centered_origin((2500, 300), (760, 720), (1920, 0), (1920, 1080));
        assert_eq!((x, y), (2120, 0));
    }

    #[test]
    fn clamp_anchor_keeps_inside_points_untouched() {
        assert_eq!(
            clamp_anchor_to_rect(120.0, 90.0, 760.0, 720.0),
            (120.0, 90.0)
        );
    }

    #[test]
    fn clamp_anchor_pulls_offwindow_points_onto_the_window_edge() {
        // A bubble docked 300px right of the dashboard: the collapse target
        // becomes the dashboard's right edge rather than an invisible point.
        assert_eq!(
            clamp_anchor_to_rect(1060.0, 400.0, 760.0, 720.0),
            (760.0, 400.0)
        );
        assert_eq!(
            clamp_anchor_to_rect(-100.0, 800.0, 760.0, 720.0),
            (0.0, 720.0)
        );
    }

    #[cfg(windows)]
    #[test]
    fn region_radius_starts_at_the_bubble_and_ends_clearing_the_corners() {
        // The endpoints are exact by construction (ease 0 and 1); compare
        // with a hair of tolerance to keep the linter happy.
        assert!((region_radius_at(0.0, 28.0, 749.0) - 28.0).abs() < 1e-9);
        assert!((region_radius_at(1.0, 28.0, 749.0) - 749.0).abs() < 1e-9);
    }

    #[cfg(windows)]
    #[test]
    fn region_radius_is_monotonic_and_eases_through_the_middle() {
        let mut previous = 28.0;
        for step in 1..=20 {
            let t = f64::from(step) / 20.0;
            let radius = region_radius_at(t, 28.0, 749.0);
            assert!(radius > previous, "radius must grow with t");
            previous = radius;
        }
        // Ease-out moves faster than linear early on: at the half-way mark
        // the radius is already well past the linear midpoint.
        let halfway = region_radius_at(0.5, 28.0, 749.0);
        assert!(halfway > f64::midpoint(28.0, 749.0));
    }

    #[cfg(windows)]
    #[test]
    fn region_radius_tolerates_out_of_range_progress() {
        // A stray step beyond [0, 1] must clamp, not extrapolate past the
        // corner-clearing radius.
        assert!((region_radius_at(-0.5, 28.0, 749.0) - 28.0).abs() < 1e-9);
        assert!((region_radius_at(1.5, 28.0, 749.0) - 749.0).abs() < 1e-9);
    }

    #[cfg(windows)]
    #[test]
    fn morph_step_count_scales_with_duration_while_animation_is_on() {
        assert_eq!(
            morph_step_count(std::time::Duration::from_millis(380), true),
            23
        );
        assert_eq!(
            morph_step_count(std::time::Duration::from_millis(300), true),
            18
        );
    }

    #[cfg(windows)]
    #[test]
    fn morph_step_count_never_returns_zero_and_honors_the_os_switch() {
        // Sub-frame durations still own the region for one step.
        assert_eq!(
            morph_step_count(std::time::Duration::from_millis(5), true),
            1
        );
        // Reduced motion: exactly one step — the end state, no easing frames.
        assert_eq!(
            morph_step_count(std::time::Duration::from_millis(380), false),
            1
        );
    }
}
