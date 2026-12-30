use super::{Rect, Win, Work};
use anyhow::{anyhow, bail, Result};
use std::ffi::{c_char, c_void};
use std::time::Duration;

type Ref = *const c_void;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGWindowListCopyWindowInfo(option: u32, relative_to: u32) -> Ref;
    fn CGEventSourceCreate(state: i32) -> Ref;
    fn CGEventCreateMouseEvent(source: Ref, kind: u32, at: CGPoint, button: u32) -> *mut c_void;
    fn CGEventCreateKeyboardEvent(source: Ref, code: u16, down: bool) -> Ref;
    fn CGEventKeyboardSetUnicodeString(event: Ref, len: usize, text: *const u16);
    fn CGEventCreateScrollWheelEvent2(source: Ref, unit: u32, wheels: u32, dy: i32, dx: i32, dz: i32) -> Ref;
    fn CGEventSetFlags(event: Ref, flags: u64);
    fn CGEventSetLocation(event: Ref, at: CGPoint);
    fn CGEventSetIntegerValueField(event: *mut c_void, field: u32, value: i64);
    fn CGEventPostToPid(pid: i32, event: Ref);
}
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFTypeArrayCallBacks: c_void;
    fn CFNumberCreate(alloc: Ref, kind: isize, value: *const c_void) -> Ref;
    fn CFArrayCreate(alloc: Ref, values: *const Ref, count: isize, callbacks: *const c_void) -> Ref;
    fn CFRelease(r: Ref);
    fn CFArrayGetCount(a: Ref) -> isize;
    fn CFArrayGetValueAtIndex(a: Ref, i: isize) -> Ref;
    fn CFDictionaryGetValue(d: Ref, key: Ref) -> Ref;
    fn CFNumberGetValue(n: Ref, kind: isize, out: *mut c_void) -> bool;
    fn CFStringGetCString(s: Ref, buf: *mut c_char, len: isize, enc: u32) -> bool;
    fn CFStringCreateWithCString(alloc: Ref, s: *const c_char, enc: u32) -> Ref;
}

const ON_SCREEN: u32 = 1;
const NO_DESKTOP: u32 = 16;
const PRIVATE_STATE: i32 = -1;
const CLICK_STATE: u32 = 1;
const PRESSURE: u32 = 2;
/// Without this subtype macOS leaves the window number out of a click.
const SUBTYPE: u32 = 7;
const FROM_TOUCH: i64 = 3;
const TARGET_PID: u32 = 40;
/// Becomes `windowNumber` when AppKit makes its own event of it.
const WINDOW_NUMBER: u32 = 51;
const CONTINUOUS: u32 = 88;
const WINDOW_UNDER_POINTER: [u32; 2] = [91, 92];
const PIXELS: u32 = 0;

struct Owned(Ref);
impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) }
        }
    }
}

fn number(d: Ref, key: &std::ffi::CStr) -> Option<f64> {
    // SAFETY: `d` is a live dictionary; the key is released, the value borrowed.
    unsafe {
        let k = Owned(CFStringCreateWithCString(std::ptr::null(), key.as_ptr(), 0x0800_0100));
        let v = CFDictionaryGetValue(d, k.0);
        let mut out = 0f64;
        (!v.is_null() && CFNumberGetValue(v, 13, &mut out as *mut f64 as *mut c_void)).then_some(out)
    }
}

fn owner(d: Ref) -> String {
    let mut buf = [0 as c_char; 512];
    // SAFETY: as in `number`; the buffer's length is passed along.
    unsafe {
        let k = Owned(CFStringCreateWithCString(std::ptr::null(), c"kCGWindowOwnerName".as_ptr(), 0x0800_0100));
        let v = CFDictionaryGetValue(d, k.0);
        if v.is_null() || !CFStringGetCString(v, buf.as_mut_ptr(), buf.len() as isize, 0x0800_0100) {
            return String::new();
        }
        std::ffi::CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned()
    }
}

