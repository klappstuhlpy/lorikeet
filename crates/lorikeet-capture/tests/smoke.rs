//! Desktop-only capture tests. They need an interactive Windows session with a GPU,
//! so they are `#[ignore]`d; run with `cargo test -p lorikeet-capture -- --ignored --nocapture`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use lorikeet_capture::{monitor_list, window_list, Capturer, Frame, Target};
use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{CreateSolidBrush, DeleteObject, FillRect, GetDC, ReleaseDC};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

unsafe extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(h, m, w, l) }
}

/// A topmost popup window, owned by its own thread, that repaints a new colour every ~10 ms
/// so Windows.Graphics.Capture always has fresh content to deliver.
struct Flicker {
    hwnd: isize,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Flicker {
    fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let s = stop.clone();
        let thread = std::thread::spawn(move || unsafe {
            let inst = GetModuleHandleW(None).unwrap();
            let class = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: inst.into(),
                lpszClassName: w!("LorikeetCaptureTest"),
                ..Default::default()
            };
            RegisterClassW(&class); // fails harmlessly if already registered
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                w!("LorikeetCaptureTest"),
                w!("lorikeet capture test"),
                WS_POPUP | WS_VISIBLE,
                x,
                y,
                w,
                h,
                None,
                None,
                Some(inst.into()),
                None,
            )
            .unwrap();
            tx.send(hwnd.0 as isize).unwrap();
            let mut n = 0u32;
            while !s.load(Ordering::Relaxed) {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                n = n.wrapping_add(1);
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let dc = GetDC(Some(hwnd));
                let brush = CreateSolidBrush(COLORREF((n * 40) & 0xFF | ((n * 7) & 0xFF) << 8));
                FillRect(dc, &rc, brush);
                let _ = DeleteObject(brush.into());
                ReleaseDC(Some(hwnd), dc);
                std::thread::sleep(Duration::from_millis(10));
            }
            let _ = DestroyWindow(hwnd);
        });
        let hwnd = rx.recv().unwrap();
        Flicker {
            hwnd,
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Flicker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

async fn collect(rx: &mut tokio::sync::mpsc::Receiver<Frame>, dur: Duration) -> Vec<Frame> {
    let end = Instant::now() + dur;
    let mut out = Vec::new();
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Some(f)) => out.push(f),
            _ => break,
        }
    }
    out
}

#[tokio::test]
#[ignore = "needs an interactive desktop session"]
async fn primary_monitor_30fps_two_seconds() {
    let _flicker = Flicker::new(0, 0, 200, 200);
    let (cap, mut rx) = Capturer::start(Target::Monitor(0), 30).expect("start capture");
    let frames = collect(&mut rx, Duration::from_secs(2)).await;
    cap.stop();
    let drained = tokio::time::timeout(Duration::from_secs(1), async {
        while rx.recv().await.is_some() {}
    })
    .await;
    assert!(drained.is_ok(), "channel still open after stop()");

    println!("monitor: {} frames in 2 s", frames.len());
    if let Some(f) = frames.first() {
        println!("monitor: size {}x{}", f.width, f.height);
    }
    assert!(frames.len() >= 40, "only {} frames", frames.len());
    assert!(
        frames.len() <= 66,
        "limiter let through {} frames",
        frames.len()
    );
    for f in &frames {
        assert!(f.width > 0 && f.height > 0);
    }
    for w in frames.windows(2) {
        assert!(
            w[1].pts > w[0].pts,
            "pts not strictly monotonic: {:?} -> {:?}",
            w[0].pts,
            w[1].pts
        );
    }
}

#[tokio::test]
#[ignore = "needs an interactive desktop session"]
async fn window_resize_delivers_new_size() {
    let flicker = Flicker::new(100, 100, 320, 240);
    let (cap, mut rx) = Capturer::start(Target::Window(flicker.hwnd), 30).expect("start capture");
    let before = collect(&mut rx, Duration::from_millis(500)).await;
    let first = before.first().expect("frames before resize");
    println!(
        "window before: {}x{} ({} frames)",
        first.width,
        first.height,
        before.len()
    );

    // SAFETY: test-owned window; SetWindowPos is fine cross-thread (the owner thread pumps).
    unsafe {
        SetWindowPos(
            HWND(flicker.hwnd as *mut _),
            None,
            100,
            100,
            640,
            480,
            SWP_NOZORDER | SWP_NOACTIVATE,
        )
        .unwrap();
    }
    let after = collect(&mut rx, Duration::from_secs(1)).await;
    cap.stop();
    let last = after.last().expect("frames after resize");
    println!(
        "window after: {}x{} ({} frames)",
        last.width,
        last.height,
        after.len()
    );
    assert!(last.width > first.width && last.height > first.height);
    // The texture must really have the reported size (pool was recreated).
    let mut desc = windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE2D_DESC::default();
    // SAFETY: valid texture, valid out pointer.
    unsafe { last.texture.GetDesc(&mut desc) };
    assert_eq!((desc.Width, desc.Height), (last.width, last.height));
}

