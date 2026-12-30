use super::actionable;
use super::tree::Tree;
use std::ffi::{CStr, CString, c_char, c_void};
use std::time::Duration;

type CFTypeRef = *const c_void;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct CGPoint {
    x: f64,
    y: f64,
}
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct CGSize {
    w: f64,
    h: f64,
}

const UTF8: u32 = 0x0800_0100;
const AX_POINT: u32 = 1;
const AX_SIZE: u32 = 2;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXUIElementCreateSystemWide() -> CFTypeRef;
    fn AXUIElementCreateApplication(pid: i32) -> CFTypeRef;
    fn AXUIElementCopyElementAtPosition(e: CFTypeRef, x: f32, y: f32, out: *mut CFTypeRef) -> i32;
    fn AXUIElementCopyAttributeValue(e: CFTypeRef, attr: CFTypeRef, out: *mut CFTypeRef) -> i32;
    fn AXUIElementSetAttributeValue(e: CFTypeRef, attr: CFTypeRef, v: CFTypeRef) -> i32;
    fn AXUIElementIsAttributeSettable(e: CFTypeRef, attr: CFTypeRef, out: *mut bool) -> i32;
    fn AXUIElementGetPid(e: CFTypeRef, pid: *mut i32) -> i32;
    fn AXUIElementSetMessagingTimeout(e: CFTypeRef, secs: f32) -> i32;
    fn AXUIElementPerformAction(e: CFTypeRef, action: CFTypeRef) -> i32;
    fn AXUIElementCopyActionNames(e: CFTypeRef, out: *mut CFTypeRef) -> i32;
    fn AXValueGetValue(v: CFTypeRef, kind: u32, out: *mut c_void) -> bool;
    fn AXValueCreate(kind: u32, value: *const c_void) -> CFTypeRef;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFBooleanTrue: CFTypeRef;
    fn CFRelease(r: CFTypeRef);
    fn CFRetain(r: CFTypeRef) -> CFTypeRef;
    fn CFGetTypeID(r: CFTypeRef) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFArrayGetTypeID() -> usize;
    fn CFStringGetLength(s: CFTypeRef) -> isize;
    fn CFStringCreateWithCString(alloc: CFTypeRef, s: *const c_char, enc: u32) -> CFTypeRef;
    fn CFStringGetCString(s: CFTypeRef, buf: *mut c_char, len: isize, enc: u32) -> bool;
    fn CFArrayGetCount(a: CFTypeRef) -> isize;
    fn CFArrayGetValueAtIndex(a: CFTypeRef, i: isize) -> CFTypeRef;
}

/// An owned Core Foundation reference, released on drop.
pub struct Owned(CFTypeRef);
impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) }
        }
    }
}

fn retained(r: CFTypeRef) -> Owned {
    Owned(unsafe { CFRetain(r) })
}

fn cfstr(s: &str) -> Owned {
    let c = CString::new(s).unwrap_or_default();
    Owned(unsafe { CFStringCreateWithCString(std::ptr::null(), c.as_ptr(), UTF8) })
}

fn string_of(r: CFTypeRef) -> Option<String> {
    if r.is_null() || unsafe { CFGetTypeID(r) != CFStringGetTypeID() } {
        return None;
    }
    let mut buf = vec![0 as c_char; 2048];
    if !unsafe { CFStringGetCString(r, buf.as_mut_ptr(), buf.len() as isize, UTF8) } {
        return None;
    }
    Some(unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy().into_owned())
}

fn attr(e: CFTypeRef, name: &str) -> Option<Owned> {
    let key = cfstr(name);
    let mut out: CFTypeRef = std::ptr::null();
    let err = unsafe { AXUIElementCopyAttributeValue(e, key.0, &mut out) };
    (err == 0 && !out.is_null()).then_some(Owned(out))
}

fn attr_string(e: CFTypeRef, name: &str) -> Option<String> {
    attr(e, name)
        .and_then(|v| string_of(v.0))
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|s| !s.is_empty())
}

fn children(e: CFTypeRef) -> Vec<Owned> {
    let Some(kids) = attr(e, "AXChildren") else { return Vec::new() };
    if unsafe { CFGetTypeID(kids.0) != CFArrayGetTypeID() } {
        return Vec::new();
    }
    let n = unsafe { CFArrayGetCount(kids.0) }.min(500);
    (0..n)
        .map(|i| unsafe { CFArrayGetValueAtIndex(kids.0, i) })
        .filter(|k| !k.is_null())
        .map(retained)
        .collect()
}