/// Whether the window worked in still exists, but on another desktop
/// (space). A closed one is often still listed, but on no desktop at all.
/// There is no public call to ask; without it, it counts as closed.
pub fn away(work: &Work) -> bool {
    type Connection = unsafe extern "C" fn() -> i32;
    type SpacesFor = unsafe extern "C" fn(i32, i32, Ref) -> Ref;
    static CALLS: std::sync::OnceLock<Option<(Connection, SpacesFor)>> = std::sync::OnceLock::new();
    /// Only the desktops that aren't shown now: closed windows stay listed
    /// for a while, but on the one they were closed on.
    const OTHER_SPACES: i32 = 6;
    let Some(id) = work.id else { return false };
    if work.window(&windows()).is_some() {
        return false;
    }
    // SAFETY: the symbols, when there, have these signatures.
    let calls = CALLS.get_or_init(|| unsafe {
        let (a, b) = (symbol(c"CGSMainConnectionID"), symbol(c"CGSCopySpacesForWindows"));
        (!a.is_null() && !b.is_null())
            .then(|| (std::mem::transmute::<*mut c_void, Connection>(a), std::mem::transmute::<*mut c_void, SpacesFor>(b)))
    });
    let Some((connection, spaces_for)) = calls else { return false };
    // SAFETY: everything made here is checked and released.
    unsafe {
        const INT32: isize = 3;
        let n = Owned(CFNumberCreate(std::ptr::null(), INT32, &(id as i32) as *const i32 as *const c_void));
        let list = Owned(CFArrayCreate(std::ptr::null(), &n.0, 1, &kCFTypeArrayCallBacks as *const _ as *const c_void));
        if n.0.is_null() || list.0.is_null() {
            return false;
        }
        let spaces = Owned(spaces_for(connection(), OTHER_SPACES, list.0));
        !spaces.0.is_null() && CFArrayGetCount(spaces.0) > 0
    }
}

/// A call without a public header, by name; null when macOS doesn't have it.
fn symbol(name: &std::ffi::CStr) -> *mut c_void {
    unsafe extern "C" {
        fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    }
    const EVERYWHERE: *mut c_void = -2isize as *mut c_void; // RTLD_DEFAULT
    // SAFETY: a plain lookup.
    unsafe { dlsym(EVERYWHERE, name.as_ptr()) }
}

/// Every window on screen, front to back.
pub fn windows() -> Vec<Win> {
    // SAFETY: the array is checked and released; its items are borrowed.
    unsafe {
        let list = Owned(CGWindowListCopyWindowInfo(ON_SCREEN | NO_DESKTOP, 0));
        if list.0.is_null() {
            return Vec::new();
        }
        (0..CFArrayGetCount(list.0))
            .filter_map(|i| {
                let d = CFArrayGetValueAtIndex(list.0, i);
                let k = Owned(CFStringCreateWithCString(std::ptr::null(), c"kCGWindowBounds".as_ptr(), 0x0800_0100));
                let b = CFDictionaryGetValue(d, k.0);
                if b.is_null() {
                    return None;
                }
                // Some apps keep an invisible window over everything.
                if number(d, c"kCGWindowAlpha").is_some_and(|a| a < 0.05) {
                    return None;
                }
                Some(Win {
                    id: number(d, c"kCGWindowNumber")? as u32,
                    pid: number(d, c"kCGWindowOwnerPID")? as i32,
                    owner: owner(d),
                    layer: number(d, c"kCGWindowLayer")? as i32,
                    frame: (number(b, c"X")?, number(b, c"Y")?, number(b, c"Width")?, number(b, c"Height")?),
                })
            })
            .collect()
    }
}

fn source() -> Owned {
    // A state of its own: the keys the user is holding don't mix in.
    Owned(unsafe { CGEventSourceCreate(PRIVATE_STATE) })
}

fn set(event: Ref, field: u32, value: i64) {
    // SAFETY: only called with a live event.
    unsafe { CGEventSetIntegerValueField(event.cast_mut(), field, value) }
}

