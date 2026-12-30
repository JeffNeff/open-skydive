//! Working in one window behind the user's (see `crate::behind`): choosing
//! the window, opening apps and pages without taking the front, and going to
//! the front after all when an app doesn't react there.

use super::*;
use crate::behind::{self, Win, Work};

/// How long an app gets to show a window.
const WINDOW_COMES: Duration = Duration::from_secs(8);
/// This many steps in a row without anything changing: the app doesn't react
/// while it is behind.
const NO_REACTION: u32 = 3;

pub(super) const IN_FRONT_NOW: &str = "Note: that app did not react while it was behind the user's windows, so from now on you \
    work in front, with the whole screen in the picture. Look where things are now before you go on.";

/// The rules for the model when this way of working is on.
pub(super) const RULES: &str = "\n\nWORKING BESIDE THE USER: the user goes on using this computer while you work. \
The picture shows the whole screen until you open an app or act in one. From then on it shows only the window you \
work in, even when the user's windows cover it, and your clicks, keys and scrolling go to that window alone. The \
menu bar is not in that picture: choose its commands with menu. Shortcuts of the system (cmd+tab, cmd+space) are \
not available: use open_app to go to another app and whole_screen to see everything again. After open_app or \
open_url wait for the next picture before you click.";

impl Agent {
    /// Whether this task is done in windows behind the user's.
    pub(super) fn behind(&self) -> bool {
        self.shared.behind_windows() && !self.front_only
    }

    fn enter(&mut self, work: Work, window: u32) {
        log::info!("behind: working in {} (window {window}, {} of the app's own left alone)", work.name, work.others.len());
        self.had.retain(|(w, _)| w.pid != work.pid);
        self.had.push((work.clone(), window));
        self.closed = Some(work.name.clone());
        behind::set_work(Some(work));
        self.unmoved = 0;
    }

    /// Whether this step would answer a question a script asks the user.
    fn meant_for_the_user(&self, action: &Action) -> bool {
        let at = match action {
            Action::Click { at, .. } => *at,
            Action::Drag { x1, y1, .. } => Some((*x1, *y1)),
            Action::Type { .. } | Action::Key { .. } => None,
            _ => return false,
        };
        // Steps for the window worked in reach that window only.
        if behind::work().is_some() {
            return false;
        }
        let at = at.map(|(x, y)| self.to_screen(x, y)).map(|(x, y)| (x as f64, y as f64));
        behind::asks_the_user(&behind::windows(), std::process::id() as i32, at, crate::apps::users_front_pid())
    }

    /// Before a step that clicks or types: the window it is for. The first
    /// one on the whole screen picks it. A sentence when it can't be done.
    pub(super) fn choose_window(&mut self, action: &Action) -> Option<String> {
        if self.meant_for_the_user(action) {
            return Some(
                "not done: that window is a question to the user, and only they answer it, with their own mouse or \
                 keyboard. Tell them it is waiting, or go on with something else."
                    .into(),
            );
        }
        if !self.behind() {
            return None;
        }
        let at = match action {
            Action::Click { at, .. } | Action::Move { at, .. } => *at,
            Action::Drag { x1, y1, .. } => Some((*x1, *y1)),
            Action::Scroll { x, y, .. } => Some((*x, *y)),
            Action::Type { .. } | Action::Key { .. } | Action::Menu { .. } => None,
            _ => return None,
        };
        if at.is_some() && self.view_changed {
            return Some(
                "not done: the step before opened something, so these coordinates are from an old picture. Look at the \
                 newest frame first."
                    .into(),
            );
        }
        if behind::work().is_some() {
            return None;
        }
        // Keys go nowhere by themselves: they would land in whatever window of
        // the user's is on top.
        let Some((x, y)) = at.map(|(x, y)| self.to_screen(x, y)).map(|(x, y)| (x as f64, y as f64)) else {
            return Some(format!(
                "not done: you are not working in any window now{}. Open the app with open_app, or click into the \
                 window you mean first. The windows and tabs on the screen are the user's own: close none of them \
                 unless the user asked for exactly that one.",
                if self.closed.is_some() { ", because the one you worked in is closed" } else { "" }
            ));
        };
        // The menu bar and the Dock belong to no window: those clicks need the front.
        if ax::element_at(x, y).is_some_and(|e| e.role.starts_with("AXDock") || e.role.starts_with("AXMenu"))
        {
            return None;
        }
        let list = behind::windows();
        let win = behind::app_for(&list, std::process::id() as i32, (x, y))?;
        let (work, id) = (Work::new(&list, win.pid, &win.owner, Some(win.id)).in_theirs(), win.id);
        self.enter(work, id);
        None
    }

