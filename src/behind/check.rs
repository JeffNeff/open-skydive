//! `--behind-check REPORT`: what works in an app that is not in front. It
//! opens a document of its own in TextEdit, behind the user's windows, and
//! writes what each way of clicking and typing did.

use super::*;
use crate::{apps, ax};
use std::fmt::Write as _;
use std::path::Path;
use std::time::{Duration, Instant};

pub fn from_args(args: &[String]) -> Option<anyhow::Result<()>> {
    let i = args.iter().position(|a| a == "--behind-check")?;
    Some(match args.get(i + 1) {
        Some(p) => run(Path::new(p)),
        None => Err(anyhow::anyhow!("usage: --behind-check REPORT")),
    })
}

fn nap(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

fn run(report: &Path) -> anyhow::Result<()> {
    let mut out = String::new();
    let r = steps(report, &mut out);
    if let Err(e) = &r {
        let _ = writeln!(out, "stopped: {e:#}");
    }
    set_work(None);
    std::fs::write(report, out)?;
    r
}

type Sel = Option<(usize, (isize, isize))>;
fn sel() -> Sel {
    ax::field_state().map(|(t, s)| (t.encode_utf16().count(), s))
}

/// Open something in the background and wait for its new window.
fn open_window(app: &str, args: &[&str], out: &mut String) -> anyhow::Result<Win> {
    let front = apps::users_front_pid();
    let before: Vec<u32> = windows().iter().map(|w| w.id).collect();
    let t = Instant::now();
    let _kept = FrontKept::start(true);
    let st = std::process::Command::new("open").args(["-g", "-a", app]).args(args).status()?;
    anyhow::ensure!(st.success(), "{app} did not open");
    let id = loop {
        if let Some(w) = windows().into_iter().find(|w| w.owner == app && w.layer == 0 && w.frame.3 > 100.0 && !before.contains(&w.id)) {
            break w.id;
        }
        anyhow::ensure!(t.elapsed() < Duration::from_secs(10), "no {app} window came");
        nap(50);
    };
    let took = t.elapsed();
    nap(500);
    let win = windows().into_iter().find(|w| w.id == id).ok_or_else(|| anyhow::anyhow!("the {app} window went away"))?;
    let (x, y, w, h) = win.frame;
    let top = windows().into_iter().find(|t| t.layer == 0 && t.contains((x + w * 0.4, y + h * 0.6))).map(|w| w.owner);
    let _ = writeln!(
        out,
        "\n== {app}: window {} at {:?} after {} ms; on top at its middle: {top:?}; front kept: {}",
        win.id,
        win.frame,
        took.as_millis(),
        apps::users_front_pid() == front
    );
    Ok(win)
}

fn steps(report: &Path, out: &mut String) -> anyhow::Result<()> {
    let dir = report.parent().unwrap_or(Path::new("."));
    let _ = writeln!(out, "accessibility: {}, this macOS can do it: {}", ax::trusted(), supported());
    let only = std::env::args().last().unwrap_or_default();
    if only != "web"
        && let Err(e) = text_edit(dir, out)
    {
        let _ = writeln!(out, "TextEdit stopped: {e:#}");
    }
    if only != "text"
        && let Err(e) = web_page(dir, out)
    {
        let _ = writeln!(out, "web page stopped: {e:#}");
    }
    Ok(())
}

/// Which app has the front now, when it isn't the one that had it.
fn changed(front: Option<i32>) -> String {
    static SEEN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let now = crate::beside::clicks();
    let new = now.wrapping_sub(SEEN.swap(now, std::sync::atomic::Ordering::SeqCst));
    let clicked = if (1..1000).contains(&new) { format!("  (the user clicked {new}x)") } else { String::new() };
    clicked + &who_has_the_front(front)
}

fn who_has_the_front(front: Option<i32>) -> String {
    if apps::users_front_pid() == front {
        return String::new();
    }
    let ours = work().is_some_and(|w| apps::users_front_pid() == Some(w.pid));
    format!("  FRONT CHANGED{}", if ours { " by this step" } else { " by the user" })
}

/// Take a picture as the live feed does and keep it next to the report.
fn picture(dir: &Path, work: &Work, name: &str) -> String {
    let t = Instant::now();
    let Some(view) = work.view(&windows()) else { return "no window".into() };
    let shot = Camera::new(work, view).and_then(|c| {
        let ready = t.elapsed();
        c.shoot(view, 1280).map(|(img, area)| (img, area, ready))
    });
    match shot {
        Ok((img, area, ready)) => {
            let took = t.elapsed();
            let frame = crate::capture::encode_frame(&img, 1280, 75);
            let _ = std::fs::write(dir.join(format!("{name}.jpg")), frame.jpeg.as_slice());
            format!("{}x{} of {area:?}, ready after {} ms, taken after {} ms", img.width(), img.height(), ready.as_millis(), took.as_millis())
        }
        Err(e) => format!("no picture: {e:#}"),
    }
}

/// Put the check's own window wholly under a window of another app.
fn hide_under(work: &Work, out: &mut String) -> bool {
    let list = windows();
    let Some(mine) = work.window(&list).cloned() else { return false };
    let over = list.iter().take_while(|w| w.id != mine.id).find(|w| {
        w.normal() && w.pid != work.pid && w.frame.2 > 640.0 && w.frame.3 > 480.0
    });
    let Some(o) = over else {
        let _ = writeln!(out, "no window above is large enough to cover it");
        return false;
    };
    let (x, y, w, h) = o.frame;
    let to = (x + 20.0, y + 20.0, (w - 40.0).min(700.0), (h - 40.0).min(500.0));
    let done = ax::place_window(to);
    nap(500);
    let now = windows().into_iter().find(|w| w.id == mine.id).map(|w| w.frame);
    let _ = writeln!(out, "put under a window of {}: {done}, now at {now:?}", o.owner);
    done
}

fn text_edit(dir: &Path, out: &mut String) -> anyhow::Result<()> {
    type Part = fn(&Path, &Work, Win, Option<i32>, &mut String) -> anyhow::Result<()>;
    let parts: [(&str, Part); 2] = [("", in_text_edit), ("dialog-", file_dialog)];
    for (name, part) in parts {
        let doc = dir.join(format!("behind-check-{name}{}.txt", std::process::id()));
        let lines: Vec<String> = (1..=200).map(|n| format!("Line {n} of the test document.")).collect();
        std::fs::write(&doc, lines.join("\n"))?;
        let front = apps::users_front_pid();
        let win = open_window("TextEdit", &[&doc.to_string_lossy()], out)?;
        let work = Work::new(&windows(), win.pid, "TextEdit", Some(win.id));
        set_work(Some(work.clone()));
        let done = part(dir, &work, win.clone(), front, out);
        let _ = writeln!(out, "closed: {}", ax::close_window());
        let t = Instant::now();
        while (away(&work) || windows().iter().any(|w| w.id == win.id)) && t.elapsed() < Duration::from_secs(4) {
            nap(50);
        }
        let _ = writeln!(out, "window gone: {} after {} ms, still listed on a desktop: {}", !windows().iter().any(|w| w.id == win.id), t.elapsed().as_millis(), away(&work));
        let _ = std::fs::remove_file(&doc);
        done?;
    }
    Ok(())
}

fn in_text_edit(dir: &Path, work: &Work, win: Win, front: Option<i32>, out: &mut String) -> anyhow::Result<()> {
    let _ = writeln!(out, "windows of the user's in TextEdit left alone: {}", work.others.len());
    hide_under(work, out);
    let mut note = |what: &str, s: String| {
        nap(250);
        let _ = writeln!(out, "{what}: {s}{}", changed(front));
    };
    note("picture", picture(dir, work, "textedit-1"));
    let (x, y, w, h) = work.window(&windows()).map(|w| w.frame).unwrap_or(win.frame);
    let mid = (x + w * 0.4, y + h * 0.6);
    click(work, mid, false, 1)?;
    note("click", format!("{:?}", sel()));
    let t = Instant::now();
    text(work.pid, "Typed behind. ")?;
    let took = t.elapsed().as_millis();
    note("typed", format!("{:?} in {took} ms", sel()));
    press(work, "enter")?;
    press(work, "cmd+up")?;
    note("enter, cmd+up", format!("{:?}", sel()));
    text(work.pid, "FIRST ")?;
    scroll(work, mid, 0, 3)?;
    note("picture after typing at the top and 3 notches down", picture(dir, work, "textedit-2"));
    press(work, "cmd+a")?;
    note("cmd+a", format!("{:?}", sel()));
    press(work, "cmd+z")?;
    note("cmd+z", format!("{:?}", sel()));
    click(work, mid, true, 1)?;
    nap(400);
    let open: Vec<_> = windows().into_iter().filter(|w| w.pid == work.pid && w.layer > 0).map(|w| (w.layer, w.frame)).collect();
    note("right click opened", format!("{open:?}"));
    note("picture with the menu", picture(dir, work, "textedit-3"));
    press(work, "esc")?;
    nap(300);
    note("after esc", format!("{} menus", windows().iter().filter(|w| w.pid == work.pid && w.layer > 0).count()));
    note("main window", format!("{:?}, keys go to {:?}", ax::is_main(work.pid, win.frame), ax::key_window(work.pid)));
    note("menu that isn't there", format!("{:?}", ax::menu(&["File".into(), "Nothing".into()]).map_err(|e| crate::tools::ellipsize(&e, 90))));
    note("save", format!("{:?}", ax::menu(&["File".into(), "Save".into()])));
    nap(400);
    Ok(())
}

/// A file dialog, in a document opened after another was closed.
fn file_dialog(dir: &Path, work: &Work, win: Win, front: Option<i32>, out: &mut String) -> anyhow::Result<()> {
    let mut note = |what: &str, s: String| {
        let _ = writeln!(out, "{what}: {s}{}", changed(front));
    };
    let grey = || ax::menu_items("File").iter().filter(|t| t.starts_with('(')).count();
    note("greyed out in File", format!("{}; thinks it is in front: {:?}", grey(), ax::thinks_in_front(work.pid)));
    tell_active(win.pid, win.id, false);
    nap(300);
    note("told it isn't in front", format!("{} greyed out, thinks so: {:?}", grey(), ax::thinks_in_front(work.pid)));
    let t = Instant::now();
    press(work, "cmd+a")?;
    let took = t.elapsed().as_millis();
    nap(150);
    note("cmd+a", format!("{:?}, took {took} ms; {} greyed out", sel(), grey()));
    let dialog = || ax::menu(&["File".into(), "Export as PDF…".into()]).map_err(|e| crate::tools::ellipsize(&e, 90));
    let opened = dialog();
    note("dialog", format!("{opened:?}"));
    if opened.is_err() {
        anyhow::bail!("no dialog to try");
    }
    nap(1500);
    note("picture", picture(dir, work, "text-dialog"));
    note("windows", format!("{:?}", windows().iter().filter(|w| w.pid == work.pid).map(|w| (w.id, w.layer, w.frame)).collect::<Vec<_>>()));
    let state = || format!("{:?} in {:?} (app {})", ax::field_state(), ax::focus_is_in(), work.pid);
    note("name field", state());
    text(work.pid, "typed")?;
    nap(300);
    note("typed by keys", state());
    note("put in", format!("{}: {}", ax::insert("put in"), state()));
    note("file dialog", format!("{}", ax::in_file_dialog()));
    note("select all", format!("{}: {}", ax::select_all(), state()));
    note("put in over it", format!("{}: {}", ax::insert("another"), state()));
    note("answered no", format!("{:?}", ax::answer_file_dialog(false)));
    nap(700);
    note("file dialog", format!("{}: {:?}", ax::in_file_dialog(), windows().iter().filter(|w| w.pid == work.pid).count()));
    Ok(())
}

const PAGE: &str = r##"<!doctype html><meta charset=utf-8><title>ready</title>
<body style="font:16px sans-serif;margin:0;height:4000px;background:linear-gradient(#fff,#8ac)">
<div style="position:fixed;top:0;left:0;width:100%;height:270px;background:#fff">
<input id=t style="position:absolute;left:20px;top:20px;width:300px;height:30px">
<button id=b style="position:absolute;left:20px;top:70px;width:120px;height:40px">Press</button>
<div id=d style="position:absolute;left:180px;top:70px;width:120px;height:40px;background:#cde">Plain box</div>
<select id=l style="position:absolute;left:340px;top:70px;width:120px;height:40px"><option>One<option>Two<option>Three</select>
<div id=e contenteditable style="position:absolute;left:20px;top:130px;width:300px;height:60px;border:1px solid"></div>
<div id=o style="position:absolute;left:20px;top:210px;font:bold 15px monospace"></div></div>
<script>let n=0,p=0,k="";const s=()=>{o.textContent=document.title=`button ${n} box ${p} text [${t.value}] edit [${e.innerText}] list ${l.value} scroll ${Math.round(scrollY)} seen ${document.visibilityState}`};
b.onclick=()=>{n++;s()};d.onclick=()=>{p++;s()};t.oninput=e.oninput=l.onchange=s;onscroll=s;setInterval(s,200)</script>"##;

fn web_page(dir: &Path, out: &mut String) -> anyhow::Result<()> {
    let page = dir.join("page.html");
    std::fs::write(&page, PAGE)?;
    let app = "Google Chrome";
    let front = apps::users_front_pid();
    // A Chrome of its own with an empty profile: the user's isn't touched.
    let profile = format!("--user-data-dir={}", dir.join("chrome-profile").display());
    let url = format!("file://{}", page.display());
    let win = open_window(app, &["-n", "--args", &profile, "--no-first-run", "--no-default-browser-check", "--window-size=700,500", "about:blank"], out)?;
    let pid = win.pid;
    let mut work = Work::new(&windows(), pid, app, Some(win.id));
    set_work(Some(work.clone()));
    // A second window the way the agent opens a page.
    let before = windows();
    let kept = FrontKept::start(true);
    let st = std::process::Command::new("open").args(["-g", "-n", "-a", app, "--args", &profile, "--new-window", &url]).status()?;
    anyhow::ensure!(st.success(), "no second window");
    let t = Instant::now();
    let new = loop {
        if let Some(w) = windows().into_iter().find(|w| w.pid == pid && w.normal() && !before.iter().any(|b| b.id == w.id)) {
            break Some(w);
        }
        if t.elapsed() > Duration::from_secs(5) {
            break None;
        }
        nap(50);
    };
    let _ = writeln!(out, "new window: {:?} after {} ms", new.as_ref().map(|w| w.frame), t.elapsed().as_millis());
    if let Some(w) = new {
        work = Work::new(&windows(), pid, app, Some(w.id));
        set_work(Some(work.clone()));
    }
    nap(1000);
    drop(kept);
    hide_under(&work, out);
    let _kept = FrontKept::start(false);
    let title = || ax::screen_key(None).unwrap_or_default();
    let mut note = |what: &str, s: String| {
        nap(350);
        let gone = if away(&work) { "  (on another desktop)" } else { "" };
        let _ = writeln!(out, "{what}: {s} | {}{}{gone}", title(), changed(front));
    };
    note("picture", picture(dir, &work, "page-1"));
    let (x, y, _, _) = work.window(&windows()).map(|w| w.frame).unwrap_or(win.frame);
    // Chrome's tabs and address bar are above the page.
    let (ox, oy) = (x, y + 87.0);
    click(&work, (ox + 100.0, oy + 35.0), false, 1)?;
    text(pid, "Caf\u{e9} \u{1F600} abc")?;
    note("typed in the field", String::new());
    press(&work, "cmd+up")?;
    press(&work, "cmd+shift+down")?;
    note("select all with arrows", format!("{:?}", ax::field_state()));
    text(pid, "new")?;
    note("typed over it", String::new());
    press(&work, "shift+home")?;
    note("shift+home", format!("{:?}", ax::field_state()));
    press(&work, "end")?;
    note("press the button", format!("{:?}", ax::element_at(ox + 80.0, oy + 90.0).as_ref().map(|e| (e.label.clone(), ax::press(e)))));
    click(&work, (ox + 240.0, oy + 90.0), false, 1)?;
    note("click the box", String::new());
    click(&work, (ox + 100.0, oy + 160.0), false, 1)?;
    text(pid, "one\ntwo")?;
    note("typed in the editor", String::new());
    note("picture", picture(dir, &work, "page-2"));
    scroll(&work, (ox + 400.0, oy + 330.0), 0, 5)?;
    note("scrolled 5 notches", String::new());
    note("picture", picture(dir, &work, "page-3"));
    click(&work, (ox + 400.0, oy + 90.0), false, 1)?;
    nap(500);
    let open: Vec<_> = windows().into_iter().filter(|w| w.pid == pid && w.id != win.id).map(|w| (w.id, w.layer, w.frame)).collect();
    note("the list opened", format!("{open:?}"));
    note("picture", picture(dir, &work, "page-4"));
    press(&work, "down")?;
    press(&work, "enter")?;
    note("down, enter", String::new());
    let named = |what: &str| {
        let view = work.view(&windows()).unwrap_or(win.frame);
        ax::labelled_near((view.0 + view.2 / 2.0, view.1 + view.3 / 2.0), 0.0, what)
    };
    for name in ["Reload", "Back", "Forward"] {
        let found = named(name);
        note(name, format!("{:?}", found.iter().map(|e| (&e.role, &e.label)).collect::<Vec<_>>()));
    }
    note("pressed Reload", format!("{:?}", named("Reload").first().map(ax::press)));
    let (x, y, w, _) = work.window(&windows()).map(|w| w.frame).unwrap_or(win.frame);
    let tab: Vec<_> = (0..(w / 12.0) as i32).filter_map(|i| ax::element_at(x + i as f64 * 12.0, y + 20.0)).filter(|e| e.label == "New Tab").collect();
    note("New Tab", format!("{:?} {:?}", tab.iter().map(|e| (&e.role, &e.label)).collect::<Vec<_>>(), tab.first().map(ax::press)));
    nap(400);
    let bar = named("Address and search bar");
    note("picture with the new tab", picture(dir, &work, "page-6"));
    note("address bar", format!("{:?} focus: {:?}", bar.iter().map(|e| (&e.role, &e.label, e.frame)).collect::<Vec<_>>(), ax::focused().map(|f| f.0.label)));
    press(&work, "cmd+l")?;
    nap(150);
    text(pid, &format!("{url}?second"))?;
    press(&work, "delete")?;
    press(&work, "enter")?;
    nap(700);
    note("a page in a new tab", String::new());
    if let Some(e) = bar.first() {
        click(&work, e.center(), false, 1)?;
        nap(150);
        press(&work, "cmd+right")?;
        press(&work, "cmd+shift+left")?;
        text(pid, &format!("{url}?third"))?;
        press(&work, "delete")?;
        press(&work, "enter")?;
        nap(700);
    }
    note("another page in the same tab", String::new());
    note("picture", picture(dir, &work, "page-5"));
    let count = || windows().iter().filter(|w| w.pid == pid && w.normal()).count();
    let now = work.window(&windows()).cloned().unwrap_or(win.clone());
    click(&work, (now.frame.0 + 100.0, now.frame.1 + 87.0 + 35.0), false, 1)?;
    text(pid, "one two")?;
    press(&work, "cmd+a")?;
    note("cmd+a in the field", format!("{:?}", sel()));
    text(pid, "new")?;
    press(&work, "cmd+z")?;
    note("typed over it, cmd+z", format!("{:?}", sel()));
    for combo in ["cmd+l", "cmd+f", "esc", "cmd+r", "cmd+[", "cmd+shift+]", "cmd+w"] {
        let before = count();
        press(&work, combo)?;
        nap(700);
        let what = format!("{} windows more, it came to the front: {}, focus: {:?}", count() as i64 - before as i64, apps::users_front_pid() == Some(pid), ax::focused().map(|f| (f.0.role, f.0.label)));
        note(combo, what);
        if apps::users_front_pid() == Some(pid)
            && let Some(f) = front
        {
            apps::give_front(f);
        }
    }
    note("quit", format!("{:?}", ax::menu(&["Chrome".into(), "Quit Google Chrome".into()])));
    nap(1200);
    let _ = writeln!(out, "gone: {}", !windows().iter().any(|w| w.pid == pid));
    Ok(())
}