fn frame(e: CFTypeRef) -> Option<(f64, f64, f64, f64)> {
    let pos = attr(e, "AXPosition")?;
    let size = attr(e, "AXSize")?;
    let mut p = CGPoint::default();
    let mut s = CGSize::default();
    let ok = unsafe {
        AXValueGetValue(pos.0, AX_POINT, &mut p as *mut CGPoint as *mut c_void)
            && AXValueGetValue(size.0, AX_SIZE, &mut s as *mut CGSize as *mut c_void)
    };
    ok.then_some((p.x, p.y, s.w, s.h))
}

fn label(e: CFTypeRef, role: &str) -> String {
    // A field's value is what was typed, not its name.
    let value = if matches!(role, "AXTextField" | "AXTextArea" | "AXComboBox" | "AXSearchField") {
        "AXPlaceholderValue"
    } else {
        "AXValue"
    };
    for n in ["AXTitle", "AXDescription", value, "AXHelp"] {
        if let Some(s) = attr_string(e, n) {
            return crate::tools::ellipsize(&s, 80);
        }
    }
    // A web button often names itself only through its text inside.
    if actionable(role) {
        for k in children(e).iter().take(4) {
            for a in ["AXValue", "AXTitle", "AXDescription"] {
                if let Some(s) = attr_string(k.0, a) {
                    return crate::tools::ellipsize(&s, 80);
                }
            }
        }
    }
    String::new()
}

/// Chromium browsers (Chrome, Brave, Arc, Comet, Edge) build the tree
/// of a web page only when an assistive app asks for it. Returns
/// whether this is the first time we asked this app.
fn wake(pid: i32) -> bool {
    use std::collections::HashSet;
    use std::sync::Mutex;
    static WOKEN: Mutex<Option<HashSet<i32>>> = Mutex::new(None);
    let mut w = WOKEN.lock().unwrap_or_else(|e| e.into_inner());
    if !w.get_or_insert_with(HashSet::new).insert(pid) {
        return false;
    }
    let app = Owned(unsafe { AXUIElementCreateApplication(pid) });
    let key = cfstr("AXManualAccessibility");
    unsafe { AXUIElementSetAttributeValue(app.0, key.0, kCFBooleanTrue) };
    // Chrome of today builds it only for this one. Not asked of others: some
    // then draw their windows differently.
    if crate::behind::work().is_some_and(|w| w.pid == pid && crate::apps::is_browser(&w.name)) {
        let key = cfstr("AXEnhancedUserInterface");
        unsafe { AXUIElementSetAttributeValue(app.0, key.0, kCFBooleanTrue) };
    }
    true
}

pub fn trusted() -> bool {
    unsafe { AXIsProcessTrusted() }
}

fn app(pid: i32) -> Owned {
    let app = Owned(unsafe { AXUIElementCreateApplication(pid) });
    unsafe { AXUIElementSetMessagingTimeout(app.0, 1.0) };
    app
}

/// The window of an app with this frame: the only thing the window list and
/// the Accessibility tree have in common.
fn window_like(pid: i32, at: (f64, f64, f64, f64)) -> Option<Owned> {
    let near = |a: f64, b: f64| (a - b).abs() < 2.0;
    children(app(pid).0).into_iter().find(|w| {
        frame(w.0).is_some_and(|f| near(f.0, at.0) && near(f.1, at.1) && near(f.2, at.2) && near(f.3, at.3))
    })
}

/// The window of an app its keys go to.
pub fn key_window(pid: i32) -> Option<(f64, f64, f64, f64)> {
    attr(app(pid).0, "AXFocusedWindow").and_then(|w| frame(w.0))
}

/// Whether the window of an app with this frame is one that gets the keys
/// when clicked, but doesn't have them now.
pub fn takes_keys(pid: i32, at: (f64, f64, f64, f64)) -> bool {
    if key_window(pid).is_none_or(|k| (k.0 - at.0).abs() < 2.0 && (k.1 - at.1).abs() < 2.0 && (k.2 - at.2).abs() < 2.0) {
        return false;
    }
    window_like(pid, at)
        .and_then(|w| attr_string(w.0, "AXSubrole"))
        .is_some_and(|s| matches!(s.as_str(), "AXStandardWindow" | "AXDialog"))
}

