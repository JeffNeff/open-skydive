//! Working beside the user: the agent keeps its own pointer.
//!
//! macOS has one mouse pointer. With `behavior.own_cursor` on, the agent draws
//! its own on the overlay and leaves the real one to the user: moving the
//! mouse no longer pauses a task. Buttons and links are pressed through
//! Accessibility. What can't be pressed that way borrows the real pointer for
//! a moment and puts it back where it was.
//!
//! There is also one keyboard focus. When the user goes to another app, the
//! agent waits, so nothing it types or clicks lands in theirs, and brings its
//! own app back once they have paused.

use std::time::Duration;

/// The user has left the computer alone when nothing was moved, clicked or typed for this long.
pub const PAUSED: Duration = Duration::from_secs(15);
/// How long to wait for a mouse button the user is holding (a drag).
const HELD: Duration = Duration::from_secs(4);

/// Whose app is in front, compared with the one the agent works in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Front {
    /// The agent's app, or Open Skydive itself.
    Same,
    /// Another app, but the user touched nothing: the agent's own step
    /// brought it there, so it works in that one now.
    Moved,
    /// The user went there.
    User,
}

/// `opens`: the agent's last step can bring another app to the front (a
/// click, a key, opening something). Typing and scrolling can't, so after
/// them a new app in front is the user's doing, even when their click was
/// too close to the step to be told apart.
pub fn whose(front: i32, ours: i32, work: Option<i32>, touched: bool, opens: bool) -> Front {
    match work {
        _ if front == ours => Front::Same,
        Some(w) if w == front => Front::Same,
        Some(_) if touched || !opens => Front::User,
        _ => Front::Moved,
    }
}

/// Where the pointer goes after it was borrowed for `used_at`: back to where
/// it was, plus what the user moved it meanwhile. That is little, as a click
/// takes some 50 ms; a large difference means something else happened, and
/// then it goes back to exactly where it was.
fn back_to(was: (f64, f64), used_at: (i32, i32), now: (f64, f64)) -> (f64, f64) {
    let (dx, dy) = (now.0 - used_at.0 as f64, now.1 - used_at.1 as f64);
    if dx.abs() > 80.0 || dy.abs() > 80.0 { was } else { (was.0 + dx, was.1 + dy) }
}