#[tokio::test]
#[ignore = "needs an interactive desktop session"]
async fn repeated_resizes_keep_stream_alive() {
    let flicker = Flicker::new(100, 100, 320, 240);
    let (cap, mut rx) = Capturer::start(Target::Window(flicker.hwnd), 60).expect("start capture");
    for i in 0..10 {
        let (w, h) = if i % 2 == 0 {
            (640, 480)
        } else {
            (330 + i * 7, 250 + i * 5)
        };
        // SAFETY: test-owned window; SetWindowPos is fine cross-thread (the owner thread pumps).
        unsafe {
            SetWindowPos(
                HWND(flicker.hwnd as *mut _),
                None,
                100,
                100,
                w,
                h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
            .unwrap();
        }
        // Resize again almost immediately too, so Recreate races with queued frames.
        tokio::time::sleep(Duration::from_millis(if i % 3 == 0 { 5 } else { 150 })).await;
        while rx.try_recv().is_ok() {}
        assert!(
            cap.last_error().is_none(),
            "stream failed after resize {i}: {:?}",
            cap.last_error()
        );
    }
    let tail = collect(&mut rx, Duration::from_millis(500)).await;
    println!(
        "repeated resizes: {} frames after the last resize",
        tail.len()
    );
    assert!(!tail.is_empty(), "stream died after repeated resizes");
    assert!(cap.last_error().is_none(), "{:?}", cap.last_error());
    cap.stop();
}

#[tokio::test]
#[ignore = "needs an interactive desktop session"]
async fn window_closed_ends_stream() {
    let flicker = Flicker::new(100, 100, 200, 200);
    let (cap, mut rx) = Capturer::start(Target::Window(flicker.hwnd), 30).expect("start capture");
    assert!(!collect(&mut rx, Duration::from_millis(300))
        .await
        .is_empty());
    drop(flicker); // destroys the window
    let ended = tokio::time::timeout(Duration::from_secs(3), async {
        while rx.recv().await.is_some() {}
    })
    .await;
    assert!(
        ended.is_ok(),
        "channel did not close after the window was destroyed"
    );
    assert!(cap.last_error().is_none(), "item closing is not a failure");
    cap.stop();
}

#[test]
#[ignore = "needs an interactive desktop session"]
fn bad_monitor_index_is_an_error() {
    assert!(Capturer::start(Target::Monitor(999), 30).is_err());
}

#[test]
#[ignore = "needs an interactive desktop session"]
fn lists_monitors_and_windows() {
    let m = monitor_list();
    println!("{m:?}");
    assert!(m[0].primary && m.iter().filter(|m| m.primary).count() == 1);
    assert!(m.iter().all(|m| m.width > 0 && m.height > 0));
    let flicker = Flicker::new(0, 0, 100, 100);
    let w = window_list();
    println!("{} windows", w.len());
    assert!(w.iter().all(|w| !w.title.trim().is_empty()));
    assert!(
        w.iter().all(|w| w.hwnd != flicker.hwnd),
        "own tool window is hidden"
    );
}

#[tokio::test]
#[ignore = "needs an interactive desktop session"]
async fn second_capture_shares_the_first_ones_device() {
    let flicker = Flicker::new(0, 0, 200, 200);
    let (a, mut ra) = Capturer::start(Target::Monitor(0), 30).unwrap();
    let dev = a.device().clone();
    let (b, mut rb) =
        Capturer::start_on(Target::Window(flicker.hwnd), 30, false, Some(&dev)).unwrap();
    b.set_cursor(true);
    assert_eq!(b.device(), &dev);
    let half = Duration::from_millis(500);
    assert!(!collect(&mut ra, half).await.is_empty());
    drop(a);
    assert!(!collect(&mut rb, half).await.is_empty());
}