/// Bring an app to the front. Asked this way it comes at once; asked through
/// `NSRunningApplication` it took up to a second.
pub fn bring_front(pid: i32) -> bool {
    set(app(pid).0, "AXFrontmost", unsafe { kCFBooleanTrue })
}

/// Whether an app thinks it is the one in front.
pub fn thinks_in_front(pid: i32) -> Option<bool> {
    attr(app(pid).0, "AXFrontmost").map(|v| unsafe { v.0 == kCFBooleanTrue })
}

/// The open or save dialog the app shows. It is drawn by another process, so
/// keys and clicks sent to the app don't reach it while it is behind.
struct FileDialog(Owned);

fn file_dialog() -> Option<FileDialog> {
    let app = front_app(None)?;
    let is_one = |e: &Owned| attr_string(e.0, "AXIdentifier").is_some_and(|i| i == "save-panel" || i == "open-panel");
    let mut at = attr(app.0, "AXFocusedUIElement");
    for _ in 0..24 {
        let Some(e) = at else { break };
        if is_one(&e) {
            return Some(FileDialog(e));
        }
        at = attr(e.0, "AXParent");
    }
    let w = front_window()?;
    if is_one(&w) {
        return Some(FileDialog(w));
    }
    children(w.0).into_iter().find(is_one).map(FileDialog)
}

/// Put the text cursor in the file dialog's field at a point. A click there
/// doesn't arrive.
pub fn focus_dialog_field(p: (f64, f64)) -> bool {
    fn find(e: &Owned, p: (f64, f64), deep: usize) -> Option<Owned> {
        for c in children(e.0) {
            let Some((x, y, w, h)) = frame(c.0) else { continue };
            if p.0 < x || p.1 < y || p.0 >= x + w || p.1 >= y + h {
                continue;
            }
            if attr_string(c.0, "AXRole").is_some_and(|r| super::takes_text(&r)) {
                return Some(c);
            }
            if deep > 0
                && let Some(f) = find(&c, p, deep - 1)
            {
                return Some(f);
            }
        }
        None
    }
    file_dialog().and_then(|d| find(&d.0, p, 8)).is_some_and(|f| set(f.0, "AXFocused", unsafe { kCFBooleanTrue }))
}

pub fn in_file_dialog() -> bool {
    file_dialog().is_some()
}

/// Press the button Return (or Esc) stands for in the open file dialog.
/// Its name, or what is wrong.
pub fn answer_file_dialog(yes: bool) -> Result<String, String> {
    let d = file_dialog().ok_or("there is no file dialog")?;
    let b = attr(d.0 .0, if yes { "AXDefaultButton" } else { "AXCancelButton" }).or_else(|| find_button(&d.0, if yes { &["Save", "Open", "Replace"] } else { &["Cancel"] }, 6));
    let b = b.ok_or("it has no such button")?;
    let name = attr_string(b.0, "AXTitle").unwrap_or_default();
    press_item(&b, &name)
}

fn find_button(e: &Owned, names: &[&str], deep: usize) -> Option<Owned> {
    for c in children(e.0) {
        let role = attr_string(c.0, "AXRole").unwrap_or_default();
        if role == "AXButton" && attr_string(c.0, "AXTitle").is_some_and(|t| names.contains(&t.as_str())) {
            return Some(c);
        }
        if deep > 0
            && !matches!(role.as_str(), "AXOutline" | "AXTable" | "AXBrowser" | "AXList")
            && let Some(b) = find_button(&c, names, deep - 1)
        {
            return Some(b);
        }
    }
    None
}

/// Select everything in the focused field without the app's menu. False in
/// web pages and where the field doesn't take it.
pub fn select_all() -> bool {
    let Some(e) = front_app(None).and_then(|a| attr(a.0, "AXFocusedUIElement")) else { return false };
    if in_page(&e) || !settable(e.0, "AXSelectedTextRange") {
        return false;
    }
    let Some((text, _)) = field_state() else { return false };
    const AX_RANGE: u32 = 4;
    let all = (0isize, text.encode_utf16().count() as isize);
    unsafe {
        let v = AXValueCreate(AX_RANGE, &all as *const (isize, isize) as *const c_void);
        if v.is_null() {
            return false;
        }
        let ok = set(e.0, "AXSelectedTextRange", v);
        CFRelease(v);
        ok && field_state().is_some_and(|(_, now)| now == all)
    }
}

