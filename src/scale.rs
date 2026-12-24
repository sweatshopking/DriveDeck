// SPDX-License-Identifier: GPL-3.0-or-later
//! The size of the interface: the desktop's, or one the user picked (App settings, Appearance).
//! Slint takes a size of its own from SLINT_SCALE_FACTOR while a window is made, so that is set before anything
//! else runs. Picked while the window is open, it changes there and then.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use slint::winit_030::winit::event::WindowEvent as Happened;
use slint::winit_030::winit::window::Window as Desktops;
use slint::winit_030::{EventResult, WinitWindowAccessor};

/// What Slint reads.
const SLINT: &str = "SLINT_SCALE_FACTOR";
/// Says that we set it, and not the user: a DriveDeck started by this one decides for itself.
const OURS: &str = "DRIVEDECK_SCALE";
/// The sizes to pick from, in percent.
const SIZES: [u32; 11] = [100, 110, 125, 140, 150, 160, 175, 200, 225, 250, 300];
/// The least room the settings window needs at 100 % (app.slint: AppWindow's smallest size), with some for a bar.
const LEAST: (f64, f64) = (780.0, 540.0 + 48.0);

/// The size in use, in percent. 0: the desktop's.
static NOW: AtomicU32 = AtomicU32::new(0);
/// `begin` told Slint a size.
static TOLD: AtomicBool = AtomicBool::new(false);

/// Before any window, and before anything else runs: the size that was picked.
///
/// # Safety
/// No other thread may be running yet.
pub unsafe fn begin(picked: Option<u32>) {
    // SAFETY: as the caller promises
    unsafe {
        if std::env::var_os(OURS).is_some() {
            std::env::remove_var(OURS);
            std::env::remove_var(SLINT);
        }
        if let Some(p) = picked.and_then(sane) {
            std::env::set_var(SLINT, (f64::from(p) / 100.0).to_string());
            std::env::set_var(OURS, "1");
            NOW.store(p, Ordering::Relaxed);
            TOLD.store(true, Ordering::Relaxed);
        }
    }
}

/// A size from the settings file, which anyone can edit: nothing that can't be read or doesn't fit anywhere.
fn sane(percent: u32) -> Option<u32> {
    (percent > 0).then(|| percent.clamp(SIZES[0], SIZES[SIZES.len() - 1]))
}

/// Other programs get the environment as it was.
pub fn leave_out(c: &mut std::process::Command) {
    if TOLD.load(Ordering::Relaxed) {
        c.env_remove(SLINT).env_remove(OURS);
    }
}

/// The biggest size the settings window still fits at on a screen of this many pixels.
fn most(screen: (u32, u32)) -> u32 {
    let fits = (f64::from(screen.0) / LEAST.0).min(f64::from(screen.1) / LEAST.1);
    ((fits * 100.0) as u32).max(SIZES[0])
}

/// The biggest screen there is. None while the desktop hasn't said.
fn screen(w: &Desktops) -> Option<(u32, u32)> {
    w.available_monitors()
        .map(|m| (m.size().width, m.size().height))
        .filter(|s| s.0 > 0 && s.1 > 0)
        .max_by_key(|s| most(*s))
}

/// The sizes to offer: those that fit, and the one that's picked.
pub fn offered(w: &slint::Window, picked: Option<u32>) -> Vec<u32> {
    let most = w.with_winit_window(screen).flatten().map(most);
    offer(most, picked.and_then(sane))
}

fn offer(most: Option<u32>, picked: Option<u32>) -> Vec<u32> {
    let mut all: Vec<u32> = SIZES.to_vec();
    all.retain(|s| most.is_none_or(|m| *s <= m));
    all.extend(picked);
    all.sort_unstable();
    all.dedup();
    all
}

/// Another size, in a window that's open. The window stays as big as it is, unless too little would fit in it.
pub fn set(w: &slint::Window, picked: Option<u32>) {
    let picked = picked.and_then(sane);
    NOW.store(picked.unwrap_or(0), Ordering::Relaxed);
    let desktop = w.with_winit_window(|w| {
        (
            w.scale_factor(),
            w.is_maximized() || w.fullscreen().is_some(),
        )
    });
    let (desktop, whole) = desktop.unwrap_or((1.0, false));
    let to = picked.map_or(desktop as f32, |p| p as f32 / 100.0);
    tell(w, to);
    let (had, least) = (w.size(), |v: f64| (v * f64::from(to)).ceil() as u32);
    let need = (
        had.width.max(least(LEAST.0)),
        had.height.max(least(LEAST.1 - 48.0)),
    );
    if !whole && need != (had.width, had.height) {
        w.set_size(slint::PhysicalSize::new(need.0, need.1));
    }
}

