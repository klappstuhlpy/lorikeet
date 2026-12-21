//! Screen / window capture via `Windows.Graphics.Capture`.
//!
//! Frames are BGRA `ID3D11Texture2D`s on the [`Capturer::device`], each a private copy of the
//! capture pool surface, so the pool buffer is returned immediately and the consumer owns
//! the texture for as long as it likes.
//!
//! Behaviour on size changes (window resize, DPI change, monitor mode change): the frame pool
//! is recreated at the new `ContentSize`; the one frame that reported the new size (still in an
//! old-size buffer) is dropped, and subsequent frames carry the new `width`/`height`.
//! When the capture item goes away (window destroyed, monitor unplugged) the frame channel is
//! closed, so `Receiver::recv` returns `None`. Nothing here panics on those paths.
//!
//! Note: WGC only delivers a frame when the captured content changes. A static screen yields
//! few or no frames; consumers must not treat silence as an error.
//!
//! Process DPI awareness is the application's job; this crate changes no process-wide state.
#![deny(unsafe_op_in_unsafe_fn)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::mpsc;
use windows::core::{factory, AgileReference, IInspectable, Interface, BOOL};
use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET,
};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::{IsWindow, MONITORINFOF_PRIMARY};

/// What to capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// Index into the monitor list: 0 is the primary monitor, the rest follow in
    /// `EnumDisplayMonitors` order.
    Monitor(usize),
    /// A top-level window handle (`HWND` as integer).
    Window(isize),
}

/// One captured frame.
#[derive(Debug, Clone)]
pub struct Frame {
    /// BGRA8 texture on [`Capturer::device`], owned by this frame.
    pub texture: ID3D11Texture2D,
    pub width: u32,
    pub height: u32,
    /// Capture `SystemRelativeTime` (QPC-based, monotonic).
    pub pts: Duration,
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum CaptureError {
    #[error("Windows.Graphics.Capture is not supported on this system")]
    Unsupported,
    /// The GPU device was removed or reset (driver update, TDR); restart the capture.
    #[error("GPU device lost: {0}")]
    DeviceLost(windows::core::Error),
    #[error("no monitor with index {0}")]
    NoSuchMonitor(usize),
    #[error("windows error: {0}")]
    Windows(#[from] windows::core::Error),
}

const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;
const POOL_BUFFERS: i32 = 2;
const CHANNEL_DEPTH: usize = 4;

/// Admits frames at most at `fps`, dropping the surplus. Deadline-based so a 60 Hz source
/// halves cleanly to 30 fps despite timestamp jitter (a quarter-interval of slack).
#[derive(Debug)]
struct FrameLimiter {
    interval: Duration,
    next: Option<Duration>,
}

impl FrameLimiter {
    fn new(fps: u32) -> Self {
        FrameLimiter {
            interval: Duration::from_secs(1) / fps.max(1),
            next: None,
        }
    }

    fn admit(&mut self, now: Duration) -> bool {
        let slack = self.interval / 4;
        match self.next {
            Some(next) if now + slack < next => false,
            Some(next) if now < next + self.interval => {
                self.next = Some(next + self.interval);
                true
            }
            // First frame, or we fell more than a whole interval behind: re-anchor.
            _ => {
                self.next = Some(now + self.interval);
                true
            }
        }
    }
}

/// Stable-sorts monitors so the primary one comes first.
fn primary_first<T>(mut monitors: Vec<(T, bool)>) -> Vec<T> {
    monitors.sort_by_key(|(_, primary)| !*primary);
    monitors.into_iter().map(|(m, _)| m).collect()
}

fn monitors() -> Vec<HMONITOR> {
    unsafe extern "system" fn cb(m: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        // SAFETY: `data` is the `&mut Vec` passed below, alive for the whole enumeration.
        let out = unsafe { &mut *(data.0 as *mut Vec<(HMONITOR, bool)>) };
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: valid HMONITOR from the enumerator, `info` has cbSize set.
        let primary = unsafe { GetMonitorInfoW(m, &mut info) }.as_bool()
            && info.dwFlags & MONITORINFOF_PRIMARY != 0;
        out.push((m, primary));
        true.into()
    }
    let mut list: Vec<(HMONITOR, bool)> = Vec::new();
    // SAFETY: callback only touches `list` through the LPARAM during this call.
    let _ =
        unsafe { EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut list as *mut _ as isize)) };
    primary_first(list)
}

/// Number of monitors; valid `Target::Monitor` indices are `0..monitor_count()`.
pub fn monitor_count() -> usize {
    monitors().len()
}