/// Where in its window an event is, counted from its top left corner. Apps
/// behind others go by this, not by the place on screen. There is no public
/// call for it, so it is looked up when running.
fn set_window_location(event: Ref, at: CGPoint) {
    type Set = unsafe extern "C" fn(Ref, CGPoint);
    static SET: std::sync::OnceLock<Option<Set>> = std::sync::OnceLock::new();
    // SAFETY: the symbol, when there, has this signature.
    if let Some(set) = SET.get_or_init(|| unsafe {
        let f = symbol(c"CGEventSetWindowLocation");
        (!f.is_null()).then(|| std::mem::transmute::<*mut c_void, Set>(f))
    }) {
        unsafe { set(event, at) }
    }
}

/// Say which window an event is for, as the window system does for the front
/// app. Without the number an app takes it for a click on no window.
fn aim(event: Ref, win: &Win, at: (f64, f64)) {
    set(event, TARGET_PID, win.pid as i64);
    set(event, WINDOW_NUMBER, win.id as i64);
    for f in WINDOW_UNDER_POINTER {
        set(event, f, win.id as i64);
    }
    set_window_location(event, CGPoint { x: at.0 - win.frame.0, y: at.1 - win.frame.1 });
}

fn mouse(win: &Win, kind: u32, at: (f64, f64), button: u32, clicks: i64) -> Result<()> {
    let src = source();
    // SAFETY: checked and released.
    unsafe {
        let ev = Owned(CGEventCreateMouseEvent(src.0, kind, CGPoint { x: at.0, y: at.1 }, button));
        if ev.0.is_null() {
            bail!("macOS made no mouse event");
        }
        CGEventSetFlags(ev.0, 0);
        set(ev.0, SUBTYPE, FROM_TOUCH);
        set(ev.0, CLICK_STATE, clicks);
        set(ev.0, PRESSURE, 255);
        aim(ev.0, win, at);
        CGEventPostToPid(win.pid, ev.0);
    }
    Ok(())
}

fn own_window(work: &Work, at: (f64, f64)) -> Result<Win> {
    work.window_at(&windows(), at).cloned().ok_or_else(|| anyhow!("{} has no window at that point", work.name))
}

/// The first click in a window that isn't its app's key window only makes it
/// that. This is such a click, just outside the window, so it does nothing
/// else.
pub fn prime(win: &Win) -> Result<()> {
    let at = (win.frame.0 - 1.0, win.frame.1 - 1.0);
    mouse(win, 1, at, 0, 1)?;
    std::thread::sleep(Duration::from_millis(15));
    mouse(win, 2, at, 0, 1)?;
    std::thread::sleep(Duration::from_millis(40));
    Ok(())
}

/// Tell the app that it was brought to the front, or no longer is, while
/// nothing on screen changes. An app that thinks it isn't in front has no
/// main window, and then most of its menu commands and their shortcuts are
/// greyed out.
pub fn tell_active(pid: i32, window: u32, active: bool) {
    use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventSubtype, NSEventType};
    let kind = if active { NSEventSubtype::ApplicationActivated } else { NSEventSubtype::ApplicationDeactivated };
    let ev = NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
        NSEventType::AppKitDefined,
        objc2_foundation::NSPoint::new(0.0, 0.0),
        NSEventModifierFlags(0),
        0.0,
        window as isize,
        None,
        kind.0,
        0,
        0,
    );
    let Some(ev) = ev.and_then(|e| e.CGEvent()) else { return };
    let ev = &*ev as *const _ as Ref;
    set(ev, TARGET_PID, pid as i64);
    // SAFETY: a live event.
    unsafe { CGEventPostToPid(pid, ev) };
}

/// The work in this app is over: it is no longer in front, unless the user
/// has it there.
pub fn leave(work: &Work) {
    if crate::apps::users_front_pid() != Some(work.pid) && crate::ax::thinks_in_front(work.pid) == Some(true) {
        tell_active(work.pid, work.id.unwrap_or(0), false);
    }
}

/// Make the task's window the one its app sends keys to, and have the app
/// take itself for the one in front. Left alone when that is so already.
pub fn focus(work: &Work) -> Result<()> {
    let list = windows();
    let win = work.window(&list).ok_or_else(|| anyhow!("{} has no window", work.name))?;
    if crate::ax::thinks_in_front(work.pid) == Some(false) {
        tell_active(work.pid, win.id, true);
        std::thread::sleep(Duration::from_millis(60));
        prime(win)?;
        // It looks its menus over a moment later; until then its shortcuts
        // do nothing.
        std::thread::sleep(Duration::from_millis(350));
    } else if crate::ax::key_window(work.pid).is_some_and(|key| !work.has_keys(&list, key)) {
        prime(win)?;
    }
    Ok(())
}