/// When the window opens: a size picked on a bigger screen than there is now becomes as big as still fits, until
/// there's room again, and the window no bigger than the screen.
pub fn fit(w: &slint::Window) {
    let now = NOW.load(Ordering::Relaxed);
    let Some(screen) = w.with_winit_window(screen).flatten().filter(|_| now > 0) else {
        return;
    };
    if now > most(screen) {
        set(w, Some(most(screen)));
    }
    let (had, bar) = (w.size(), (48.0 * f64::from(w.scale_factor())) as u32);
    let to = (
        had.width.min(screen.0),
        had.height.min(screen.1.saturating_sub(bar)),
    );
    if to != (had.width, had.height) {
        w.set_size(slint::PhysicalSize::new(to.0, to.1));
    }
}

fn tell(w: &slint::Window, to: f32) {
    use slint::platform::WindowEvent;
    let size = w.size();
    w.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: to });
    w.dispatch_event(WindowEvent::Resized {
        size: size.to_logical(to),
    });
}

/// The desktop's own size changed, or the window went to another screen: that counts only when it's followed.
/// (Slint would follow it if it was told nothing at the start, and wouldn't if it was.)
pub fn happened(w: &slint::Window, what: &Happened) -> EventResult {
    let Happened::ScaleFactorChanged { scale_factor, .. } = what else {
        return EventResult::Propagate;
    };
    if NOW.load(Ordering::Relaxed) > 0 {
        return EventResult::PreventDefault;
    }
    if TOLD.load(Ordering::Relaxed) {
        tell(w, *scale_factor as f32);
    }
    EventResult::Propagate
}

/// The interface has a size of its own, not the desktop's.
pub fn picked() -> bool {
    NOW.load(Ordering::Relaxed) > 0
}

/// How many of the interface's own pixels one of the desktop's is.
pub fn per_pixel(desktop: f64) -> f64 {
    match NOW.load(Ordering::Relaxed) {
        0 => 1.0,
        p => desktop * 100.0 / f64::from(p),
    }
}

/// Slint 1.18 takes its own pixels for the desktop's when it makes a window fit its limits by itself. For a window that's
/// always `width` of its own pixels wide: the size it should have been, if that happened.
pub fn right(w: &slint::Window, is: (u32, u32), width: f64) -> Option<slint::PhysicalSize> {
    let desktop = w.with_winit_window(|w| w.scale_factor())?;
    let (is, by) = ((f64::from(is.0), f64::from(is.1)), 1.0 / per_pixel(desktop));
    // (a window manager may add a pixel or two)
    let wrong = picked() && (is.0 - width * desktop).abs() < 3.0 && (by - 1.0).abs() > 0.02;
    let of = |v: f64| (v * by).round() as u32;
    wrong.then(|| slint::PhysicalSize::new((width * desktop * by).round() as u32, of(is.1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_sizes_that_fit_the_screen_are_offered() {
        assert_eq!(offer(Some(most((1366, 768))), None), [100, 110, 125]);
        assert_eq!(offer(Some(most((1920, 1080))), None).last(), Some(&175));
        assert_eq!(offer(Some(most((3840, 2160))), None), SIZES);
        // (a small one still has the usual size)
        assert_eq!(offer(Some(most((800, 480))), None), [100]);
        // a screen that isn't known, and one picked on a bigger screen or by hand
        assert_eq!(offer(None, None), SIZES);
        assert_eq!(offer(Some(130), Some(160)), [100, 110, 125, 160]);
        assert_eq!(offer(Some(130), Some(115)), [100, 110, 115, 125]);
    }

    #[test]
    fn a_size_that_makes_no_sense_does_no_harm() {
        assert_eq!(sane(0), None);
        assert_eq!(sane(4), Some(100));
        assert_eq!(sane(160), Some(160));
        assert_eq!(sane(90_000), Some(300));
    }
}