/// Raw handle of the capture item, for liveness polling (stored as integers to stay `Send`).
#[derive(Clone, Copy)]
enum Alive {
    Window(isize),
    Monitor(isize),
}

impl Alive {
    fn check(self) -> bool {
        match self {
            // SAFETY: IsWindow accepts any value and just reports validity.
            Alive::Window(h) => unsafe { IsWindow(Some(HWND(h as *mut _))) }.as_bool(),
            Alive::Monitor(m) => {
                let mut info = MONITORINFO {
                    cbSize: size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                // SAFETY: a stale HMONITOR makes the call fail, it is not dereferenced by us.
                unsafe { GetMonitorInfoW(HMONITOR(m as *mut _), &mut info) }.as_bool()
            }
        }
    }
}

struct Shared {
    tx: Option<mpsc::Sender<Frame>>,
    size: SizeInt32,
    limiter: FrameLimiter,
    last_pts: Option<Duration>,
    error: Option<CaptureError>,
}

impl Shared {
    /// Frame handling failed: close the channel (receiver sees `None`) and keep the reason
    /// for [`Capturer::last_error`]. No-op once the stream has already ended.
    fn fail(&mut self, e: windows::core::Error) {
        if self.tx.take().is_some() {
            let lost = [
                DXGI_ERROR_DEVICE_REMOVED,
                DXGI_ERROR_DEVICE_RESET,
                DXGI_ERROR_DEVICE_HUNG,
            ];
            self.error = Some(if lost.contains(&e.code()) {
                CaptureError::DeviceLost(e)
            } else {
                CaptureError::Windows(e)
            });
        }
    }
}

/// A running capture. Dropping it (or calling [`Capturer::stop`]) ends the capture.
pub struct Capturer {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    shared: Arc<Mutex<Shared>>,
    arrived_token: i64,
    closed_token: i64,
}

impl Capturer {
    /// Starts capturing `t`, delivering at most `fps` frames per second (0 is treated as 1).
    pub fn start(t: Target, fps: u32) -> Result<(Capturer, mpsc::Receiver<Frame>), CaptureError> {
        if !GraphicsCaptureSession::IsSupported().unwrap_or(false) {
            return Err(CaptureError::Unsupported);
        }

        let mut device = None;
        let mut context = None;
        // SAFETY: out-pointers are valid locals.
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?
        };
        let device = device.expect("D3D11CreateDevice returned no device");
        let context = context.expect("D3D11CreateDevice returned no context");
        // The immediate context is used from the WGC callback thread and by the encoder.
        // SAFETY: plain COM call on a valid interface.
        let _was_protected = unsafe {
            context
                .cast::<ID3D11Multithread>()?
                .SetMultithreadProtected(true)
        };
        // SAFETY: valid DXGI device.
        let rt_device: IDirect3DDevice =
            unsafe { CreateDirect3D11DeviceFromDXGIDevice(&device.cast::<IDXGIDevice>()?)? }
                .cast()?;

        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let (item, alive): (GraphicsCaptureItem, Alive) = match t {
            Target::Monitor(i) => {
                let m = *monitors().get(i).ok_or(CaptureError::NoSuchMonitor(i))?;
                // SAFETY: HMONITOR just enumerated; invalid handles yield an HRESULT error.
                (
                    unsafe { interop.CreateForMonitor(m)? },
                    Alive::Monitor(m.0 as isize),
                )
            }
            // SAFETY: an invalid HWND yields an HRESULT error, not UB.
            Target::Window(h) => (
                unsafe { interop.CreateForWindow(HWND(h as *mut _))? },
                Alive::Window(h),
            ),
        };

        let size = item.Size()?;
        let pool =
            Direct3D11CaptureFramePool::CreateFreeThreaded(&rt_device, FORMAT, POOL_BUFFERS, size)?;
        let session = pool.CreateCaptureSession(&item)?;
        let _ = session.SetIsCursorCaptureEnabled(true);
        let _ = session.SetIsBorderRequired(false); // not available / not permitted on older Windows
        let interval = Duration::from_secs(1) / fps.max(1);
        let _ = session.SetMinUpdateInterval(TimeSpan {
            Duration: (interval.as_nanos() / 100) as i64,
        });

        let (tx, rx) = mpsc::channel(CHANNEL_DEPTH);
        let shared = Arc::new(Mutex::new(Shared {
            tx: Some(tx),
            size,
            limiter: FrameLimiter::new(fps),
            last_pts: None,
            error: None,
        }));

