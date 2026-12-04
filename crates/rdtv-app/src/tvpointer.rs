//! The TV's own pointer (the large Magic Remote cursor) while a captured mouse is in use.
//!
//! A mouse grabbed by `evgrab` never reaches the TV, but the TV keeps drawing its pointer
//! where it was last left, over the picture. It is hidden with `SDL_webOSCursorVisibility`
//! (SDL-webOS; one Wayland request to the TV's input manager, which affects the pointer as
//! a whole) as soon as the captured mouse is used, and shown again when the Magic Remote is.
//!
//! "The Magic Remote is used" must not be read from every SDL motion event: SDL also reports
//! motion when the pointer enters the window (which the TV may do when the pointer is hidden
//! or shown), and a remote lying on the table can report tiny movements. So the pointer comes
//! back only after the remote has moved some distance, counted from a short moment after
//! hiding, or when the remote's button is pressed.

use std::time::{Duration, Instant};

/// Motion reported this soon after hiding is the TV settling, not the remote being used.
const SETTLE: Duration = Duration::from_millis(400);
/// Remote movement (in window pixels) that counts as "using the Magic Remote".
const SHOW_DISTANCE: i32 = 24;

/// Calls `SDL_webOSCursorVisibility`; `None` when this SDL has no such function.
pub type VisibilityFn = fn(bool) -> Option<bool>;

pub struct TvPointer {
    call: VisibilityFn,
    hidden: bool,
    hidden_at: Option<Instant>,
    /// Where the remote's pointer was when movement started counting.
    anchor: Option<(i32, i32)>,
    last_sdl_pos: Option<(i32, i32)>,
    /// For the Info screen.
    pub status: String,
}

impl Default for TvPointer {
    fn default() -> Self {
        Self::new(sdl_cursor_visibility)
    }
}

impl TvPointer {
    pub fn new(call: VisibilityFn) -> Self {
        TvPointer {
            call,
            hidden: false,
            hidden_at: None,
            anchor: None,
            last_sdl_pos: None,
            status: "shown (no captured mouse used yet)".to_owned(),
        }
    }

    pub fn hidden(&self) -> bool {
        self.hidden
    }

    /// The captured mouse was used: hide the TV's pointer (once).
    pub fn mouse_used(&mut self, now: Instant) {
        if self.hidden {
            // Distance counts from where the remote was the last time the mouse was used, so
            // slow drift of a remote lying still over a long mouse session never adds up.
            if self.hidden_at.is_some_and(|t| now.duration_since(t) >= SETTLE) {
                self.anchor = self.last_sdl_pos;
            }
            return;
        }
        self.hidden = true;
        self.hidden_at = Some(now);
        self.anchor = self.last_sdl_pos;
        self.status = match (self.call)(false) {
            Some(true) => "hidden while the captured mouse is in use".to_owned(),
            Some(false) => "hide request failed (SDL_webOSCursorVisibility returned false)".to_owned(),
            None => "cannot be hidden (SDL has no SDL_webOSCursorVisibility)".to_owned(),
        };
        log::info!("TV pointer: {}", self.status);
    }

    /// Pointer motion from SDL, i.e. from the Magic Remote (a captured mouse never reaches
    /// SDL). Shows the TV's pointer again once the remote has really moved.
    pub fn remote_moved(&mut self, x: i32, y: i32, now: Instant) {
        self.last_sdl_pos = Some((x, y));
        if !self.hidden {
            return;
        }
        if self.hidden_at.is_some_and(|t| now.duration_since(t) < SETTLE) {
            self.anchor = Some((x, y));
            return;
        }
        let Some((ax, ay)) = self.anchor else {
            self.anchor = Some((x, y));
            return;
        };
        let (dx, dy) = ((x - ax) as i64, (y - ay) as i64);
        if dx * dx + dy * dy > (SHOW_DISTANCE as i64).pow(2) {
            self.show("the Magic Remote moved");
        }
    }

    /// A button from SDL (the Magic Remote's click): the remote is in use.
    pub fn remote_button(&mut self) {
        if self.hidden {
            self.show("the Magic Remote was clicked");
        }
    }