/// The commands of a menu of the app, greyed-out ones in brackets.
pub fn menu_items(name: &str) -> Vec<String> {
    let Some(bar) = front_app(None).and_then(|a| attr(a.0, "AXMenuBar")) else { return Vec::new() };
    let Some(menu) = children(bar.0).into_iter().find(|e| attr_string(e.0, "AXTitle").as_deref() == Some(name)) else { return Vec::new() };
    let items = children(menu.0).first().map(|m| children(m.0)).unwrap_or_default();
    items
        .iter()
        .filter_map(|e| attr_string(e.0, "AXTitle").filter(|t| !t.is_empty()).map(|t| if greyed(e) { format!("({t})") } else { t }))
        .collect()
}

/// Whether the window of an app with this frame is its main one: the one its
/// menu commands act on.
pub fn is_main(pid: i32, at: (f64, f64, f64, f64)) -> Option<bool> {
    let w = window_like(pid, at)?;
    attr(w.0, "AXMain").map(|v| unsafe { v.0 == kCFBooleanTrue })
}

/// The process the focused field is in, when that isn't the app itself: the
/// file dialogs of macOS run in one of their own.
pub fn focus_is_in() -> Option<i32> {
    let app = front_app(None)?;
    let e = attr(app.0, "AXFocusedUIElement")?;
    let (mut a, mut b) = (0, 0);
    let known = unsafe { AXUIElementGetPid(app.0, &mut a) == 0 && AXUIElementGetPid(e.0, &mut b) == 0 };
    (known && a != b).then_some(b)
}

/// The text selected in the focused field.
pub fn selected_text() -> Option<String> {
    let e = front_app(None).and_then(|a| attr(a.0, "AXFocusedUIElement"))?;
    attr(e.0, "AXSelectedText").and_then(|v| long_string(v.0)).filter(|t| !t.is_empty())
}

/// What the task's window has at a point while it is behind others. The app
/// is asked first; when it answers with nothing useful, or with another
/// window of its own, the window's tree is walked.
fn behind_at(work: &crate::behind::Work, x: f64, y: f64) -> Option<Owned> {
    let list = crate::behind::windows();
    let win = work.window_at(&list, (x, y))?;
    let mut out: CFTypeRef = std::ptr::null();
    let mut from = None;
    let err = unsafe { AXUIElementCopyElementAtPosition(app(work.pid).0, x as f32, y as f32, &mut out) };
    if err == 0 && !out.is_null() {
        let found = Owned(out);
        let role = attr_string(found.0, "AXRole").unwrap_or_default();
        // Menus and lists have no window of their own to compare.
        let there = attr(found.0, "AXWindow").and_then(|w| frame(w.0)).is_none_or(|f| {
            !win.normal() || ((f.0 - win.frame.0).abs() < 2.0 && (f.1 - win.frame.1).abs() < 2.0)
        });
        if there && !matches!(role.as_str(), "AXApplication" | "AXWindow" | "") {
            // What is in a file dialog is only found by going down to it.
            if !matches!(role.as_str(), "AXSplitGroup" | "AXSheet") {
                return Some(found);
            }
            from = Some(found);
        }
    }
    let inside = |e: &Owned| frame(e.0).is_some_and(|(fx, fy, w, h)| x >= fx && y >= fy && x < fx + w && y < fy + h);
    let mut at = from.or_else(|| window_like(work.pid, win.frame))?;
    let until = std::time::Instant::now() + Duration::from_millis(400);
    // The last child is drawn on top.
    while std::time::Instant::now() < until
        && let Some(k) = children(at.0).into_iter().rev().find(&inside)
    {
        at = k;
    }
    Some(at)
}

fn raw_at(x: f64, y: f64) -> Option<Owned> {
    if let Some(work) = crate::behind::work() {
        return behind_at(&work, x, y);
    }
    let sys = Owned(unsafe { AXUIElementCreateSystemWide() });
    unsafe { AXUIElementSetMessagingTimeout(sys.0, 0.25) };
    let mut out: CFTypeRef = std::ptr::null();
    let err = unsafe { AXUIElementCopyElementAtPosition(sys.0, x as f32, y as f32, &mut out) };
    (err == 0 && !out.is_null()).then_some(Owned(out))
}