/// The window to click, ready for it.
fn target(work: &Work, at: (f64, f64)) -> Result<Win> {
    let win = own_window(work, at)?;
    // Lists and menus never get the keys: clicking beside them closes them.
    if win.normal() && crate::ax::takes_keys(work.pid, win.frame) {
        prime(&win)?;
    }
    Ok(win)
}

const MOVED: u32 = 5;
const DRAGGED: u32 = 6;

/// Click in the task's window at a point, wherever that window is in the
/// pile. The user's pointer stays where it is.
pub fn click(work: &Work, at: (f64, f64), right: bool, count: u32) -> Result<()> {
    let win = target(work, at)?;
    let (down, up, button) = if right { (3, 4, 1) } else { (1, 2, 0) };
    mouse(&win, MOVED, at, 0, 0)?;
    std::thread::sleep(Duration::from_millis(15));
    for n in 1..=count.clamp(1, 3) as i64 {
        mouse(&win, down, at, button, n)?;
        std::thread::sleep(Duration::from_millis(25));
        mouse(&win, up, at, button, n)?;
        std::thread::sleep(Duration::from_millis(25));
    }
    Ok(())
}

pub fn hover(work: &Work, at: (f64, f64)) -> Result<()> {
    mouse(&own_window(work, at)?, MOVED, at, 0, 0)
}

pub fn drag(work: &Work, from: (f64, f64), to: (f64, f64)) -> Result<()> {
    let win = target(work, from)?;
    mouse(&win, MOVED, from, 0, 0)?;
    mouse(&win, 1, from, 0, 1)?;
    std::thread::sleep(Duration::from_millis(60));
    const STEPS: i32 = 15;
    for i in 1..=STEPS {
        let t = i as f64 / STEPS as f64;
        mouse(&win, DRAGGED, (from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t), 0, 1)?;
        std::thread::sleep(Duration::from_millis(12));
    }
    std::thread::sleep(Duration::from_millis(40));
    mouse(&win, 2, to, 0, 1)
}

/// Scroll by wheel notches; positive is down and right, as in `Controller`.
/// Sent as a trackpad's pixels: apps behind ignore a wheel's lines.
pub fn scroll(work: &Work, at: (f64, f64), dx: i32, dy: i32) -> Result<()> {
    const NOTCH: i32 = 40;
    let win = own_window(work, at)?;
    let src = source();
    for _ in 0..dy.abs().max(dx.abs()).min(60) {
        // SAFETY: checked and released.
        unsafe {
            let (py, px) = (-dy.signum() * NOTCH, -dx.signum() * NOTCH);
            let ev = Owned(CGEventCreateScrollWheelEvent2(src.0, PIXELS, 2, if dy == 0 { 0 } else { py }, if dx == 0 { 0 } else { px }, 0));
            if ev.0.is_null() {
                bail!("macOS made no scroll event");
            }
            CGEventSetLocation(ev.0, CGPoint { x: at.0, y: at.1 });
            set(ev.0, CONTINUOUS, 1);
            aim(ev.0, &win, at);
            CGEventPostToPid(win.pid, ev.0);
        }
        std::thread::sleep(Duration::from_millis(12));
    }
    Ok(())
}

/// Press a key in the app. `flags`: the modifiers held, as macOS counts them.
pub fn key(pid: i32, code: u16, flags: u64) -> Result<()> {
    let src = source();
    for down in [true, false] {
        // SAFETY: checked and released.
        unsafe {
            let ev = Owned(CGEventCreateKeyboardEvent(src.0, code, down));
            if ev.0.is_null() {
                bail!("macOS made no key event");
            }
            CGEventSetFlags(ev.0, flags);
            CGEventPostToPid(pid, ev.0);
        }
        std::thread::sleep(Duration::from_millis(8));
    }
    Ok(())
}