#[cfg(target_os = "macos")]
mod mac {
    use super::{back_to, HELD};
    use std::ffi::c_void;
    use std::time::{Duration, Instant};

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGPoint {
        x: f64,
        y: f64,
    }
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventCreate(source: *const c_void) -> *mut c_void;
        fn CGEventGetLocation(event: *const c_void) -> CGPoint;
        fn CGWarpMouseCursorPosition(at: CGPoint) -> i32;
        fn CGAssociateMouseAndMouseCursorPosition(connected: u32) -> i32;
        fn CGEventSourceButtonState(state: i32, button: u32) -> bool;
        fn CGEventSourceCounterForEventType(state: i32, kind: u32) -> u32;
        fn CGEventSourceSecondsSinceLastEventType(state: i32, kind: u32) -> f64;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(cf: *const c_void);
    }
    const HID: i32 = 1; // kCGEventSourceStateHIDSystemState
    const ANY: u32 = u32::MAX; // kCGAnyInputEventType
    const LEFT_DOWN: u32 = 1;
    const RIGHT_DOWN: u32 = 3;
    const KEY_DOWN: u32 = 10;

    fn pointer() -> Option<(f64, f64)> {
        // SAFETY: a null source is allowed; the event is checked and released.
        unsafe {
            let ev = CGEventCreate(std::ptr::null());
            if ev.is_null() {
                return None;
            }
            let p = CGEventGetLocation(ev);
            CFRelease(ev);
            Some((p.x, p.y))
        }
    }

    fn count(kinds: &[u32]) -> u32 {
        // SAFETY: plain C calls without pointers.
        kinds.iter().fold(0u32, |n, k| n.wrapping_add(unsafe { CGEventSourceCounterForEventType(HID, *k) }))
    }

    /// Clicks and key presses so far. It only grows, so two readings tell
    /// whether anything was pressed in between.
    pub fn presses() -> u32 {
        count(&[LEFT_DOWN, RIGHT_DOWN, KEY_DOWN])
    }

    /// Clicks alone, to notice one while the agent itself is typing.
    pub fn clicks() -> u32 {
        count(&[LEFT_DOWN, RIGHT_DOWN])
    }

    /// `presses` once the agent's own have arrived: they are counted a
    /// moment after they are sent.
    pub fn presses_settled() -> u32 {
        let mut n = presses();
        for _ in 0..6 {
            std::thread::sleep(Duration::from_millis(25));
            let next = presses();
            if next == n {
                break;
            }
            n = next;
        }
        n
    }

    /// How long nothing was moved, clicked or typed.
    pub fn idle() -> Duration {
        // SAFETY: as above.
        let s = unsafe { CGEventSourceSecondsSinceLastEventType(HID, ANY) };
        Duration::try_from_secs_f64(s).unwrap_or_default()
    }

    /// Do `act` with the real pointer, which ends at `used_at`, then put it
    /// back. Waits first while the user is holding a button, so their drag
    /// isn't torn.
    pub fn borrow<T>(used_at: (i32, i32), act: impl FnOnce() -> anyhow::Result<T>) -> anyhow::Result<T> {
        let asked = Instant::now();
        // SAFETY: as above.
        while unsafe { CGEventSourceButtonState(HID, 0) || CGEventSourceButtonState(HID, 1) } {
            if asked.elapsed() > HELD {
                anyhow::bail!("the user is holding the mouse button, so nothing was clicked; try again in a moment");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let was = pointer();
        let out = act();
        // The events are delivered a moment after they are posted.
        std::thread::sleep(Duration::from_millis(30));
        if let (Some(was), Some(now)) = (was, pointer()) {
            let (x, y) = back_to(was, used_at, now);
            // SAFETY: as above. The second call ends the quarter second in
            // which macOS ignores the mouse after a warp.
            unsafe {
                CGWarpMouseCursorPosition(CGPoint { x, y });
                CGAssociateMouseAndMouseCursorPosition(1);
            }
        }
        out
    }
}

#[cfg(target_os = "macos")]
pub use mac::{borrow, clicks, idle, presses, presses_settled};

/// Only macOS can put the pointer back; elsewhere the mode is off.
#[cfg(not(target_os = "macos"))]
pub fn borrow<T>(_: (i32, i32), act: impl FnOnce() -> anyhow::Result<T>) -> anyhow::Result<T> {
    let _ = (back_to, HELD);
    act()
}
#[cfg(not(target_os = "macos"))]
pub fn presses() -> u32 {
    0
}
#[cfg(not(target_os = "macos"))]
pub fn clicks() -> u32 {
    0
}
#[cfg(not(target_os = "macos"))]
pub fn presses_settled() -> u32 {
    0
}
#[cfg(not(target_os = "macos"))]
pub fn idle() -> Duration {
    Duration::MAX
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_user_going_elsewhere_makes_it_wait() {
        let (ours, calculator, slack) = (1, 20, 30);
        // Nothing yet: whatever is in front is where it works.
        assert_eq!(whose(calculator, ours, None, true, true), Front::Moved);
        assert_eq!(whose(calculator, ours, Some(calculator), true, true), Front::Same);
        // Its own click opened another app.
        assert_eq!(whose(slack, ours, Some(calculator), false, true), Front::Moved);
        // The user clicked or pressed cmd+tab.
        assert_eq!(whose(slack, ours, Some(calculator), true, true), Front::User);
        // They did so while it was typing: their click wasn't told apart.
        assert_eq!(whose(slack, ours, Some(calculator), false, false), Front::User);
        // Typing to Open Skydive is not going elsewhere.
        assert_eq!(whose(ours, ours, Some(calculator), true, true), Front::Same);
    }

    #[test]
    fn the_pointer_goes_back_with_the_users_own_motion() {
        assert_eq!(back_to((100.0, 100.0), (500, 400), (500.0, 400.0)), (100.0, 100.0));
        assert_eq!(back_to((100.0, 100.0), (500, 400), (512.0, 395.0)), (112.0, 95.0));
        // The click hadn't arrived yet when the pointer was read.
        assert_eq!(back_to((100.0, 100.0), (500, 400), (100.0, 100.0)), (100.0, 100.0));
    }
}