/// The deepest element at the point, waking a browser's page tree the
/// first time.
fn hit(x: f64, y: f64) -> Option<Owned> {
    let h = raw_at(x, y)?;
    let mut pid = 0;
    if unsafe { AXUIElementGetPid(h.0, &mut pid) } == 0 && pid > 0 && wake(pid) {
        // The page's tree is built on request: look again.
        std::thread::sleep(Duration::from_millis(150));
        return raw_at(x, y).or(Some(h));
    }
    Some(h)
}

fn actions(e: CFTypeRef) -> Vec<String> {
    let mut out: CFTypeRef = std::ptr::null();
    if unsafe { AXUIElementCopyActionNames(e, &mut out) } != 0 || out.is_null() {
        return Vec::new();
    }
    let list = Owned(out);
    if unsafe { CFGetTypeID(list.0) != CFArrayGetTypeID() } {
        return Vec::new();
    }
    let n = unsafe { CFArrayGetCount(list.0) }.min(32);
    (0..n).filter_map(|i| string_of(unsafe { CFArrayGetValueAtIndex(list.0, i) })).collect()
}

/// The window under `at` (screen points), or the front app's.
fn window_at(at: Option<(f64, f64)>) -> Option<Owned> {
    if let Some(p) = at
        && let Some(w) = hit(p.0, p.1).and_then(|h| attr(h.0, "AXWindow").or_else(|| attr(h.0, "AXTopLevelUIElement")))
    {
        return Some(w);
    }
    front_window()
}

/// "App | window title" of the window under `at` (a click's point), else
/// the front app's: what was in front (VS Code) is not always what is
/// being clicked (Chrome beside it).
pub fn screen_key(at: Option<(f64, f64)>) -> Option<String> {
    if let Some(w) = at.and_then(|p| window_at(Some(p))) {
        let app = attr(w.0, "AXParent");
        let name = app.and_then(|a| attr_string(a.0, "AXTitle")).unwrap_or_default();
        let title = attr_string(w.0, "AXTitle").unwrap_or_default();
        return Some(format!("{name} | {title}"));
    }
    let app = front_app(None)?;
    let name = attr_string(app.0, "AXTitle").unwrap_or_default();
    let win = attr(app.0, "AXFocusedWindow").or_else(|| attr(app.0, "AXMainWindow"));
    let title = win.and_then(|w| attr_string(w.0, "AXTitle")).unwrap_or_default();
    Some(format!("{name} | {title}"))
}

fn front_window() -> Option<Owned> {
    // A probe reads the window of an app that is not in front, such as
    // when the screen is locked: PROBE_APP_PID names the app.
    #[cfg(test)]
    if let Some(pid) = std::env::var("PROBE_APP_PID").ok().and_then(|p| p.parse::<i32>().ok()) {
        if wake(pid) {
            std::thread::sleep(Duration::from_millis(400));
        }
        let app = Owned(unsafe { AXUIElementCreateApplication(pid) });
        return attr(app.0, "AXFocusedWindow").or_else(|| attr(app.0, "AXMainWindow"));
    }
    if let Some(work) = crate::behind::work() {
        if wake(work.pid) {
            std::thread::sleep(Duration::from_millis(150));
        }
        return work.window(&crate::behind::windows()).and_then(|w| window_like(work.pid, w.frame));
    }
    let app = front_app(None)?;
    let mut pid = 0;
    if unsafe { AXUIElementGetPid(app.0, &mut pid) } == 0 && pid > 0 && wake(pid) {
        std::thread::sleep(Duration::from_millis(150));
    }
    attr(app.0, "AXFocusedWindow").or_else(|| attr(app.0, "AXMainWindow"))
}

/// The app in front. The system is asked first. With a browser in front
/// it answered "cannot complete" every time, while the browser itself
/// answered when asked by its process ID. So when the system gives no
/// answer, the app the workspace names as frontmost is taken. `timeout`
/// is how long the system may take, in seconds.
fn front_app(timeout: Option<f32>) -> Option<Owned> {
    if let Some(work) = crate::behind::work() {
        return Some(app(work.pid));
    }
    let sys = Owned(unsafe { AXUIElementCreateSystemWide() });
    if let Some(seconds) = timeout {
        unsafe { AXUIElementSetMessagingTimeout(sys.0, seconds) };
    }
    attr(sys.0, "AXFocusedApplication")
        .or_else(|| crate::apps::front_pid().map(|pid| Owned(unsafe { AXUIElementCreateApplication(pid) })))
}

