//! Persistent window geometry (display, coordinates, size, and windowed/maximized/fullscreen state).
//! Stored in `window_state.json` beside `config.json` with debounced saves on resize/move.

use gpui::{point, px, size, App, Bounds, DisplayId, Pixels, Task, Window, WindowBounds};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

const DEFAULT_W: f32 = 1240.0;
const DEFAULT_H: f32 = 820.0;
const SETTLE_MS: u64 = 400;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum SavedMode {
    Windowed,
    Maximized,
    Fullscreen,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedWindowState {
    mode: SavedMode,
    /// `[x, y, width, height]` in display coordinates when windowed.
    bounds: [f32; 4],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    display: Option<String>,
}

thread_local! {
    static CURRENT: RefCell<Option<SavedWindowState>> = RefCell::new(load());
}

fn state_path() -> PathBuf {
    let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
    base.join("retty").join("window_state.json")
}

fn load() -> Option<SavedWindowState> {
    fs::read_to_string(state_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
}

fn save_to_disk(st: &SavedWindowState) {
    let path = state_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(st) {
        let _ = fs::write(path, json);
    }
}

fn display_uuid(d: &dyn gpui::PlatformDisplay) -> Option<String> {
    d.uuid().ok().map(|u| u.to_string())
}

/// Resolve initial `(WindowBounds, Option<DisplayId>)` on launch: restores the saved display
/// and position when still valid on a connected monitor, otherwise centers with the saved size.
pub fn initial_window_bounds(cx: &App) -> (WindowBounds, Option<DisplayId>) {
    let Some(saved) = CURRENT.with(|c| c.borrow().clone()) else {
        let b = Bounds::centered(None, size(px(DEFAULT_W), px(DEFAULT_H)), cx);
        return (WindowBounds::Windowed(b), None);
    };
    let [x, y, w, h] = saved.bounds;
    let w = w.clamp(560.0, 6000.0);
    let h = h.clamp(380.0, 4000.0);
    let display = saved.display.as_deref().and_then(|want| {
        cx.displays()
            .into_iter()
            .find(|d| display_uuid(d.as_ref()).as_deref() == Some(want))
    });
    let origin = point(px(x), px(y));
    let bounds = match &display {
        Some(d) if !cfg!(target_os = "linux") && d.bounds().contains(&origin) => {
            Bounds::new(origin, size(px(w), px(h)))
        }
        _ => Bounds::centered(display.as_ref().map(|d| d.id()), size(px(w), px(h)), cx),
    };
    let wb = match saved.mode {
        SavedMode::Windowed => WindowBounds::Windowed(bounds),
        SavedMode::Maximized => WindowBounds::Maximized(bounds),
        SavedMode::Fullscreen => WindowBounds::Fullscreen(bounds),
    };
    (wb, display.map(|d| d.id()))
}

fn capture(window: &Window, cx: &App) -> Option<SavedWindowState> {
    let (mode, b): (SavedMode, Bounds<Pixels>) = match window.window_bounds() {
        WindowBounds::Windowed(b) => (SavedMode::Windowed, b),
        WindowBounds::Maximized(b) => (SavedMode::Maximized, b),
        WindowBounds::Fullscreen(b) => (SavedMode::Fullscreen, b),
    };
    if f32::from(b.size.width) < 200.0 || f32::from(b.size.height) < 160.0 {
        return None;
    }
    let display = window.display(cx).and_then(|d| display_uuid(d.as_ref()));
    CURRENT.with(|cell| {
        let mut slot = cell.borrow_mut();
        let bounds = match (mode, slot.as_ref()) {
            (SavedMode::Windowed, _) | (_, None) => [
                f32::from(b.origin.x),
                f32::from(b.origin.y),
                f32::from(b.size.width),
                f32::from(b.size.height),
            ],
            (_, Some(prev)) => prev.bounds,
        };
        let next = SavedWindowState {
            mode,
            bounds,
            display,
        };
        if slot.as_ref() == Some(&next) {
            return None;
        }
        *slot = Some(next.clone());
        Some(next)
    })
}

/// Schedule a debounced write after window move/resize. Dropping the returned `Task` cancels it.
pub fn schedule_save(window: &Window, cx: &App) -> Option<Task<()>> {
    let st = capture(window, cx)?;
    let ex = cx.background_executor().clone();
    Some(cx.background_executor().spawn(async move {
        ex.timer(Duration::from_millis(SETTLE_MS)).await;
        save_to_disk(&st);
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_saved_window_state_json() {
        let st = SavedWindowState {
            mode: SavedMode::Maximized,
            bounds: [120.0, 80.0, 1440.0, 900.0],
            display: Some("DISP-123".into()),
        };
        let json = serde_json::to_string(&st).unwrap();
        let back: SavedWindowState = serde_json::from_str(&json).unwrap();
        assert_eq!(back, st);
    }
}