    /// The user may be in another window of the very app worked in, and an
    /// app has one keyboard focus: wait until they leave it or pause.
    pub(super) fn wait_for_app(&mut self, work: &Work) -> Result<Option<String>> {
        use crate::beside::{idle, presses, PAUSED};
        if behind::away(work) {
            log::info!("behind: the window of {} is on another desktop; waiting", work.name);
            self.shared.set_status(Status::Acting(format!("Waiting: {} is on another desktop", work.name)));
            while self.rx.is_empty() && behind::away(work) {
                if self.shared.stop_requested() {
                    return Err(Interrupted.into());
                }
                std::thread::sleep(Duration::from_millis(250));
            }
            self.last_input_at = Some(Instant::now());
            self.shared.set_status(Status::Thinking);
            return Ok(Some("another desktop".into()));
        }
        let in_it = || work.user_is_in_it(&behind::windows(), crate::apps::users_front_pid()) && idle() < PAUSED;
        if !in_it() {
            return Ok(None);
        }
        log::info!("behind: the user is in another window of {}; waiting", work.name);
        self.shared.set_status(Status::Acting(format!("Waiting while you use {}", work.name)));
        while self.rx.is_empty() && in_it() {
            if self.shared.stop_requested() {
                return Err(Interrupted.into());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        self.presses = Some(presses());
        self.last_input_at = Some(Instant::now());
        self.shared.set_status(Status::Thinking);
        Ok(Some(work.name.clone()))
    }

    /// Type into the task's window. A sentence when it was cut short.
    pub(super) fn type_behind(&mut self, work: &Work, text: &str) -> Result<Option<String>> {
        const FEW: usize = 24;
        /// Longer texts go in at once where the field takes that.
        const LONG: usize = 200;
        if ax::in_file_dialog() {
            let done = ax::insert(text);
            return Ok((!done).then(|| "not typed: click the name field of this dialog first.".into()));
        }
        behind::focus(work)?;
        let chars: Vec<char> = text.chars().collect();
        if chars.len() > LONG && ax::insert(text) {
            return Ok(None);
        }
        for (i, few) in chars.chunks(FEW).enumerate() {
            if self.shared.stop_requested() {
                return Err(Interrupted.into());
            }
            if work.user_is_in_it(&behind::windows(), crate::apps::users_front_pid()) {
                log::info!("behind: stopped typing: the user went to another window of {}", work.name);
                return Ok(Some(format!(
                    "stopped: the user went to another window of {} while this was typing, so only the first {} of {} \
                     characters were typed. Look at the newest frame and type only what is missing.",
                    work.name,
                    i * FEW,
                    chars.len()
                )));
            }
            behind::text(work.pid, &few.iter().collect::<String>())?;
        }
        Ok(None)
    }

    /// The user keeps the front while a step is done behind their windows.
    pub(super) fn keep_front(&mut self, action: &Action) {
        let opens = matches!(action, Action::OpenApp { .. } | Action::OpenUrl { .. } | Action::ComposeEmail { .. } | Action::BlenderScript { .. });
        self.kept = (self.behind() && action.is_input()).then(|| behind::FrontKept::start(opens)).flatten();
    }

    /// Before a step that is known to take the front for a moment: wait for a
    /// gap in the user's typing, so no key of theirs goes astray.
    fn wait_for_gap(&self) {
        const GAP: Duration = Duration::from_millis(900);
        let until = Instant::now() + Duration::from_secs(10);
        while crate::beside::idle() < GAP && Instant::now() < until && !self.shared.stop_requested() {
            std::thread::sleep(Duration::from_millis(40));
        }
    }

    /// Keys that need another way, or don't go, while the app is behind.
    /// None: press it.
    pub(super) fn other_way(&mut self, work: &Work, combo: &str) -> Option<String> {
        let n = guard::normalise_combo(combo);
        if ax::in_file_dialog() {
            return Some(match n.as_str() {
                "return" | "enter" => dialog_answer(ax::answer_file_dialog(true)),
                "esc" | "escape" => dialog_answer(ax::answer_file_dialog(false)),
                "cmd+a" if ax::select_all() => "ok".into(),
                "backspace" | "delete" if ax::selected_text().is_some() && ax::insert("") => "ok".into(),
                _ => format!(
                    "not done: this file dialog takes no {combo} while it is behind the user's windows. Type the name \
                     with type_text (cmd+a first to replace it), click its buttons, or press enter or esc."
                ),
            });
        }
        if n == "cmd+a" && self.holds_their_text(work) {
            return Some(
                "not done: this window was open before you started and holds text of the user's, which typing now \
                 would replace. For something new press cmd+n first. If the user asked you to change this very text, \
                 press cmd+a again."
                    .into(),
            );
        }
        if matches!(n.as_str(), "cmd+w" | "cmd+shift+w") && self.is_theirs(work) && self.warned_close.replace(work.pid) != Some(work.pid) {
            return Some(
                "not done: this window is the user's, not one you opened, and this would close what they have in it. \
                 Press it again only if the user asked to close exactly this."
                    .into(),
            );
        }
        let browser = crate::page::chromium(&work.name);
        match n.as_str() {
            // The shortcut would bring the browser to the front, the button doesn't.
            "cmd+t" if browser && self.browser_button("New Tab") => Some("ok".into()),
            "cmd+n" | "cmd+shift+n" if browser => Some("not done: open a tab with cmd+t or open_url instead.".into()),
            "cmd+m" | "cmd+h" => Some("not done: that would hide the window you work in.".into()),
            _ => None,
        }
    }

    /// Whether the window worked in was open before the task.
    fn is_theirs(&self, work: &Work) -> bool {
        work.theirs.is_some() && work.window(&behind::windows()).map(|w| w.id) == work.theirs
    }

    /// The first time everything in a text of the user's would be selected.
    fn holds_their_text(&mut self, work: &Work) -> bool {
        let now = work.window(&behind::windows()).map(|w| w.id);
        if work.theirs.is_none() || now != work.theirs || self.warned == now {
            return false;
        }
        let holds = ax::focused().is_some_and(|(e, _, _)| e.role == "AXTextArea") && ax::field_text().is_some_and(|t| !t.trim().is_empty());
        if holds {
            log::info!("behind: not selecting all of the user's text in {}", work.name);
            self.warned = now;
        }
        holds
    }

    fn in_window(&self, name: &str) -> Vec<ax::Element> {
        let Some(view) = behind::work().and_then(|w| w.view(&behind::windows())) else { return Vec::new() };
        ax::labelled_near(middle_of(view), 0.0, name).into_iter().filter(|e| ax::on_display(e, view)).collect()
    }

    /// Press a button of the browser itself, by its name. The search by name
    /// doesn't reach the row of tabs, so that row is looked through as well.
    fn browser_button(&self, name: &str) -> bool {
        let is_it = |e: &ax::Element| e.role == "AXButton" && e.label.eq_ignore_ascii_case(name);
        let found = self.in_window(name).into_iter().find(is_it).or_else(|| {
            let (x, y, w, _) = behind::work()?.window(&behind::windows())?.frame;
            (0..(w / 12.0) as i32).rev().filter_map(|i| ax::element_at(x + i as f64 * 12.0, y + 20.0)).find(is_it)
        });
        found.is_some_and(|e| ax::press(&e).is_ok())
    }

    /// Wait for a window that wasn't there `before`, of `app` when named.
    fn new_window(&self, app: Option<i32>, before: &[Win], max: Duration) -> Option<Win> {
        let until = Instant::now() + max;
        let ours = std::process::id() as i32;
        loop {
            let new = behind::windows().into_iter().find(|w| {
                w.pid != ours && w.normal() && app.is_none_or(|p| w.pid == p) && !before.iter().any(|b| b.id == w.id)
            });
            if new.is_some() || Instant::now() >= until || self.shared.stop_requested() {
                return new;
            }
            std::thread::sleep(Duration::from_millis(80));
        }
    }

    /// Work in `name`, which was just opened behind the user's windows. False
    /// when it shows no window.
    pub(super) fn enter_app(&mut self, name: &str, before: &[Win]) -> bool {
        let until = Instant::now() + WINDOW_COMES;
        let mut found = None;
        while found.is_none() && Instant::now() < until && !self.shared.stop_requested() {
            if let Some((pid, n)) = crate::apps::running_named(name) {
                let list = behind::windows();
                // Back to the window it had in that app, when it's still there.
                let had = self.had.iter().find(|(w, id)| w.pid == pid && list.iter().any(|l| l.id == *id)).cloned();
                found = had.or_else(|| {
                    let new = list.iter().find(|w| w.pid == pid && w.normal() && !before.iter().any(|b| b.id == w.id));
                    if let Some(win) = new {
                        return Some((Work::new(&list, pid, &n, Some(win.id)), win.id));
                    }
                    let win = list.iter().find(|w| w.pid == pid && w.normal())?;
                    Some((Work::new(&list, pid, &n, Some(win.id)).in_theirs(), win.id))
                });
            }
            if found.is_none() {
                std::thread::sleep(Duration::from_millis(80));
            }
        }
        let Some((work, id)) = found else { return false };
        self.enter(work, id);
        self.view_changed = true;
        true
    }

    /// Open an app that is a browser with windows of the user's: in a window
    /// of its own, so their tabs stay as they are. With a page or without.
    fn browser_window(&mut self, browser: &str, url: Option<&str>) -> Result<bool> {
        let before = behind::windows();
        let running = crate::apps::running_named(browser).map(|(pid, _)| pid);
        let mut args = vec!["-g"];
        if crate::page::chromium(browser) {
            args.extend(["-n", "-a", browser, "--args", "--new-window"]);
            args.extend(url);
        } else {
            args.extend(["-a", browser]);
            args.extend(url);
        }
        self.wait_for_gap();
        let st = std::process::Command::new("open").args(&args).status()?;
        if !st.success() {
            anyhow::bail!("no browser named {browser:?}");
        }
        if let Some(pid) = running
            && let Some(win) = self.new_window(Some(pid), &before, Duration::from_secs(4))
        {
            std::thread::sleep(Duration::from_millis(150));
                self.enter(Work::new(&behind::windows(), pid, browser, Some(win.id)), win.id);
            self.view_changed = true;
            return Ok(true);
        }
        Ok(self.enter_app(browser, &before))
    }

    /// Open an app behind the user's windows and work in it. None when it
    /// shows no window there.
    pub(super) fn open_app_behind(&mut self, name: &str) -> Result<Option<String>> {
        let known = crate::apps::running_named(name);
        let had = known.as_ref().is_some_and(|(pid, _)| self.had.iter().any(|(w, _)| w.pid == *pid));
        let opened = if crate::apps::is_browser(name) && known.is_some() && !had {
            let real = known.map(|(_, n)| n).unwrap_or_else(|| name.to_string());
            self.browser_window(&real, None)?
        } else {
            let before = behind::windows();
            open_app_quietly(name)?;
            self.enter_app(name, &before)
        };
        Ok(opened.then(|| {
            let app = behind::work().map(|w| w.name).unwrap_or_else(|| name.to_string());
            let theirs = behind::work().is_some_and(|w| w.theirs.is_some());
            let old = if theirs { " This window was open already and may hold the user's own work: for something new press cmd+n first." } else { "" };
            format!("ok; {app} is open behind the user's windows. The next picture shows only its window.{old}")
        }))
    }

    /// Open a page behind the user's windows: in a new tab of the window it
    /// already works in, else in a new window. None when none came.
    pub(super) fn open_page_behind(&mut self, url: &str, browser: &str) -> Result<Option<String>> {
        if let Some(work) = behind::work().filter(|w| crate::apps::same_app(&w.name, browser))
            && crate::page::chromium(browser)
        {
            let tab = self.browser_button("New Tab");
            std::thread::sleep(Duration::from_millis(350));
            behind::press(&work, "cmd+l")?;
            std::thread::sleep(Duration::from_millis(150));
            behind::text(work.pid, url)?;
            // The address bar may have added the rest of a longer address.
            behind::press(&work, "delete")?;
            behind::press(&work, "enter")?;
            self.view_changed = true;
            let place = if tab { "a new tab" } else { "the tab" };
            return Ok(Some(format!("ok; opened in {place} of your {} window", work.name)));
        }
        Ok(self.browser_window(browser, Some(url))?.then(|| {
            format!("ok; opened in a new {browser} window behind the user's. The next picture shows only that window.")
        }))
    }

    /// An app that shows no window behind goes on in front, once the user
    /// pauses. What to tell the model.
    pub(super) fn open_in_front_later(&mut self, name: &str) -> Option<String> {
        let (pid, name) = crate::apps::running_named(name)?;
        log::info!("behind: {name} showed no window here; it goes to the front");
        behind::set_work(None);
        self.kept = None;
        self.front_only = true;
        self.view_changed = true;
        if crate::apps::users_front_pid() == Some(std::process::id() as i32) {
            return None;
        }
        self.work_app = Some((pid, name.clone()));
        self.opens = false;
        self.presses = Some(crate::beside::presses());
        Some(format!("ok; {name} is starting and comes to the front as soon as the user pauses. Look at the next picture."))
    }

    /// After something else opened a window (a mail draft): work in it.
    pub(super) fn enter_new_window(&mut self, before: &[Win]) -> bool {
        let Some(win) = self.new_window(None, before, WINDOW_COMES) else { return false };
        self.enter(Work::new(&behind::windows(), win.pid, &win.owner, Some(win.id)), win.id);
        self.view_changed = true;
        true
    }

    /// Do the rest of the task in front: this app needs it. The user's turn
    /// comes first (`make_way`).
    pub(super) fn go_in_front(&mut self, why: &str) {
        let Some(work) = behind::work() else { return };
        log::info!("behind: {} goes to the front: {why}", work.name);
        self.front_only = true;
        self.kept = None;
        self.closed = None;
        behind::set_work(None);
        self.work_app = Some((work.pid, work.name));
        self.opens = false;
        self.presses.get_or_insert_with(crate::beside::presses);
    }

    /// Once the screen had time to react to the last step: whether the app
    /// seems not to react at all while it is behind.
    pub(super) fn never_reacts(&mut self) -> bool {
        if behind::work().is_none() || !std::mem::take(&mut self.acted) {
            return false;
        }
        let same = match (self.before_input.as_ref(), self.feed.latest()) {
            (Some(b), Some(now)) => b.window_of.is_some() && b.window_of == now.window_of && !now.looks_different(b),
            _ => false,
        };
        self.unmoved = if same { self.unmoved + 1 } else { 0 };
        self.unmoved >= NO_REACTION
    }

    /// What the frames of this turn show, for the model.
    pub(super) fn picture_line(&self, frames: &[crate::capture::Frame]) -> String {
        let n = frames.len();
        match (frames.last().and_then(|f| f.window_of), behind::work()) {
            (Some(_), Some(w)) => format!(
                "Live picture of the {} window you work in, and nothing else of the screen, {n} frame(s), oldest first:",
                w.name
            ),
            _ => {
                if let Some(name) = self.closed.as_ref().filter(|_| self.behind()) {
                    return format!(
                        "The {name} window you worked in is closed now. If your last step was to close it or its tab, that \
                         worked: don't close anything else. What you see from here on is the user's own screen; its \
                         windows and tabs are theirs. Live screen feed, {n} frame(s), oldest first:"
                    );
                }
                let back = self.had.last().filter(|_| self.behind()).map(|(w, _)| {
                    format!("You last worked in {}; open_app \"{}\" goes back to that window.\n", w.name, w.name)
                });
                format!("{}Live screen feed, {n} frame(s), oldest first:", back.unwrap_or_default())
            }
        }
    }

    /// Show the drawn pointer at a click, but not on top of a window of the
    /// user's that covers the one worked in.
    pub(super) fn point_at(&self, x: i32, y: i32) {
        let Some(work) = behind::work() else { return };
        let p = (x as f64, y as f64);
        let list = behind::windows();
        let seen = behind::app_for(&list, std::process::id() as i32, p).is_some_and(|w| w.pid == work.pid);
        self.shared.agent_cursor_visible.store(seen, Ordering::SeqCst);
        if seen {
            self.shared.set_agent_pos(x, y);
        }
    }
}

fn dialog_answer(pressed: Result<String, String>) -> String {
    match pressed {
        Ok(name) => format!("ok; pressed {name}"),
        Err(why) => format!("not done: {why}. Click the button in the dialog instead."),
    }
}
