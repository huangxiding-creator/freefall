//! Diagnostic for a real Windows desktop (FREEFALL_WINDOWS_E2E=1). Two tables:
//!
//! 1. Every top-level window the fixture process has a few seconds after it
//!    started, with its styles and whether Windows.Graphics.Capture makes a
//!    window capture item for it.
//! 2. Every visible top-level window on the desktop (class and styles only,
//!    never a title), with the same answer.
//!
//! Why: Windows creates helper windows inside any process that has a text
//! input (input method and touch-keyboard indicators), some of them visible,
//! so the client lists them as the app's own windows, and Private mode fails
//! closed when one of them cannot be captured. The tables show which style
//! tells the windows apart on a given machine.
//!
//! It shows the fixture window for about four seconds. Making a capture item
//! starts no capture session: no border, nothing is read from any window.
//! Elsewhere it returns at once.
#![cfg(windows)]

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::channel;
use std::time::Duration;

use freefall_windows::win;
use freefall_windows::winlist::RawWindow;
use windows::Graphics::Capture::GraphicsCaptureItem;
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::{GWL_EXSTYLE, GWL_STYLE, GetClassNameW, GetWindowLongPtrW};

const WS_EX_TOPMOST: u32 = 0x8;
const WS_EX_TRANSPARENT: u32 = 0x20;
const WS_EX_TOOLWINDOW: u32 = 0x80;
const WS_EX_APPWINDOW: u32 = 0x4_0000;
const WS_EX_LAYERED: u32 = 0x8_0000;
const WS_EX_NOREDIRECTIONBITMAP: u32 = 0x0020_0000;
const WS_EX_NOACTIVATE: u32 = 0x0800_0000;

fn flags(ex: u32) -> String {
    let names: Vec<&str> = [
        (WS_EX_TOPMOST, "TOPMOST"),
        (WS_EX_TRANSPARENT, "TRANSPARENT"),
        (WS_EX_TOOLWINDOW, "TOOLWINDOW"),
        (WS_EX_APPWINDOW, "APPWINDOW"),
        (WS_EX_LAYERED, "LAYERED"),
        (WS_EX_NOREDIRECTIONBITMAP, "NOREDIRECTIONBITMAP"),
        (WS_EX_NOACTIVATE, "NOACTIVATE"),
    ]
    .into_iter()
    .filter(|(bit, _)| ex & bit != 0)
    .map(|(_, name)| name)
    .collect();
    if names.is_empty() { "-".into() } else { names.join("|") }
}

struct Fixture(Child);

impl Drop for Fixture {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn fixture() -> (Fixture, u32) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_freefall-fixture"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start the fixture");
    let (tx, rx) = channel();
    let out = child.stdout.take().unwrap();
    std::thread::spawn(move || {
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let ready = rx.recv_timeout(Duration::from_secs(10)).expect("fixture not ready");
    let pid = ready
        .strip_prefix("ready pid=")
        .and_then(|p| p.parse().ok())
        .unwrap_or_else(|| panic!("{ready:?}"));
    (Fixture(child), pid)
}

/// One line per window: class, styles, and whether a capture item can be made.
fn row(interop: &IGraphicsCaptureItemInterop, w: &RawWindow) -> (bool, String) {
    let h = win::probe::hwnd(w.hwnd);
    let mut class = [0u16; 128];
    let n = unsafe { GetClassNameW(h, &mut class) }.max(0) as usize;
    let ex = unsafe { GetWindowLongPtrW(h, GWL_EXSTYLE) } as u32;
    let style = unsafe { GetWindowLongPtrW(h, GWL_STYLE) } as u32;
    // SAFETY: a top-level window handle from EnumWindows; a refusal is the answer we print.
    let (ok, verdict) = match unsafe { interop.CreateForWindow::<GraphicsCaptureItem>(h) } {
        Ok(_) => (true, "capture item OK".to_string()),
        Err(e) => (false, format!("capture item REFUSED: {e}")),
    };
    let line = format!(
        "class={:?} visible={} cloaked={} iconic={} bounds={:?} style={style:#010x} ex={ex:#010x} [{}] | {}",
        String::from_utf16_lossy(&class[..n]),
        w.visible,
        w.cloaked,
        w.iconic,
        w.bounds,
        flags(ex),
        verdict
    );
    (ok, line)
}

fn table(interop: &IGraphicsCaptureItemInterop, windows: impl Iterator<Item = RawWindow>) -> (usize, usize) {
    let (mut ok, mut refused) = (0, 0);
    for w in windows {
        let (good, line) = row(interop, &w);
        if good {
            ok += 1
        } else {
            refused += 1
        }
        eprintln!("hwnd={:#x} {line}", w.hwnd);
    }
    (ok, refused)
}

#[test]
fn report_which_fixture_windows_can_be_captured() {
    if std::env::var("FREEFALL_WINDOWS_E2E").as_deref() != Ok("1") {
        eprintln!("skipped: set FREEFALL_WINDOWS_E2E=1 on a Windows desktop you can give to the test");
        return;
    }
    win::init().unwrap();
    let interop: IGraphicsCaptureItemInterop =
        windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().expect("interop");

    eprintln!("--- 1. the fixture's windows, a few seconds after it started");
    let (fx, pid) = fixture();
    std::thread::sleep(Duration::from_millis(3500));
    let (ok, refused) = table(
        &interop,
        win::probe::raw_windows().into_iter().filter(move |w| w.pid == pid),
    );
    drop(fx);
    eprintln!("fixture pid {pid}: {ok} window(s) can be captured, {refused} refused");

    eprintln!("--- 2. every visible top-level window on this desktop (no titles)");
    let (ok, refused) = table(&interop, win::probe::raw_windows().into_iter().filter(|w| w.visible));
    eprintln!("desktop: {ok} visible window(s) can be captured, {refused} refused");
}