fn set(e: CFTypeRef, name: &str, v: CFTypeRef) -> bool {
    let key = cfstr(name);
    unsafe { AXUIElementSetAttributeValue(e, key.0, v) == 0 }
}

fn settable(e: CFTypeRef, name: &str) -> bool {
    let key = cfstr(name);
    let mut yes = false;
    unsafe { AXUIElementIsAttributeSettable(e, key.0, &mut yes) == 0 && yes }
}

fn in_page(e: &Owned) -> bool {
    let mut at = attr(e.0, "AXParent");
    for _ in 0..40 {
        let Some(p) = at else { return false };
        if attr_string(p.0, "AXRole").as_deref() == Some("AXWebArea") {
            return true;
        }
        at = attr(p.0, "AXParent");
    }
    true
}

/// The focused text field: its text, and what is selected in it (start,
/// length), in UTF-16 units.
pub fn field_state() -> Option<(String, (isize, isize))> {
    let e = attr(front_app(None)?.0, "AXFocusedUIElement")?;
    let text = attr(e.0, "AXValue").and_then(|v| long_string(v.0))?;
    let range = attr(e.0, "AXSelectedTextRange")?;
    let mut r = (0isize, 0isize);
    const AX_RANGE: u32 = 4;
    unsafe { AXValueGetValue(range.0, AX_RANGE, &mut r as *mut (isize, isize) as *mut c_void) }.then_some((text, r))
}

/// The text of the focused field.
pub fn field_text() -> Option<String> {
    let e = attr(front_app(None)?.0, "AXFocusedUIElement")?;
    attr(e.0, "AXValue").and_then(|v| long_string(v.0))
}

/// A whole document, unlike `string_of`, which is for labels.
fn long_string(r: CFTypeRef) -> Option<String> {
    unsafe {
        if r.is_null() || CFGetTypeID(r) != CFStringGetTypeID() {
            return None;
        }
        let mut buf = vec![0 as c_char; (CFStringGetLength(r) as usize).min(4_000_000) * 4 + 1];
        CFStringGetCString(r, buf.as_mut_ptr(), buf.len() as isize, UTF8)
            .then(|| CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned())
    }
}

/// Put text at the text cursor of the app's focused field, replacing what is
/// selected. False when the field doesn't take it this way (web pages often
/// say yes and do nothing), so nothing was typed.
pub fn insert(text: &str) -> bool {
    let Some(e) = front_app(None).and_then(|a| attr(a.0, "AXFocusedUIElement")) else { return false };
    // A page tells of its new text late: it would be typed a second time.
    if in_page(&e) {
        return false;
    }
    if !settable(e.0, "AXSelectedText") {
        return false;
    }
    let Some((before, (_, selected))) = field_state() else { return false };
    let v = cfstr(text);
    if !set(e.0, "AXSelectedText", v.0) {
        return false;
    }
    let units = |s: &str| s.encode_utf16().count() as isize;
    let want = units(&before) - selected + units(text);
    for _ in 0..8 {
        std::thread::sleep(Duration::from_millis(15));
        if field_state().is_some_and(|(now, _)| units(&now) == want && now != before || text.is_empty()) {
            return true;
        }
    }
    false
}

/// Choose a menu command of the app by its titles, without opening the menu.
/// Titles match without case or a trailing "...". The error says what is there.
pub fn menu(path: &[String]) -> Result<String, String> {
    let plain = |s: &str| s.trim().trim_end_matches('\u{2026}').trim_end_matches("...").trim().to_lowercase();
    let mut at = front_app(None).and_then(|a| attr(a.0, "AXMenuBar")).ok_or("the app has no menu bar")?;
    let mut done = Vec::new();
    for (i, name) in path.iter().enumerate() {
        // Under a bar item or an item with a submenu is one AXMenu.
        let mut items = children(at.0);
        if items.len() == 1 && attr_string(items[0].0, "AXRole").as_deref() == Some("AXMenu") {
            items = children(items[0].0);
        }
        let titles: Vec<String> = items.iter().filter_map(|e| attr_string(e.0, "AXTitle")).collect();
        let Some(next) = items.into_iter().find(|e| attr_string(e.0, "AXTitle").is_some_and(|t| plain(&t) == plain(name))) else {
            return Err(format!("no \u{201c}{name}\u{201d} in {}; there is: {}", if i == 0 { "the menu bar".into() } else { done.join(" > ") }, titles.join(", ")));
        };
        done.push(attr_string(next.0, "AXTitle").unwrap_or_default());
        at = next;
    }
    let name = done.join(" > ");
    match press_item(&at, &name) {
        // An app behind looks its menus over a moment after it is told that
        // it is in front.
        Err(_) if crate::behind::work().is_some() && greyed(&at) => {
            let t = std::time::Instant::now();
            while greyed(&at) && t.elapsed().as_millis() < 700 {
                std::thread::sleep(Duration::from_millis(20));
            }
            press_item(&at, &name)
        }
        done => done,
    }
}