    /// Give the TV its pointer back (no captured mouse any more, leaving, quitting).
    pub fn show(&mut self, why: &str) {
        if !self.hidden {
            return;
        }
        self.hidden = false;
        self.hidden_at = None;
        self.anchor = None;
        (self.call)(true);
        self.status = format!("shown ({why})");
        log::info!("TV pointer: {}", self.status);
    }
}

/// `SDL_webOSCursorVisibility`, looked up at run time (SDL-webOS has it, other SDLs do not).
fn sdl_cursor_visibility(visible: bool) -> Option<bool> {
    type CursorFn = unsafe extern "C" fn(sdl2::sys::SDL_bool) -> sdl2::sys::SDL_bool;
    let p = crate::hwplane::sym(c"SDL_webOSCursorVisibility")?;
    // SAFETY: the symbol has this signature in SDL-webOS's SDL_system.h.
    let f: CursorFn = unsafe { std::mem::transmute(p) };
    let v = if visible {
        sdl2::sys::SDL_bool::SDL_TRUE
    } else {
        sdl2::sys::SDL_bool::SDL_FALSE
    };
    Some(unsafe { f(v) } == sdl2::sys::SDL_bool::SDL_TRUE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static CALLS: Mutex<Vec<bool>> = Mutex::new(Vec::new());
    fn fake(visible: bool) -> Option<bool> {
        CALLS.lock().unwrap().push(visible);
        Some(true)
    }
    fn ok(_: bool) -> Option<bool> {
        Some(true)
    }
    fn missing(_: bool) -> Option<bool> {
        None
    }

    #[test]
    fn hides_once_and_ignores_settling_and_jitter() {
        CALLS.lock().unwrap().clear();
        let t0 = Instant::now();
        let mut p = TvPointer::new(fake);
        p.remote_moved(500, 500, t0);
        p.mouse_used(t0);
        p.mouse_used(t0 + Duration::from_millis(10));
        assert!(p.hidden());
        // The TV re-reports the pointer right after hiding, even somewhere else.
        p.remote_moved(900, 100, t0 + Duration::from_millis(50));
        assert!(p.hidden(), "motion while settling does not show the pointer");
        // A remote on the table: a few pixels of jitter.
        p.remote_moved(905, 103, t0 + Duration::from_secs(2));
        p.remote_moved(898, 98, t0 + Duration::from_secs(3));
        assert!(p.hidden(), "jitter does not show the pointer");
        // Picked up and moved.
        p.remote_moved(960, 140, t0 + Duration::from_secs(4));
        assert!(!p.hidden());
        assert_eq!(*CALLS.lock().unwrap(), vec![false, true]);
    }

    #[test]
    fn remote_click_and_explicit_show() {
        let t0 = Instant::now();
        let mut p = TvPointer::new(ok);
        p.mouse_used(t0);
        p.remote_button();
        assert!(!p.hidden());
        p.remote_button(); // already shown: nothing
        p.mouse_used(t0);
        p.show("left the session");
        assert!(!p.hidden());
        assert!(p.status.contains("left the session"));
    }

    #[test]
    fn slow_drift_while_the_mouse_is_used_does_not_show() {
        let t0 = Instant::now();
        let mut p = TvPointer::new(ok);
        p.remote_moved(500, 500, t0);
        p.mouse_used(t0);
        for i in 1..=10 {
            let t = t0 + Duration::from_secs(i);
            p.remote_moved(500 + 10 * i as i32, 500, t); // 10 px per second, 100 px in all
            p.mouse_used(t + Duration::from_millis(500));
        }
        assert!(p.hidden(), "drift between mouse uses never reaches the distance");
        p.remote_moved(650, 500, t0 + Duration::from_secs(12));
        assert!(!p.hidden(), "a real move still shows it");
    }

    #[test]
    fn missing_function_is_reported() {
        let mut p = TvPointer::new(missing);
        p.mouse_used(Instant::now());
        assert!(p.status.contains("no SDL_webOSCursorVisibility"));
    }

    #[test]
    fn no_anchor_until_first_motion() {
        let t0 = Instant::now();
        let mut p = TvPointer::new(ok);
        p.mouse_used(t0); // no SDL position known yet
        p.remote_moved(10, 10, t0 + Duration::from_secs(1)); // sets the anchor only
        assert!(p.hidden());
        p.remote_moved(100, 10, t0 + Duration::from_secs(2));
        assert!(!p.hidden());
    }
}
