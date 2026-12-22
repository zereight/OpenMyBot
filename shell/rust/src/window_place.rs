use std::{fs, path::Path};

use serde_json::{Value, json};
use tao::{
    dpi::{LogicalPosition, LogicalSize},
    window::Window,
};

const SMALLEST: (f64, f64) = (840.0, 620.0);
const USUAL: (f64, f64) = (1440.0, 900.0);

#[derive(Clone, Copy, Debug, PartialEq)]
struct Frame {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

const FILE: &str = "window-state.json";

fn read(user_data: &Path) -> Option<(Frame, bool)> {
    let saved: Value = serde_json::from_slice(&fs::read(user_data.join(FILE)).ok()?).ok()?;
    let part = |name: &str| saved["bounds"][name].as_f64();
    let frame = Frame {
        x: part("x")?,
        y: part("y")?,
        width: part("width")?,
        height: part("height")?,
    };
    (frame.width > 0.0 && frame.height > 0.0).then(|| (frame, saved["maximized"] == true))
}

/// The saved place on the screen it is mostly on; None when that screen is gone.
fn on_screen(saved: Frame, screens: &[Frame]) -> Option<Frame> {
    let shared = |screen: &Frame| {
        let width = (saved.x + saved.width).min(screen.x + screen.width) - saved.x.max(screen.x);
        let height = (saved.y + saved.height).min(screen.y + screen.height) - saved.y.max(screen.y);
        width.max(0.0) * height.max(0.0)
    };
    let screen = screens
        .iter()
        .max_by(|one, other| shared(one).total_cmp(&shared(other)))
        .filter(|screen| shared(screen) > 0.0)?;
    let width = saved.width.max(SMALLEST.0).min(screen.width);
    let height = saved.height.max(SMALLEST.1).min(screen.height);
    Some(Frame {
        x: saved.x.clamp(screen.x, screen.x + screen.width - width),
        y: saved.y.clamp(screen.y, screen.y + screen.height - height),
        width,
        height,
    })
}

/// Puts the window where the desktop app or this shell last left it.
pub fn restore(window: &Window, user_data: &Path) {
    let screens: Vec<Frame> = window
        .available_monitors()
        .map(|monitor| {
            let scale = monitor.scale_factor();
            let at = monitor.position().to_logical::<f64>(scale);
            let size = monitor.size().to_logical::<f64>(scale);
            Frame {
                x: at.x,
                y: at.y,
                width: size.width,
                height: size.height,
            }
        })
        .collect();
    let saved = read(user_data);
    let Some(frame) = saved.and_then(|(frame, _)| on_screen(frame, &screens)) else {
        window.set_inner_size(LogicalSize::new(USUAL.0, USUAL.1));
        return;
    };
    let scale = window.scale_factor();
    let title = window.outer_size().to_logical::<f64>(scale).height
        - window.inner_size().to_logical::<f64>(scale).height;
    window.set_inner_size(LogicalSize::new(frame.width, frame.height - title));
    window.set_outer_position(LogicalPosition::new(frame.x, frame.y));
    if saved.is_some_and(|(_, maximized)| maximized) {
        window.set_maximized(true);
    }
}

pub fn keep(window: &Window, user_data: &Path) {
    if window.fullscreen().is_some() || window.is_minimized() {
        return;
    }
    let scale = window.scale_factor();
    let Ok(at) = window.outer_position() else {
        return;
    };
    let (at, size) = (
        at.to_logical::<f64>(scale),
        window.outer_size().to_logical::<f64>(scale),
    );
    let place = json!({
        "bounds": {
            "x": at.x.round() as i64, "y": at.y.round() as i64,
            "width": size.width.round() as i64, "height": size.height.round() as i64,
        },
        "maximized": window.is_maximized(),
    });
    let temporary = user_data.join(format!("window-state.{}.tmp", std::process::id()));
    let kept = fs::create_dir_all(user_data)
        .and_then(|()| fs::write(&temporary, place.to_string()))
        .and_then(|()| fs::rename(&temporary, user_data.join(FILE)));
    if let Err(error) = kept {
        eprintln!("omb-shell: the window's place was not kept: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::{Frame, on_screen};

    fn frame(x: f64, y: f64, width: f64, height: f64) -> Frame {
        Frame {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn a_window_comes_back_whole_on_a_screen_that_is_there() {
        let screens = [
            frame(0.0, 0.0, 1728.0, 1117.0),
            frame(1728.0, 0.0, 2560.0, 1440.0),
        ];
        let same = frame(206.0, 34.0, 1522.0, 1083.0);
        assert_eq!(on_screen(same, &screens), Some(same));
        assert_eq!(
            on_screen(frame(3000.0, 900.0, 1500.0, 900.0), &screens),
            Some(frame(2788.0, 540.0, 1500.0, 900.0))
        );
        assert_eq!(
            on_screen(frame(3000.0, 100.0, 1500.0, 900.0), &screens[..1]),
            None
        );
        assert_eq!(
            on_screen(frame(10.0, 10.0, 100.0, 100.0), &screens),
            Some(frame(10.0, 10.0, 840.0, 620.0))
        );
    }
}