        let arrived_token = {
            let shared = shared.clone();
            let device = device.clone();
            let context = context.clone();
            // IDirect3DDevice is not `Send` in windows-rs; an agile reference is.
            let rt_device = AgileReference::new(&rt_device)?;
            pool.FrameArrived(
                &TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(
                    move |pool, _| {
                        let Some(pool) = pool.as_ref() else {
                            return Ok(());
                        };
                        // WinRT discards handler errors, so end the stream visibly instead.
                        if let Err(e) = on_frame(pool, &rt_device, &device, &context, &shared) {
                            if let Ok(mut s) = shared.lock() {
                                s.fail(e);
                            }
                        }
                        Ok(())
                    },
                ),
            )?
        };
        let closed_token = {
            let shared = shared.clone();
            item.Closed(
                &TypedEventHandler::<GraphicsCaptureItem, IInspectable>::new(move |_, _| {
                    if let Ok(mut s) = shared.lock() {
                        s.tx = None; // receiver sees end-of-stream
                    }
                    Ok(())
                }),
            )?
        };

        session.StartCapture()?;

        // `GraphicsCaptureItem::Closed` did not fire in testing for a destroyed window without
        // a dispatcher queue on the creating thread, so also poll the handle.
        // ponytail: 250 ms poll thread per capture; drop it if Closed proves reliable.
        {
            let shared = shared.clone();
            std::thread::spawn(move || loop {
                std::thread::sleep(Duration::from_millis(250));
                let Ok(mut s) = shared.lock() else { return };
                if s.tx.is_none() {
                    return;
                }
                if !alive.check() {
                    s.tx = None;
                    return;
                }
            });
        }

        Ok((
            Capturer {
                device,
                context,
                item,
                pool,
                session,
                shared,
                arrived_token,
                closed_token,
            },
            rx,
        ))
    }

    /// The D3D11 device all frame textures live on (multithread-protected).
    pub fn device(&self) -> &ID3D11Device {
        &self.device
    }

    /// The device's immediate context (multithread-protected).
    pub fn context(&self) -> &ID3D11DeviceContext {
        &self.context
    }

    /// Ends the capture; the frame channel closes.
    pub fn stop(self) {}

    /// Why the frame stream ended early, if it ended because frame handling failed.
    /// `None` while running, after `stop`, or when the capture item simply went away.
    pub fn last_error(&self) -> Option<CaptureError> {
        self.shared.lock().ok()?.error.clone()
    }
}

impl Drop for Capturer {
    fn drop(&mut self) {
        let _ = self.pool.RemoveFrameArrived(self.arrived_token);
        let _ = self.item.RemoveClosed(self.closed_token);
        let _ = self.session.Close();
        let _ = self.pool.Close();
        if let Ok(mut s) = self.shared.lock() {
            s.tx = None;
        }
    }
}

/// `TryGetNextFrame` returns null when no frame is queued (e.g. a FrameArrived that raced a
/// `Recreate`); windows-rs maps that null to `Error::empty()`. That is a skip, not a failure.
fn is_benign_no_frame(e: &windows::core::Error) -> bool {
    e.code() == windows::core::Error::empty().code()
}