/// Type into the app as if on a keyboard; a new line is the Return key.
pub fn text(pid: i32, text: &str) -> Result<()> {
    const RETURN: u16 = 0x24;
    let src = source();
    // One character at a time: a web page takes only the last of several.
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            key(pid, RETURN, 0)?;
        }
        for c in line.chars() {
            let units: Vec<u16> = c.encode_utf16(&mut [0; 2]).to_vec();
            for down in [true, false] {
                // SAFETY: checked and released; the text outlives the call.
                unsafe {
                    let ev = Owned(CGEventCreateKeyboardEvent(src.0, 0, down));
                    if ev.0.is_null() {
                        bail!("macOS made no key event");
                    }
                    CGEventSetFlags(ev.0, 0);
                    CGEventKeyboardSetUnicodeString(ev.0, units.len(), units.as_ptr());
                    CGEventPostToPid(pid, ev.0);
                }
            }
            std::thread::sleep(Duration::from_millis(4));
        }
    }
    Ok(())
}

/// macOS 14.2 and later can take a picture of one app without the menu bar.
pub fn supported() -> bool {
    use objc2::{sel, ClassType};
    use objc2_screen_capture_kit::{SCContentFilter, SCScreenshotManager};
    static YES: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *YES.get_or_init(|| {
        objc2::runtime::AnyClass::get(c"SCScreenshotManager").is_some()
            && SCScreenshotManager::class().class_method(sel!(captureImageWithFilter:configuration:completionHandler:)).is_some()
            && SCContentFilter::class().instance_method(sel!(setIncludeMenuBar:)).is_some()
    })
}

/// Takes pictures of one app's windows, also when others cover them.
pub struct Camera {
    work: Work,
    /// The display the window is on.
    display: Rect,
    filter: objc2::rc::Retained<objc2_screen_capture_kit::SCContentFilter>,
}

impl Camera {
    /// Set up for `work` with its window at `view`. Asks macOS for the list
    /// of windows, which takes a moment, so it is kept between pictures.
    pub fn new(work: &Work, view: Rect) -> Result<Self> {
        use block2::RcBlock;
        use objc2::rc::Retained;
        use objc2::AnyThread;
        use objc2_foundation::{NSArray, NSError};
        use objc2_screen_capture_kit::{SCContentFilter, SCShareableContent};
        let content: Retained<SCShareableContent> = wait("listing windows", |tx| {
            let handler = RcBlock::new(move |c: *mut SCShareableContent, e: *mut NSError| {
                let r = if e.is_null() {
                    unsafe { Retained::retain(c) }.ok_or_else(|| "nothing shareable".to_string())
                } else {
                    Err(unsafe { &*e }.localizedDescription().to_string())
                };
                let _ = tx.send(r);
            });
            unsafe { SCShareableContent::getShareableContentWithCompletionHandler(&handler) };
        })?;
        let middle = (view.0 + view.2 / 2.0, view.1 + view.3 / 2.0);
        let rect = |r: objc2_foundation::NSRect| (r.origin.x, r.origin.y, r.size.width, r.size.height);
        // SAFETY: plain property reads on live objects.
        unsafe {
            let displays = content.displays();
            let display = displays
                .iter()
                .find(|d| inside(rect(d.frame()), middle))
                .or_else(|| displays.firstObject())
                .ok_or_else(|| anyhow!("no display"))?;
            let app = content
                .applications()
                .iter()
                .find(|a| a.processID() == work.pid)
                .ok_or_else(|| anyhow!("{} has nothing to show", work.name))?;
            let others: Vec<_> = content.windows().iter().filter(|w| work.others.contains(&w.windowID())).collect();
            let filter = SCContentFilter::initWithDisplay_includingApplications_exceptingWindows(
                SCContentFilter::alloc(),
                &display,
                &NSArray::from_retained_slice(&[app]),
                &NSArray::from_retained_slice(&others),
            );
            filter.setIncludeMenuBar(false);
            Ok(Self { work: work.clone(), display: rect(display.frame()), filter })
        }
    }

