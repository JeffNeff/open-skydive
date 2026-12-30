//! Working in an app that stays behind the user's windows.
//!
//! With `behavior.behind_windows` on, the agent works in one app at a time
//! without bringing it to the front: it sees a picture of that app's windows
//! only, presses its controls through Accessibility, and sends clicks, keys
//! and text to that app instead of to the screen. The user's pointer,
//! keyboard and front app are left alone. What an app doesn't take this way
//! waits until the user has left the computer alone (see `beside`).

use anyhow::{bail, Result};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Screen points, top-left origin: x, y, width, height.
pub type Rect = (f64, f64, f64, f64);

/// The app the agent works in, and which of its windows are the agent's.
#[derive(Debug, Clone, PartialEq)]
pub struct Work {
    pub pid: i32,
    pub name: String,
    /// The window it started in.
    pub id: Option<u32>,
    /// The app's windows that were there and aren't part of the task: the
    /// user's own. They are not shown to the model and not clicked.
    pub others: Vec<u32>,
    /// The window it started in, when that was open before the task: what is
    /// in it is the user's.
    pub theirs: Option<u32>,
}

static WORK: Mutex<Option<Work>> = Mutex::new(None);

/// The app worked in behind the user's windows; None while working in front.
pub fn work() -> Option<Work> {
    WORK.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

pub fn set_work(w: Option<Work>) {
    let pid = w.as_ref().map(|w| w.pid);
    let before = std::mem::replace(&mut *WORK.lock().unwrap_or_else(|e| e.into_inner()), w);
    if let Some(left) = before.filter(|b| Some(b.pid) != pid) {
        leave(&left);
    }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
/// The task goes on in another window of the app.
pub fn moved_to(w: &Work, id: u32) {
    let mut now = WORK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(now) = now.as_mut().filter(|now| *now == w) {
        now.id = Some(id);
    }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
/// The user opened this window of the app worked in: it is none of the task's.
pub fn is_the_users(w: &Work, id: u32) {
    let mut now = WORK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(now) = now.as_mut().filter(|now| *now == w) {
        now.others.push(id);
    }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
/// The window worked in is gone: back to the whole screen, unless the agent
/// has moved on to another app meanwhile.
pub fn lost(w: &Work) {
    let mut now = WORK.lock().unwrap_or_else(|e| e.into_inner());
    if now.as_ref() == Some(w) {
        *now = None;
        leave(w);
    }
}

/// One window, as the window system lists it (front to back).
#[derive(Debug, Clone, PartialEq)]
pub struct Win {
    pub id: u32,
    pub pid: i32,
    /// The app's name.
    pub owner: String,
    /// 0 for normal windows; menus, panels and the like are above.
    pub layer: i32,
    pub frame: Rect,
}

impl Win {
    pub fn contains(&self, (x, y): (f64, f64)) -> bool {
        let (wx, wy, w, h) = self.frame;
        x >= wx && y >= wy && x < wx + w && y < wy + h
    }

    /// A window with content, not a shadow, a tooltip or a helper strip.
    pub fn normal(&self) -> bool {
        self.layer == 0 && self.frame.2 >= 80.0 && self.frame.3 >= 60.0
    }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl Work {
    /// Start in one window of an app: its other windows there now are the
    /// user's, those that come later belong to the task.
    pub fn new(list: &[Win], pid: i32, name: &str, window: Option<u32>) -> Self {
        let window = window.or_else(|| list.iter().find(|w| w.pid == pid && w.normal()).map(|w| w.id));
        let others = list.iter().filter(|w| w.pid == pid && Some(w.id) != window).map(|w| w.id).collect();
        Self { pid, name: name.into(), id: window, others, theirs: None }
    }

    /// The same, where the window was open before the task.
    pub fn in_theirs(self) -> Self {
        Self { theirs: self.id, ..self }
    }

    /// A window that came since the ones in `seen`, which are kept up to date.
    pub fn came(&self, list: &[Win], seen: &mut Vec<u32>) -> Option<u32> {
        let new = list.iter().find(|w| w.pid == self.pid && w.normal() && !self.others.contains(&w.id) && !seen.contains(&w.id))?;
        seen.push(new.id);
        Some(new.id)
    }

    fn mine<'a>(&'a self, list: &'a [Win]) -> impl Iterator<Item = &'a Win> {
        list.iter().filter(|w| w.pid == self.pid && !self.others.contains(&w.id))
    }

    /// The window worked in: the topmost of the task's. When that is a small
    /// one lying on a larger one (a dialog, a browser's list of suggestions),
    /// the larger one, so the small one is seen where it belongs.
    pub fn window<'a>(&'a self, list: &'a [Win]) -> Option<&'a Win> {
        let top = self.mine(list).find(|w| w.normal())?;
        let (x, y, w, h) = top.frame;
        let under = self.mine(list).find(|b| {
            b.normal() && b.frame.2 * b.frame.3 > 1.5 * w * h && b.contains((x + w / 2.0, y + h / 2.0))
        });
        Some(under.unwrap_or(top))
    }

    /// Whether the app's keys go to a window of the task: its key window is
    /// the one at `key`.
    pub fn has_keys(&self, list: &[Win], key: Rect) -> bool {
        self.mine(list).any(|w| (w.frame.0 - key.0).abs() < 2.0 && (w.frame.1 - key.1).abs() < 2.0 && (w.frame.2 - key.2).abs() < 2.0)
    }

    /// What the model is shown: that window, with the dialogs, menus and
    /// lists the app has open above it.
    pub fn view(&self, list: &[Win]) -> Option<Rect> {
        let base = self.window(list)?;
        let (mut x0, mut y0, w, h) = base.frame;
        let (mut x1, mut y1) = (x0 + w, y0 + h);
        for w in self.mine(list).take_while(|w| w.id != base.id).filter(|w| w.frame.2 > 20.0 && w.frame.3 > 12.0) {
            (x0, y0) = (x0.min(w.frame.0), y0.min(w.frame.1));
            (x1, y1) = (x1.max(w.frame.0 + w.frame.2), y1.max(w.frame.1 + w.frame.3));
        }
        Some((x0, y0, x1 - x0, y1 - y0))
    }

    /// The task's own window at a point, whatever of the user's covers it.
    pub fn window_at<'a>(&'a self, list: &'a [Win], p: (f64, f64)) -> Option<&'a Win> {
        self.mine(list).find(|w| w.contains(p))
    }

    /// Whether the user, with `front` in front, is in another window of this
    /// very app: its keys go to that one, so the agent has to wait.
    pub fn user_is_in_it(&self, list: &[Win], front: Option<i32>) -> bool {
        front == Some(self.pid)
            && list.iter().find(|w| w.pid == self.pid && w.normal()).is_some_and(|top| self.others.contains(&top.id))
    }
}

/// The window a step on the whole screen is for: the topmost normal one at the
/// point, leaving out Open Skydive's own.
pub fn app_for(list: &[Win], ours: i32, at: (f64, f64)) -> Option<&Win> {
    list.iter().find(|w| w.pid != ours && w.normal() && w.contains(at))
}

/// A step would go to a window in which a script asks the user something:
/// under the pointer, or, for keys, in front. Such a window is a yes or no
/// that only the user gives (what an agent on another machine asks for, say).
pub fn asks_the_user(list: &[Win], ours: i32, at: Option<(f64, f64)>, front: Option<i32>) -> bool {
    let script = |w: &Win| w.owner == "osascript";
    match at {
        Some(p) => list.iter().filter(|w| w.pid != ours && w.contains(p)).find(|w| script(w) || w.normal()).is_some_and(script),
        None => front.is_some_and(|pid| list.iter().any(|w| w.pid == pid && script(w))),
    }
}

#[cfg(target_os = "macos")]
#[path = "behind/mac.rs"]
mod mac;
#[cfg(target_os = "macos")]
pub use mac::*;

#[cfg(target_os = "macos")]
#[path = "behind/check.rs"]
pub mod check;

/// Keeps the front with the user while a step is done behind their windows:
/// what the step brings to the front is sent back at once. Ends when dropped.
pub struct FrontKept(Arc<Mutex<Until>>);

#[derive(Clone, Copy)]
enum Until {
    Told,
    Time(Instant),
}

impl FrontKept {
    /// `opens`: the step opens something, so an app that comes to the front
    /// now is its doing. Otherwise only the app worked in is.
    pub fn start(opens: bool) -> Option<Self> {
        use crate::{apps, beside};
        let theirs = apps::users_front_pid()?;
        let (clicks, presses) = (beside::clicks(), beside::presses());
        let until = Arc::new(Mutex::new(Until::Told));
        let mine = Arc::downgrade(&until);
        std::thread::Builder::new()
            .name("keep-front".into())
            .spawn(move || {
                while let Some(until) = mine.upgrade() {
                    if matches!(*until.lock().unwrap_or_else(|e| e.into_inner()), Until::Time(t) if Instant::now() >= t) {
                        return;
                    }
                    drop(until);
                    // Where their click goes is up to them.
                    if beside::clicks() != clicks {
                        return;
                    }
                    if let Some(now) = apps::users_front_pid().filter(|now| *now != theirs) {
                        if !opens && work().map(|w| w.pid) != Some(now) && beside::presses() != presses {
                            return;
                        }
                        let t = Instant::now();
                        let back = apps::give_front(theirs);
                        while apps::users_front_pid() == Some(now) && t.elapsed() < Duration::from_millis(250) {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        log::info!("behind: a step took the front; given back: {back}, after {} ms", t.elapsed().as_millis());
                    }
                    std::thread::sleep(Duration::from_millis(8));
                }
            })
            .ok()?;
        Some(Self(until))
    }

    /// The step is done, but apps can be slow to come to the front.
    pub fn a_moment_longer(self) {
        const LATE: Duration = Duration::from_millis(1200);
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Until::Time(Instant::now() + LATE);
        let held = self.0.clone();
        std::thread::spawn(move || {
            std::thread::sleep(LATE);
            drop(held);
        });
    }
}

/// The key code and modifiers of a combo like "cmd+shift+t" or "enter".
pub fn key_of(combo: &str) -> Result<(u16, u64)> {
    const COMMAND: u64 = 0x10_0000;
    const SHIFT: u64 = 0x2_0000;
    const CONTROL: u64 = 0x4_0000;
    const OPTION: u64 = 0x8_0000;
    const FN: u64 = 0x80_0000;
    let parts = crate::control::combo_parts(combo);
    let Some((last, held)) = parts.split_last() else { bail!("empty key combo") };
    let mut flags = 0;
    for m in held {
        flags |= match m.as_str() {
            "cmd" | "command" | "meta" | "super" | "win" | "windows" => COMMAND,
            "ctrl" | "control" => CONTROL,
            "alt" | "option" | "opt" => OPTION,
            "shift" => SHIFT,
            other => bail!("{other:?} can't be held down; only cmd, ctrl, alt and shift can"),
        };
    }
    let code = match last.as_str() {
        "enter" | "return" | "kpenter" => 0x24,
        "tab" => 0x30,
        "space" | "spacebar" => 0x31,
        "backspace" => 0x33,
        "esc" | "escape" => 0x35,
        "delete" | "del" | "forwarddelete" => 0x75,
        "home" => 0x73,
        "end" => 0x77,
        "pageup" | "pgup" => 0x74,
        "pagedown" | "pgdn" => 0x79,
        "left" | "leftarrow" | "arrowleft" => 0x7B,
        "right" | "rightarrow" | "arrowright" => 0x7C,
        "down" | "downarrow" | "arrowdown" => 0x7D,
        "up" | "uparrow" | "arrowup" => 0x7E,
        "f1" => 0x7A,
        "f2" => 0x78,
        "f3" => 0x63,
        "f4" => 0x76,
        "f5" => 0x60,
        "f6" => 0x61,
        "f7" => 0x62,
        "f8" => 0x64,
        "f9" => 0x65,
        "f10" => 0x6D,
        "f11" => 0x67,
        "f12" => 0x6F,
        "plus" => 0x18,
        "minus" => 0x1B,
        other => {
            let mut chars = other.chars();
            let (Some(c), None) = (chars.next(), chars.next()) else { bail!("unknown key {other:?}") };
            let Some((code, shift)) = crate::control::ansi_keycode(c) else {
                bail!("cannot press {combo:?}: {c:?} is not on a US keyboard")
            };
            if shift {
                flags |= SHIFT;
            }
            code
        }
    };
    if last == "plus" {
        flags |= SHIFT;
    }
    // As a real keyboard sends them: some apps look at this.
    if matches!(code, 0x73..=0x75 | 0x77 | 0x79 | 0x7B..=0x7E) {
        flags |= FN;
    }
    Ok((code, flags))
}

/// macOS itself takes these, so an app never gets them.
pub fn system_shortcut(combo: &str) -> bool {
    let n = crate::guard::normalise_combo(combo);
    ["cmd+tab", "cmd+shift+tab", "cmd+space", "cmd+alt+space", "ctrl+up", "ctrl+down", "ctrl+left", "ctrl+right"]
        .iter()
        .any(|s| crate::guard::normalise_combo(s) == n)
}

/// Press a key combo in the task's window.
pub fn press(work: &Work, combo: &str) -> Result<()> {
    let (code, flags) = key_of(combo)?;
    focus(work)?;
    key(work.pid, code, flags)
}

/// Only macOS can send input to an app that isn't in front.
#[cfg(not(target_os = "macos"))]
mod elsewhere {
    use super::*;
    const NO: &str = "working behind the user's windows needs macOS";

    pub fn supported() -> bool {
        false
    }
    pub fn windows() -> Vec<Win> {
        Vec::new()
    }
    pub fn click(_: &Work, _: (f64, f64), _: bool, _: u32) -> Result<()> {
        bail!(NO)
    }
    pub fn away(_: &Work) -> bool {
        false
    }
    pub fn leave(_: &Work) {}
    pub fn focus(_: &Work) -> Result<()> {
        bail!(NO)
    }
    pub fn hover(_: &Work, _: (f64, f64)) -> Result<()> {
        bail!(NO)
    }
    pub fn drag(_: &Work, _: (f64, f64), _: (f64, f64)) -> Result<()> {
        bail!(NO)
    }
    pub fn scroll(_: &Work, _: (f64, f64), _: i32, _: i32) -> Result<()> {
        bail!(NO)
    }
    pub fn key(_: i32, _: u16, _: u64) -> Result<()> {
        bail!(NO)
    }
    pub fn text(_: i32, _: &str) -> Result<()> {
        bail!(NO)
    }
}
#[cfg(not(target_os = "macos"))]
pub use elsewhere::*;

#[cfg(test)]
mod tests {
    use super::*;

    fn win(id: u32, pid: i32, layer: i32, frame: Rect) -> Win {
        Win { id, pid, owner: String::new(), layer, frame }
    }

    #[test]
    fn a_click_finds_the_tasks_window_under_the_users() {
        let list = [win(1, 10, 0, (0.0, 0.0, 800.0, 600.0)), win(2, 20, 0, (100.0, 100.0, 300.0, 200.0)), win(3, 20, 0, (50.0, 50.0, 600.0, 500.0))];
        let work = Work::new(&list, 20, "Notes", Some(3));
        // Window 2 is the same app's, but the user's: never clicked.
        assert_eq!(work.window_at(&list, (150.0, 150.0)).map(|w| w.id), Some(3));
        assert_eq!(work.window_at(&list, (700.0, 20.0)), None);
        assert_eq!(work.view(&list), Some((50.0, 50.0, 600.0, 500.0)));
        assert_eq!(Work::new(&list, 20, "Notes", None).window(&list).map(|w| w.id), Some(2));
    }

    #[test]
    fn a_scripts_question_is_for_the_user() {
        let mut ask = win(7, 70, 8, (300.0, 200.0, 400.0, 200.0));
        ask.owner = "osascript".into();
        let list = [win(1, 5, 25, (0.0, 0.0, 1000.0, 800.0)), ask, win(2, 20, 0, (0.0, 0.0, 1000.0, 800.0))];
        // Open Skydive's own overlay (5) is no window to click.
        assert!(asks_the_user(&list, 5, Some((400.0, 300.0)), Some(20)));
        assert!(!asks_the_user(&list, 5, Some((100.0, 100.0)), Some(70)));
        assert!(asks_the_user(&list, 5, None, Some(70)));
        assert!(!asks_the_user(&list, 5, None, Some(20)));
        // Covered by a window: the click is for that one.
        let covered = [list[2].clone(), list[1].clone()];
        assert!(!asks_the_user(&covered, 5, Some((400.0, 300.0)), Some(20)));
    }

    #[test]
    fn a_new_window_or_dialog_belongs_to_the_task() {
        let before = [win(2, 20, 0, (100.0, 100.0, 300.0, 200.0)), win(3, 20, 0, (50.0, 50.0, 600.0, 500.0))];
        let work = Work::new(&before, 20, "Notes", Some(3));
        // A menu that sticks out below the window.
        let menu = [win(9, 20, 101, (60.0, 500.0, 200.0, 300.0)), before[0].clone(), before[1].clone()];
        assert_eq!(work.view(&menu), Some((50.0, 50.0, 600.0, 750.0)));
        // A new document is worked in from then on, without the old one.
        let new = [win(10, 20, 0, (900.0, 0.0, 400.0, 400.0)), before[0].clone(), before[1].clone()];
        assert_eq!(work.view(&new), Some((900.0, 0.0, 400.0, 400.0)));
    }

    #[test]
    fn a_window_that_comes_later_is_told_once() {
        let mut list = vec![win(3, 20, 0, (50.0, 50.0, 700.0, 500.0)), win(4, 20, 0, (0.0, 0.0, 700.0, 500.0))];
        let mut work = Work::new(&list, 20, "Google Chrome", Some(3));
        let mut seen = vec![3];
        assert_eq!(work.came(&list, &mut seen), None);
        list.insert(0, win(9, 20, 0, (90.0, 90.0, 700.0, 500.0)));
        list.insert(0, win(10, 20, 101, (90.0, 90.0, 100.0, 100.0)));
        assert_eq!(work.came(&list, &mut seen), Some(9));
        assert_eq!(work.came(&list, &mut seen), None);
        // Not the user's: the task goes on in it. The user's: it never does.
        assert_eq!(work.window(&list).map(|w| w.id), Some(9));
        work.others.push(9);
        assert_eq!(work.window(&list).map(|w| w.id), Some(3));
        list.retain(|w| w.id != 3);
        assert_eq!(work.window(&list), None, "its own window is closed: none of the user's takes its place");
    }

    #[test]
    fn a_small_window_is_shown_on_the_one_it_lies_on() {
        // Chrome's suggestions under its address bar are a window of their own.
        let list = [win(8, 20, 0, (150.0, 75.0, 540.0, 180.0)), win(3, 20, 0, (50.0, 50.0, 700.0, 500.0))];
        let work = Work::new(&list, 20, "Google Chrome", Some(3));
        assert_eq!(work.window(&list).map(|w| w.id), Some(3), "it was there before, so it is left alone");
        let work = Work { others: vec![], ..work };
        assert_eq!(work.window(&list).map(|w| w.id), Some(3));
        assert_eq!(work.view(&list), Some((50.0, 50.0, 700.0, 500.0)));
        assert_eq!(work.window_at(&list, (200.0, 100.0)).map(|w| w.id), Some(8));
        assert!(work.has_keys(&list, (50.0, 50.0, 700.0, 500.0)) && !work.has_keys(&list, (0.0, 0.0, 700.0, 500.0)));
    }

    #[test]
    fn it_waits_only_when_the_user_is_in_another_window_of_the_same_app() {
        let list = [win(2, 20, 0, (100.0, 100.0, 300.0, 200.0)), win(3, 20, 0, (50.0, 50.0, 600.0, 500.0))];
        let work = Work::new(&list, 20, "Notes", Some(3));
        assert!(work.user_is_in_it(&list, Some(20)));
        assert!(!work.user_is_in_it(&list, Some(10)), "the user is in another app");
        assert!(!Work::new(&list, 20, "Notes", Some(2)).user_is_in_it(&list, Some(20)), "watching the agent's own window");
    }

    #[test]
    fn combos_become_key_codes() {
        assert_eq!(key_of("cmd+shift+t").unwrap(), (0x11, 0x12_0000));
        assert_eq!(key_of("enter").unwrap(), (0x24, 0));
        assert_eq!(key_of("+").unwrap(), (0x18, 0x2_0000));
        assert_eq!(key_of("cmd+-").unwrap(), (0x1B, 0x10_0000));
        assert_eq!(key_of("down").unwrap(), (0x7D, 0x80_0000));
        assert!(key_of("enter+a").is_err());
        assert!(key_of("cmd+\u{e9}").is_err());
        assert!(system_shortcut("Command+Tab") && !system_shortcut("cmd+t"));
    }

    #[test]
    fn the_first_step_picks_the_app_under_it() {
        let list = [win(1, 7, 25, (0.0, 0.0, 2000.0, 30.0)), win(2, 5, 0, (0.0, 0.0, 900.0, 700.0)), win(3, 20, 0, (0.0, 0.0, 1500.0, 900.0))];
        assert_eq!(app_for(&list, 5, (100.0, 100.0)).map(|w| w.id), Some(3));
        assert_eq!(app_for(&list, 5, (1900.0, 10.0)), None, "the menu bar is no app's window");
    }
}