fn on_frame(
    pool: &Direct3D11CaptureFramePool,
    rt_device: &AgileReference<IDirect3DDevice>,
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    shared: &Mutex<Shared>,
) -> windows::core::Result<()> {
    let frame = match pool.TryGetNextFrame() {
        Ok(f) => f,
        Err(e) if is_benign_no_frame(&e) => return Ok(()),
        Err(e) => return Err(e),
    };
    let Ok(mut s) = shared.lock() else {
        return Ok(());
    };
    let Some(tx) = s.tx.clone() else {
        return Ok(());
    };

    let size = frame.ContentSize()?;
    if size != s.size {
        // This frame still sits in an old-size buffer: drop it and resize the pool.
        s.size = size;
        drop(frame);
        if size.Width > 0 && size.Height > 0 {
            pool.Recreate(&rt_device.resolve()?, FORMAT, POOL_BUFFERS, size)?;
        }
        return Ok(());
    }

    let pts = Duration::from_nanos(frame.SystemRelativeTime()?.Duration.max(0) as u64 * 100);
    if s.last_pts.is_some_and(|last| pts <= last) || !s.limiter.admit(pts) {
        return Ok(());
    }
    if tx.capacity() == 0 {
        return Ok(()); // consumer is behind: drop rather than queue latency
    }
    s.last_pts = Some(pts);

    // SAFETY: the surface of a D3D11 frame pool is backed by an ID3D11Texture2D.
    let src: ID3D11Texture2D = unsafe {
        frame
            .Surface()?
            .cast::<IDirect3DDxgiInterfaceAccess>()?
            .GetInterface()?
    };
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: valid texture and out-pointer.
    unsafe { src.GetDesc(&mut desc) };
    desc.Usage = D3D11_USAGE_DEFAULT;
    desc.BindFlags = (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32;
    desc.CPUAccessFlags = 0;
    desc.MiscFlags = 0;
    let mut tex = None;
    // SAFETY: desc is a valid BGRA 2D description; out-pointer is a local.
    // ponytail: one allocation per delivered frame; add a recycled ring if it shows in profiles.
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut tex))? };
    let tex = tex.expect("CreateTexture2D returned no texture");
    // SAFETY: same device, same size and format.
    unsafe { context.CopyResource(&tex, &src) };
    drop(frame); // return the pool buffer

    let _ = tx.try_send(Frame {
        texture: tex,
        width: desc.Width,
        height: desc.Height,
        pts,
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::E_FAIL;

    fn shared() -> (Shared, mpsc::Receiver<Frame>) {
        let (tx, rx) = mpsc::channel(1);
        let s = Shared {
            tx: Some(tx),
            size: SizeInt32::default(),
            limiter: FrameLimiter::new(30),
            last_pts: None,
            error: None,
        };
        (s, rx)
    }

    #[test]
    fn failure_closes_channel_and_records_device_lost() {
        let (mut s, mut rx) = shared();
        s.fail(DXGI_ERROR_DEVICE_REMOVED.into());
        assert!(matches!(
            rx.try_recv(),
            Err(mpsc::error::TryRecvError::Disconnected)
        ));
        assert!(matches!(s.error, Some(CaptureError::DeviceLost(_))));
    }

    #[test]
    fn other_failure_is_windows_error_and_first_reason_wins() {
        let (mut s, mut rx) = shared();
        s.fail(E_FAIL.into());
        s.fail(DXGI_ERROR_DEVICE_REMOVED.into()); // after the stream ended: ignored
        assert!(matches!(
            rx.try_recv(),
            Err(mpsc::error::TryRecvError::Disconnected)
        ));
        assert!(matches!(&s.error, Some(CaptureError::Windows(e)) if e.code() == E_FAIL));
    }

    #[test]
    fn empty_frame_read_is_benign_real_errors_are_not() {
        assert!(is_benign_no_frame(&windows::core::Error::empty()));
        assert!(!is_benign_no_frame(&DXGI_ERROR_DEVICE_REMOVED.into()));
        assert!(!is_benign_no_frame(&E_FAIL.into()));
    }

    #[test]
    fn failure_after_stop_records_nothing() {
        let (mut s, _rx) = shared();
        s.tx = None; // stop() / item closed
        s.fail(E_FAIL.into());
        assert!(s.error.is_none());
    }

    fn ms(v: f64) -> Duration {
        Duration::from_secs_f64(v / 1000.0)
    }

    #[test]
    fn limiter_halves_60hz_to_30fps() {
        let mut l = FrameLimiter::new(30);
        let admitted = (0..120)
            .filter(|i| l.admit(ms(*i as f64 * 1000.0 / 60.0)))
            .count();
        assert_eq!(admitted, 60);
    }

    #[test]
    fn limiter_tolerates_jitter() {
        let mut l = FrameLimiter::new(30);
        // 60 Hz with frames alternately 1 ms early/late.
        let admitted = (0..120)
            .filter(|i| {
                l.admit(ms(*i as f64 * 1000.0 / 60.0
                    + if i % 2 == 0 { -1.0 } else { 1.0 }
                    + 1.0))
            })
            .count();
        assert_eq!(admitted, 60);
    }

    #[test]
    fn limiter_passes_slow_source_and_reanchors_after_gap() {
        let mut l = FrameLimiter::new(30);
        assert!(l.admit(ms(0.0)));
        assert!(l.admit(ms(100.0))); // slow source: every frame passes
        assert!(l.admit(ms(5000.0))); // long gap
        assert!(!l.admit(ms(5010.0))); // re-anchored, not bursting to catch up
        assert!(l.admit(ms(5034.0)));
    }

    #[test]
    fn limiter_zero_fps_is_one() {
        let mut l = FrameLimiter::new(0);
        assert!(l.admit(ms(0.0)));
        assert!(!l.admit(ms(500.0)));
        assert!(l.admit(ms(1000.0)));
    }

    #[test]
    fn primary_monitor_comes_first_rest_keep_order() {
        assert_eq!(
            primary_first(vec![("a", false), ("b", false), ("p", true), ("c", false)]),
            ["p", "a", "b", "c"]
        );
        assert_eq!(primary_first(vec![("p", true), ("a", false)]), ["p", "a"]);
        assert_eq!(primary_first::<&str>(vec![]), Vec::<&str>::new());
    }
}