    pub fn fits(&self, work: &Work, view: Rect) -> bool {
        self.work == *work && inside(self.display, (view.0 + view.2 / 2.0, view.1 + view.3 / 2.0))
    }

    /// The picture of `view`, and the part of the screen it really shows (a
    /// window can stick out of the display).
    pub fn shoot(&self, view: Rect, max_width: u32) -> Result<(image::RgbaImage, Rect)> {
        use block2::RcBlock;
        use objc2::rc::Retained;
        use objc2_core_graphics::CGImage;
        use objc2_foundation::{NSError, NSPoint, NSRect, NSSize};
        use objc2_screen_capture_kit::{SCScreenshotManager, SCStreamConfiguration};
        let (dx, dy, dw, dh) = self.display;
        let (x0, y0) = (view.0.max(dx), view.1.max(dy));
        let (x1, y1) = ((view.0 + view.2).min(dx + dw), (view.1 + view.3).min(dy + dh));
        if x1 - x0 < 8.0 || y1 - y0 < 8.0 {
            bail!("the window is off the screen");
        }
        let shown = (x0, y0, x1 - x0, y1 - y0);
        let scale = (max_width as f64 / shown.2).min(2.0);
        wait("taking a picture", |tx| {
            let handler = RcBlock::new(move |image: *mut CGImage, e: *mut NSError| {
                let _ = tx.send(if !e.is_null() {
                    Err(unsafe { &*e }.localizedDescription().to_string())
                } else {
                    // SAFETY: macOS hands over a live image or null.
                    unsafe { image.as_ref() }.and_then(pixels).ok_or_else(|| "an empty picture".to_string())
                });
            });
            // SAFETY: plain property writes; the handler is kept by macOS.
            unsafe {
                let cfg: Retained<SCStreamConfiguration> = SCStreamConfiguration::new();
                cfg.setSourceRect(NSRect::new(NSPoint::new(x0 - dx, y0 - dy), NSSize::new(shown.2, shown.3)));
                cfg.setWidth((shown.2 * scale).round() as usize);
                cfg.setHeight((shown.3 * scale).round() as usize);
                cfg.setScalesToFit(true);
                cfg.setShowsCursor(false);
                cfg.setPixelFormat(u32::from_be_bytes(*b"BGRA"));
                SCScreenshotManager::captureImageWithFilter_configuration_completionHandler(&self.filter, &cfg, Some(&handler));
            }
        })
        .map(|img| (img, shown))
    }
}

fn inside(r: Rect, (x, y): (f64, f64)) -> bool {
    x >= r.0 && y >= r.1 && x < r.0 + r.2 && y < r.1 + r.3
}

fn pixels(image: &objc2_core_graphics::CGImage) -> Option<image::RgbaImage> {
    use objc2_core_graphics::{CGDataProvider, CGImage};
    let (w, h) = (CGImage::width(Some(image)), CGImage::height(Some(image)));
    let stride = CGImage::bytes_per_row(Some(image));
    let data = CGDataProvider::data(CGImage::data_provider(Some(image)).as_deref())?.to_vec();
    if w == 0 || h == 0 || stride < w * 4 || data.len() < stride * (h - 1) + w * 4 {
        return None;
    }
    let mut out = Vec::with_capacity(w * h * 4);
    for row in data.chunks(stride).take(h) {
        for p in row[..w * 4].chunks_exact(4) {
            // Outside the window nothing is drawn: black.
            out.extend_from_slice(&[p[2], p[1], p[0], 255]);
        }
    }
    image::RgbaImage::from_raw(w as u32, h as u32, out)
}

fn wait<T>(what: &str, start: impl FnOnce(std::sync::mpsc::SyncSender<std::result::Result<T, String>>)) -> Result<T> {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    start(tx);
    match rx.recv_timeout(Duration::from_secs(4)) {
        Ok(r) => r.map_err(|e| anyhow!("{what}: {e}")),
        Err(_) => bail!("{what}: no answer from macOS"),
    }
}

#[cfg(test)]
mod tests {
    /// Every Mac these tests run on has it; a wrong question said it hadn't.
    #[test]
    fn this_mac_can_work_behind() {
        assert!(super::supported());
    }
}