/// Move and size the app's window (the background check puts its own under
/// another one).
pub fn place_window(to: (f64, f64, f64, f64)) -> bool {
    let Some(w) = front_window() else { return false };
    let put = |name: &str, kind: u32, pair: (f64, f64)| unsafe {
        let v = AXValueCreate(kind, &pair as *const (f64, f64) as *const c_void);
        let ok = !v.is_null() && set(w.0, name, v);
        if !v.is_null() {
            CFRelease(v);
        }
        ok
    };
    const POINT: u32 = 1;
    const SIZE: u32 = 2;
    put("AXPosition", POINT, (to.0, to.1)) && put("AXSize", SIZE, (to.2, to.3))
}

/// Close the app's window through its red button. Whether it was pressed.
pub fn close_window() -> bool {
    let Some(b) = front_window().and_then(|w| attr(w.0, "AXCloseButton")) else { return false };
    let press = cfstr("AXPress");
    unsafe { AXUIElementPerformAction(b.0, press.0) == 0 }
}

fn greyed(item: &Owned) -> bool {
    attr(item.0, "AXEnabled").is_some_and(|v| unsafe { v.0 != kCFBooleanTrue })
}

fn press_item(item: &Owned, name: &str) -> Result<String, String> {
    if greyed(item) {
        return Err(format!("{name} is greyed out right now"));
    }
    let press = cfstr("AXPress");
    match unsafe { AXUIElementPerformAction(item.0, press.0) } {
        0 => Ok(name.to_string()),
        n => Err(format!("{name} did not take it ({n})")),
    }
}

pub struct Mac;

impl Tree for Mac {
    type Node = Owned;

    fn hit(&self, x: f64, y: f64) -> Option<Owned> {
        hit(x, y)
    }

    fn parent(&self, n: &Owned) -> Option<Owned> {
        attr(n.0, "AXParent")
    }

    fn children(&self, n: &Owned) -> Vec<Owned> {
        children(n.0)
    }

    fn role(&self, n: &Owned) -> String {
        attr_string(n.0, "AXRole").unwrap_or_default()
    }

    fn frame(&self, n: &Owned) -> Option<(f64, f64, f64, f64)> {
        frame(n.0)
    }

    fn label(&self, n: &Owned, role: &str) -> String {
        label(n.0, role)
    }

    fn press(&self, n: &Owned) -> Result<(), &'static str> {
        if !actions(n.0).iter().any(|a| a == "AXPress") {
            return Err("it has no press action");
        }
        let name = cfstr("AXPress");
        match unsafe { AXUIElementPerformAction(n.0, name.0) } {
            0 => Ok(()),
            _ => Err(super::REFUSED),
        }
    }

    fn window_at(&self, p: (f64, f64)) -> Option<Owned> {
        hit(p.0, p.1).and_then(|h| attr(h.0, "AXWindow").or_else(|| attr(h.0, "AXTopLevelUIElement")))
    }

    fn front_window(&self) -> Option<Owned> {
        front_window()
    }

    fn focused(&self) -> Option<Owned> {
        let app = front_app(Some(0.25))?;
        let mut pid = 0;
        if unsafe { AXUIElementGetPid(app.0, &mut pid) } == 0 && pid > 0 && wake(pid) {
            std::thread::sleep(Duration::from_millis(150));
        }
        attr(app.0, "AXFocusedUIElement")
    }

    fn value(&self, n: &Owned) -> Option<String> {
        attr(n.0, "AXValue").and_then(|v| string_of(v.0))
    }

    fn secure(&self, n: &Owned) -> bool {
        attr_string(n.0, "AXSubrole").as_deref() == Some("AXSecureTextField")
    }
}
