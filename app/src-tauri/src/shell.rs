//! The real backend (discovery, Windows credential store, capture -> encode -> AirPlay) and
//! the Tauri tray/window wiring. Needs a desktop session, the network and a GPU encoder, so
//! it is not unit-tested; `Controller` carries the logic.
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use std::time::Instant;

use lorikeet_airplay::{AirPlayError, PairError, Receiver};
use lorikeet_audio::PcmChunk;
use lorikeet_capture::{Capturer, Extension, Frame, Target};
use lorikeet_cli::{controller_id, mirror_notify, pick, NewSource, SendError, SendOptions, Video};
use lorikeet_encode::{Encoder, EncoderConfig};
use lorikeet_pairing::{CredentialStore, KeyringStore};
use serde::Serialize;
use tauri::image::Image;
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{
    Emitter, LogicalSize, Manager, PhysicalPosition, RunEvent, State, WebviewWindow, WindowEvent,
};
use tauri_plugin_dialog::DialogExt;
use tokio::sync::{mpsc, oneshot};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2_19, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW,
    COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
};
use windows::core::{w, HSTRING};
use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::Graphics::Direct3D11::ID3D11Device;
use windows::Win32::System::Registry::{
    RegDeleteKeyValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ,
};
use windows_core::Interface;

use crate::receive::{self, Receive, ReceiveStatus};
use crate::vdisplay;
use crate::{
    Backend, Controller, Fail, Job, Live, MirrorInfo, Pins, ReceiverDto, Settings, Source,
};

const DISCOVERY: Duration = Duration::from_secs(3);
/// Popup width in CSS pixels, as in tauri.conf.json.
const WIDTH: f64 = 360.0;

#[derive(Default)]
pub struct Real {
    found: Mutex<Vec<Receiver>>,
    pc: Arc<Mutex<PcSound>>,
}

/// The PC's own speakers while mirroring.
#[derive(Default)]
struct PcSound {
    /// The output whose sound is being captured; only that one may be muted.
    captured: Option<String>,
    /// Held while it is muted.
    muted: Option<lorikeet_audio::Muted>,
    /// Unplugged before they could be unmuted: tried again at the next change.
    stuck: Vec<lorikeet_audio::Muted>,
}

impl PcSound {
    fn set(&mut self, mute: bool) {
        self.stuck = std::mem::take(&mut self.stuck)
            .into_iter()
            .filter_map(|m| m.unmute().err())
            .collect();
        match &self.captured {
            Some(id) if mute => {
                if self.muted.is_none() {
                    self.muted = lorikeet_audio::mute_output(id);
                }
            }
            _ => self
                .stuck
                .extend(self.muted.take().and_then(|m| m.unmute().err())),
        }
    }

    /// The capture ended: a muted PC would now mean no sound anywhere.
    fn lost(&mut self) {
        self.captured = None;
        self.set(false);
    }
}

/// The receiver with exactly this device id. The GUI only ever passes ids it listed, so a
/// name or IP (which the CLI accepts) must not select a different device.
pub fn by_id(found: &[Receiver], id: &str) -> Option<Receiver> {
    let same: Vec<Receiver> = found
        .iter()
        .filter(|r| r.id.eq_ignore_ascii_case(id))
        .cloned()
        .collect();
    pick(&same, id)
}

impl Real {
    async fn lookup(&self, id: &str) -> Result<Receiver, String> {
        let cached = by_id(&self.found.lock().unwrap_or_else(|p| p.into_inner()), id);
        if let Some(r) = cached {
            return Ok(r);
        }
        let found = lorikeet_discovery::discover(DISCOVERY)
            .await
            .map_err(|e| format!("unknown:{e}"))?;
        by_id(&found, id).ok_or_else(|| "receiver_not_found".to_string())
    }
}

impl Backend for Real {
    async fn discover(&self) -> Vec<ReceiverDto> {
        let found = lorikeet_discovery::discover(DISCOVERY)
            .await
            .unwrap_or_default();
        let dtos = found
            .iter()
            .map(|r| ReceiverDto {
                id: r.id.clone(),
                name: r.name.clone(),
                model: r.model.clone(),
                paired: KeyringStore.load(&r.id).is_some(),
            })
            .collect();
        *self.found.lock().unwrap_or_else(|p| p.into_inner()) = found;
        dtos
    }

    fn paired(&self, id: &str) -> bool {
        KeyringStore.load(id).is_some()
    }

    async fn pair(&self, id: &str, pins: Pins) -> Result<(), Fail> {
        let r = self.lookup(id).await.map_err(Fail::Other)?;
        let store = KeyringStore;
        let res = lorikeet_airplay::pair(
            &r,
            &controller_id(),
            || {
                let pins = pins.clone();
                async move { pins.ask().await }
            },
            &store,
        )
        .await;
        match res {
            Ok(c) => {
                // Reaching here took the PIN shown on the TV, so this is a deliberate (re-)pair:
                // replace any stored entry (`save` refuses to overwrite an existing one).
                store.forget(&r.id);
                store.save(&c);
                if store.load(&r.id).is_none() {
                    return Err(Fail::Other("credentials_store_failed".into()));
                }
                Ok(())
            }
            Err(AirPlayError::Pairing(PairError::BadPin)) => Err(Fail::BadPin),
            Err(AirPlayError::Cancelled) => Err(Fail::Cancelled),
            Err(e) => Err(Fail::Other(format!("unknown:{e}"))),
        }
    }

    fn set_pc_muted(&self, muted: bool) {
        lock(&self.pc).set(muted);
    }

    async fn mirror(&self, id: &str, job: Job, stop: oneshot::Receiver<()>) -> Result<(), String> {
        let r = self.lookup(id).await?;
        let creds = KeyringStore.load(&r.id).ok_or("not_paired")?;
        let Job {
            source,
            settings,
            controls,
            live: mut changes,
            ready,
            info,
        } = job;
        let opts = SendOptions {
            fps: settings.fps,
            bitrate_kbps: settings.effective_kbps(),
            verbatim_alac: false,
        };
        // Every source is letterboxed into the same picture size on one GPU device. That is
        // what lets the source change without the receiver noticing.
        let (width, height) = settings.size();
        let encoder = Encoder::new(EncoderConfig {
            width,
            height,
            fps: opts.fps,
            bitrate_kbps: opts.bitrate_kbps,
        })
        .map_err(|e| format!("encoder_failed:{e}"))?;
        let device = encoder.device().clone();
        let mut cursor = settings.show_cursor;
        // A file waits for the session: nobody sees or hears it before that.
        let connected = Arc::new(AtomicBool::new(false));
        let paused = {
            let (controls, connected) = (controls.clone(), connected.clone());
            move || controls.paused() || !connected.load(Relaxed)
        };
        // The captured output; emptied if the capture ends.
        let heard = Arc::new(Mutex::new(None::<String>));
        let ready = {
            let (pc, heard) = (self.pc.clone(), heard.clone());
            move |receiver_takes_sound: bool| {
                connected.store(true, Relaxed);
                let captured = lock(&heard).clone().filter(|_| receiver_takes_sound);
                let hears = captured.is_some();
                lock(&pc).captured = captured;
                ready(hears)
            }
        };
        let o = open(&source, &settings, cursor, &device, paused.clone()).await?;
        info(o.info);
        let (sound_tx, audio) = mpsc::channel(64);
        let (file_sound, switched) = mpsc::channel(2);
        // No loopback: silence is sent.
        let system = lorikeet_audio::start_loopback_on().ok().map(|(rx, id)| {
            *lock(&heard) = Some(id);
            rx
        });
        let pc = self.pc.clone();
        tauri::async_runtime::spawn(mix(system, switched, sound_tx, move || {
            lock(&heard).take();
            lock(&pc).lost();
        }));
        let _ = file_sound.send(o.audio).await;
        let video = Video {
            encoder,
            first: o.first,
            frames: o.frames,
        };
        let current = Mutex::new((source, o.feed));
        let (src_tx, sources) = mpsc::channel(1);
        let live = lorikeet_cli::Live { controls, sources };
        let stop = async {
            let _ = stop.await;
        };
        let changes = async {
            while let Some(c) = changes.recv().await {
                match c {
                    Live::Cursor(on) => {
                        cursor = on;
                        if let Feed::Capture(c, _) = &lock(&current).1 {
                            c.set_cursor(on);
                        }
                    }
                    Live::Source(source, done) => {
                        let res =
                            match open(&source, &settings, cursor, &device, paused.clone()).await {
                                Ok(o) => {
                                    let (taken, was_taken) = oneshot::channel();
                                    let new = NewSource {
                                        first: o.first,
                                        frames: o.frames,
                                        taken,
                                    };
                                    if src_tx.send(new).await.is_ok() && was_taken.await.is_ok() {
                                        *lock(&current) = (source, o.feed); // stops the old capture
                                        info(o.info);
                                        let _ = file_sound.send(o.audio).await;
                                    }
                                    Ok(())
                                }
                                Err(e) => Err(e),
                            };
                        let _ = done.send(res);
                    }
                }
            }
            std::future::pending::<()>().await
        };
        let res = tokio::select! {
            r = mirror_notify(&r, &creds, video, Some(audio), opts, live, stop, ready) => r,
            () = changes => Ok(()), // never ends
        };
        res.map_err(|e| match e {
            SendError::AirPlay(AirPlayError::Pairing(PairError::NotPaired)) => {
                // The receiver forgot us: drop our copy so the next click asks for a PIN.
                KeyringStore.forget(&r.id);
                "not_paired".to_string()
            }
            SendError::AirPlay(AirPlayError::Pairing(PairError::Unauthenticated(_))) => {
                "not_paired".to_string()
            }
            SendError::CaptureEnded => match &*lock(&current) {
                (_, Feed::Capture(c, _)) if c.last_error().is_some() => {
                    format!("capture_failed:{}", c.last_error().expect("just checked"))
                }
                (Source::Window { .. }, _) => "window_closed".to_string(),
                _ => "display_disconnected".to_string(),
            },
            SendError::Disconnected(d) => format!("receiver_disconnected:{d}"),
            SendError::Encode(e) => format!("encoder_failed:{e}"),
            e => format!("unknown:{e}"),
        })
    }
}

/// Keeps a source delivering; dropping it stops the source.
enum Feed {
    /// With the virtual display's attachment, undone after the capture stops.
    Capture(Capturer, #[allow(dead_code)] Option<Extension>),
    /// Audio only: an open channel without frames. The pipeline then repeats the black first
    /// frame once a second, as it does for an idle desktop.
    Black(#[allow(dead_code)] mpsc::Sender<Frame>),
    /// A media file stops when its channels are dropped.
    File,
}

struct Opened {
    first: Frame,
    frames: mpsc::Receiver<Frame>,
    feed: Feed,
    info: MirrorInfo,
    /// Sound that replaces the system's (a media file).
    audio: Option<mpsc::Receiver<PcmChunk>>,
}

/// Passes on the system sound, or a file's while one is the source (`Some` from `switch`).
async fn mix(
    mut system: Option<mpsc::Receiver<PcmChunk>>,
    mut switch: mpsc::Receiver<Option<mpsc::Receiver<PcmChunk>>>,
    out: mpsc::Sender<PcmChunk>,
    system_lost: impl FnOnce(),
) {
    async fn next(rx: Option<&mut mpsc::Receiver<PcmChunk>>) -> Option<PcmChunk> {
        match rx {
            Some(rx) => rx.recv().await,
            None => std::future::pending().await,
        }
    }
    let mut system_lost = Some(system_lost);
    // Outer: a file is the source. Inner: it still has sound.
    let mut file: Option<Option<mpsc::Receiver<PcmChunk>>> = None;
    loop {
        let chunk = tokio::select! {
            new = switch.recv() => {
                let Some(new) = new else { return };
                file = new.map(Some);
                continue;
            }
            c = next(system.as_mut()) => {
                if c.is_none() {
                    system = None;
                    if let Some(lost) = system_lost.take() {
                        lost();
                    }
                }
                c.filter(|_| file.is_none())
            }
            c = next(file.as_mut().and_then(Option::as_mut)) => {
                if c.is_none() {
                    file = Some(None);
                }
                c
            }
        };
        if let Some(c) = chunk {
            if out.send(c).await.is_err() {
                return;
            }
        }
    }
}

async fn open(
    source: &Source,
    s: &Settings,
    cursor: bool,
    device: &ID3D11Device,
    paused: impl Fn() -> bool + Send + Sync + 'static,
) -> Result<Opened, String> {
    let info = |source, width, height| MirrorInfo {
        source,
        width,
        height,
        fps: s.fps,
        bitrate_kbps: s.effective_kbps(),
        paused: false,
    };
    let mut extension = None;
    let (target, label) = match source {
        Source::Extend => {
            extension = Some(lorikeet_capture::extend_desktop().ok_or("extend_failed")?);
            (
                Target::Monitor(virtual_monitor().await.ok_or("extend_failed")?),
                "Extended desktop".to_string(),
            )
        }
        Source::Audio => {
            let (w, h) = s.size();
            let first = Frame::black(device, w, h).map_err(|e| format!("capture_failed:{e}"))?;
            let (tx, frames) = mpsc::channel(1);
            return Ok(Opened {
                first,
                frames,
                feed: Feed::Black(tx),
                info: info("Audio only".into(), 0, 0),
                audio: None,
            });
        }
        Source::File { path } => {
            let path = std::path::Path::new(path);
            let mut player = lorikeet_capture::play(path, device, paused)
                .map_err(|e| format!("media_failed:{e}"))?;
            let first = tokio::time::timeout(Duration::from_secs(5), player.frames.recv())
                .await
                .ok()
                .flatten()
                .ok_or("media_failed:no picture")?;
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            return Ok(Opened {
                info: info(name.into_owned(), first.width, first.height),
                first,
                frames: player.frames,
                feed: Feed::File,
                audio: Some(player.audio),
            });
        }
        Source::Display { index } => (Target::Monitor(*index), format!("Display {}", index + 1)),
        Source::Window { id } => {
            let w = lorikeet_capture::window_list()
                .into_iter()
                .find(|w| w.hwnd == *id)
                .ok_or("window_closed")?;
            if w.minimized {
                return Err("window_minimized".into());
            }
            (Target::Window(*id), w.title)
        }
    };
    let (capturer, mut frames) = Capturer::start_on(target, s.fps, cursor, Some(device))
        .map_err(|e| format!("capture_failed:{e}"))?;
    let first = match tokio::time::timeout(Duration::from_secs(5), frames.recv()).await {
        Ok(Some(f)) => f,
        _ => return Err("capture_failed:no frame".into()),
    };
    Ok(Opened {
        info: info(label, first.width, first.height),
        first,
        frames,
        feed: Feed::Capture(capturer, extension),
        audio: None,
    })
}

/// The attached virtual display shows up a moment after Windows was told to add it.
async fn virtual_monitor() -> Option<usize> {
    for _ in 0..30 {
        let found = lorikeet_capture::monitor_list()
            .into_iter()
            .find(|m| m.virtual_display);
        if let Some(m) = found {
            return Some(m.index);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    None
}

/// Adds or removes the display driver; Windows asks for administrator rights.
#[tauri::command]
async fn set_display_driver(install: bool) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        vdisplay::elevated(if install {
            vdisplay::INSTALL
        } else {
            vdisplay::REMOVE
        })
    })
    .await
    .map_err(|e| format!("driver_failed:{e}"))?
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

type C = Controller<Real>;

/// Asks WebView2 to give memory back while the popup is hidden. A hint only: the page keeps
/// running, and an older runtime without the interface is left as it is.
fn low_memory(w: &WebviewWindow, low: bool) {
    let level = if low {
        COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW
    } else {
        COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL
    };
    let _ = w.with_webview(move |v| {
        // SAFETY: COM calls on the live webview, on the thread that owns it.
        let _ = unsafe {
            v.controller()
                .CoreWebView2()
                .and_then(|c| c.cast::<ICoreWebView2_19>())
                .and_then(|c| c.SetMemoryUsageTargetLevel(level))
        };
    });
}

fn open_popup(w: &WebviewWindow) {
    low_memory(w, false);
    let _ = w.show();
    let _ = w.set_focus();
}

fn hide_popup(w: &WebviewWindow) {
    let _ = w.hide();
    low_memory(w, true);
}

/// When the popup last hid because it lost focus: the click on the tray icon that caused it
/// must not re-open it.
static LAST_BLUR_HIDE: Mutex<Option<Instant>> = Mutex::new(None);

/// The file dialog takes the focus; the popup must stay.
static PICKING: AtomicBool = AtomicBool::new(false);

/// Asks for a media file; `None` when the dialog is dismissed.
#[tauri::command]
async fn pick_media(w: WebviewWindow) -> Option<String> {
    PICKING.store(true, Relaxed);
    let (tx, rx) = oneshot::channel();
    w.dialog()
        .file()
        .set_parent(&w)
        .add_filter(
            "Media",
            &[
                "mp4", "m4v", "mov", "mkv", "avi", "wmv", "webm", "mp3", "m4a", "wav", "flac",
            ],
        )
        .pick_file(move |f| {
            let _ = tx.send(f);
        });
    let file = rx.await.ok().flatten();
    PICKING.store(false, Relaxed);
    let _ = w.set_focus();
    Some(file?.into_path().ok()?.to_string_lossy().into_owned())
}

#[tauri::command]
async fn list_receivers(c: State<'_, C>) -> Result<Vec<ReceiverDto>, ()> {
    Ok(c.list_receivers().await)
}

#[tauri::command]
async fn start_mirror(c: State<'_, C>, id: String, pin: Option<String>) -> Result<(), String> {
    c.start_mirror(&id, pin).await
}

#[tauri::command]
async fn stop_mirror(c: State<'_, C>) -> Result<(), ()> {
    c.stop_mirror().await;
    Ok(())
}

#[tauri::command]
fn list_monitors() -> Vec<String> {
    (0..lorikeet_capture::monitor_count())
        .map(|i| {
            if i == 0 {
                "Monitor 1 (primary)".into()
            } else {
                format!("Monitor {}", i + 1)
            }
        })
        .collect()
}

#[derive(Serialize)]
struct DisplayDto {
    index: usize,
    width: u32,
    height: u32,
    primary: bool,
    virtual_display: bool,
}

#[derive(Serialize)]
struct WindowDto {
    id: isize,
    title: String,
    exe: String,
    minimized: bool,
}

#[derive(Serialize)]
struct Sources {
    displays: Vec<DisplayDto>,
    windows: Vec<WindowDto>,
    /// The selected one.
    current: Source,
    /// A virtual display driver is installed.
    extend_ready: bool,
}

#[tauri::command]
async fn list_sources(c: State<'_, C>) -> Result<Sources, ()> {
    Ok(Sources {
        displays: lorikeet_capture::monitor_list()
            .into_iter()
            .map(|m| DisplayDto {
                index: m.index,
                width: m.width,
                height: m.height,
                primary: m.primary,
                virtual_display: m.virtual_display,
            })
            .collect(),
        windows: lorikeet_capture::window_list()
            .into_iter()
            .map(|w| WindowDto {
                id: w.hwnd,
                title: w.title,
                exe: w.exe,
                minimized: w.minimized,
            })
            .collect(),
        current: c.source(),
        extend_ready: lorikeet_capture::extension_available(),
    })
}

#[tauri::command]
async fn set_source(c: State<'_, C>, source: Source) -> Result<(), String> {
    c.set_source(source).await
}

#[tauri::command]
async fn pause_mirror(c: State<'_, C>, paused: bool) -> Result<(), String> {
    c.pause_mirror(paused)
}

#[tauri::command]
async fn set_volume(c: State<'_, C>, volume: u8) -> Result<(), ()> {
    c.set_volume(volume);
    Ok(())
}

#[tauri::command]
async fn set_mute(c: State<'_, C>, muted: bool) -> Result<(), ()> {
    c.set_mute(muted);
    Ok(())
}

#[tauri::command]
fn get_settings(c: State<'_, C>) -> Settings {
    c.settings()
}

#[tauri::command]
async fn set_settings(
    app: tauri::AppHandle,
    c: State<'_, C>,
    settings: Settings,
) -> Result<Settings, String> {
    if settings.autostart != c.settings().autostart {
        set_autostart(settings.autostart).map_err(|e| format!("autostart_failed:{e}"))?;
    }
    let saved = c.set_settings(settings)?;
    receive::apply(&app).await;
    Ok(saved)
}

#[tauri::command]
fn receive_status(r: State<'_, Receive>) -> ReceiveStatus {
    r.status()
}

#[tauri::command]
fn receive_disconnect(r: State<'_, Receive>) {
    r.disconnect()
}

/// The viewer window subscribes to the video.
#[tauri::command]
fn watch_receiver(r: State<'_, Receive>, video: Channel<InvokeResponseBody>) {
    r.watch(video)
}

/// Adds or removes Lorikeet in the current user's `Run` key.
fn set_autostart(on: bool) -> Result<(), String> {
    let (key, name) = (
        w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run"),
        w!("Lorikeet"),
    );
    let res = if on {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let cmd = HSTRING::from(format!("\"{}\"", exe.display()));
        let bytes = (cmd.len() as u32 + 1) * 2; // UTF-16 with the terminating NUL
                                                // SAFETY: `cmd` is NUL-terminated UTF-16 of `bytes` bytes and outlives the call.
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key,
                name,
                REG_SZ.0,
                Some(cmd.as_ptr().cast()),
                bytes,
            )
        }
    } else {
        // SAFETY: plain call with static strings.
        match unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key, name) } {
            ERROR_FILE_NOT_FOUND => return Ok(()),
            r => r,
        }
    };
    res.ok().map_err(|e| e.message())
}

/// Fits the popup to its content (CSS pixels), growing upwards from the tray.
#[tauri::command]
async fn fit_height(w: WebviewWindow, height: f64) -> Result<(), ()> {
    let fit = || -> tauri::Result<()> {
        let scale = w.scale_factor()?;
        let screen = w
            .current_monitor()?
            .map_or(800.0, |m| f64::from(m.size().height) / scale);
        let (pos, old) = (w.outer_position()?, w.outer_size()?);
        w.set_size(LogicalSize::new(
            WIDTH,
            height.clamp(160.0, (screen - 80.0).max(160.0)),
        ))?;
        let grown = w.outer_size()?.height as i32 - old.height as i32;
        w.set_position(PhysicalPosition::new(pos.x, (pos.y - grown).max(0)))
    };
    let _ = fit(); // purely cosmetic: the content scrolls otherwise
    Ok(())
}

#[tauri::command]
fn set_monitor(c: State<'_, C>, index: usize) {
    c.set_monitor(index);
}

/// Tray tooltip and menu in the UI's language; English until the popup first loads.
#[tauri::command]
fn set_tray_labels(
    app: tauri::AppHandle,
    open: String,
    quit: String,
    tooltip: String,
) -> Result<(), String> {
    let set = || -> tauri::Result<()> {
        let Some(tray) = app.tray_by_id("main") else {
            return Ok(());
        };
        let open = MenuItem::with_id(&app, "open", open, true, None::<&str>)?;
        let quit = MenuItem::with_id(&app, "quit", quit, true, None::<&str>)?;
        tray.set_menu(Some(Menu::with_items(&app, &[&open, &quit])?))?;
        tray.set_tooltip(Some(tooltip))
    };
    set().map_err(|e| format!("unknown:{e}"))
}

#[tauri::command]
fn current_state(c: State<'_, C>) -> String {
    c.state()
}

pub fn run() {
    let idle = Image::from_bytes(include_bytes!("../icons/idle.png")).expect("idle icon");
    let active = Image::from_bytes(include_bytes!("../icons/active.png")).expect("active icon");
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            list_receivers,
            start_mirror,
            stop_mirror,
            list_monitors,
            set_monitor,
            list_sources,
            set_source,
            pick_media,
            set_display_driver,
            pause_mirror,
            set_volume,
            set_mute,
            get_settings,
            set_settings,
            fit_height,
            current_state,
            set_tray_labels,
            receive_status,
            receive_disconnect,
            watch_receiver
        ])
        .setup(move |app| {
            let h = app.handle().clone();
            let (i2, a2) = (idle.clone(), active);
            let h2 = h.clone();
            let file = app.path().app_config_dir()?.join("settings.json");
            let emit_state = move |s: &str| {
                let _ = h.emit("mirror-state", s);
                if let Some(t) = h.tray_by_id("main") {
                    let _ = t.set_icon(Some(if s == "streaming" {
                        a2.clone()
                    } else {
                        i2.clone()
                    }));
                }
            };
            app.manage(C::with_settings(
                Real::default(),
                Some(file),
                emit_state,
                move |i| {
                    let _ = h2.emit("mirror-info", i);
                },
            ));
            let open = MenuItem::with_id(app, "open", "Open Lorikeet", true, None::<&str>)?;
            app.manage(Receive::default());
            if app.state::<C>().settings().receive {
                let h = app.handle().clone();
                tauri::async_runtime::spawn(async move { receive::apply(&h).await });
            }
            let quit = MenuItem::with_id(app, "quit", "Quit Lorikeet", true, None::<&str>)?;
            TrayIconBuilder::with_id("main")
                .icon(idle)
                .tooltip("Lorikeet")
                .menu(&Menu::with_items(app, &[&open, &quit])?)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, e| {
                    if e.id() == "open" {
                        if let Some(w) = app.get_webview_window("main") {
                            open_popup(&w);
                        }
                    } else if e.id() == "quit" {
                        // TEARDOWN first so the TV does not hang on a frozen picture.
                        tauri::async_runtime::block_on(app.state::<C>().stop_mirror());
                        app.state::<Receive>().stop(); // says goodbye on mDNS
                        lorikeet_capture::release();
                        app.exit(0);
                    }
                })
                .on_tray_icon_event(|tray, e| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        rect,
                        ..
                    } = e
                    {
                        let Some(w) = tray.app_handle().get_webview_window("main") else {
                            return;
                        };
                        if w.is_visible().unwrap_or(false) {
                            hide_popup(&w);
                            return;
                        }
                        let blurred = LAST_BLUR_HIDE
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .is_some_and(|t| t.elapsed() < Duration::from_millis(250));
                        if blurred {
                            return;
                        }
                        // Above the tray icon, centred on it, kept on screen.
                        let scale = w.scale_factor().unwrap_or(1.0);
                        let (pos, size) = (
                            rect.position.to_physical::<f64>(scale),
                            rect.size.to_physical::<f64>(scale),
                        );
                        let win = w.outer_size().unwrap_or_default();
                        let x = (pos.x + size.width / 2.0 - f64::from(win.width) / 2.0).max(0.0);
                        let y = (pos.y - f64::from(win.height) - 8.0).max(0.0);
                        let _ = w.set_position(PhysicalPosition::new(x as i32, y as i32));
                        open_popup(&w);
                    }
                })
                .build(app)?;
            if let Some(w) = app.get_webview_window("main") {
                low_memory(&w, true); // starts hidden
                let w2 = w.clone();
                w.on_window_event(move |e| {
                    // Alt+F4 hides: closing would end the app without unmuting the PC.
                    if let WindowEvent::CloseRequested { api, .. } = e {
                        api.prevent_close();
                        hide_popup(&w2);
                    }
                    if let WindowEvent::Focused(false) = e {
                        if PICKING.load(Relaxed) || !w2.state::<C>().settings().auto_hide {
                            return;
                        }
                        *LAST_BLUR_HIDE.lock().unwrap_or_else(|p| p.into_inner()) =
                            Some(Instant::now());
                        hide_popup(&w2);
                    }
                });
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while running Lorikeet")
        .run(|app, e| {
            // Also Windows shutting down or signing out: give the PC its speakers back.
            if let RunEvent::Exit = e {
                tauri::async_runtime::block_on(app.state::<C>().stop_mirror());
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(v: i16) -> PcmChunk {
        PcmChunk {
            samples: vec![v; 2],
            pts: Duration::ZERO,
        }
    }

    #[tokio::test]
    async fn a_file_replaces_the_system_sound_until_another_source() {
        let (system, system_rx) = mpsc::channel(8);
        let (switch, switched) = mpsc::channel(1);
        let (out, mut heard) = mpsc::channel(8);
        tokio::spawn(mix(Some(system_rx), switched, out, || {}));
        // Lets the mixer handle what was sent before the next thing is.
        let settle = || tokio::time::sleep(Duration::from_millis(50));

        system.send(chunk(1)).await.unwrap();
        assert_eq!(heard.recv().await.unwrap().samples[0], 1);

        let (file, file_rx) = mpsc::channel(8);
        switch.send(Some(file_rx)).await.unwrap();
        settle().await;
        system.send(chunk(1)).await.unwrap();
        settle().await;
        file.send(chunk(2)).await.unwrap();
        assert_eq!(heard.recv().await.unwrap().samples[0], 2);

        // The file is over: quiet, not the system sound again.
        drop(file);
        system.send(chunk(1)).await.unwrap();
        settle().await;
        assert!(heard.try_recv().is_err());

        switch.send(None).await.unwrap();
        settle().await;
        system.send(chunk(3)).await.unwrap();
        assert_eq!(heard.recv().await.unwrap().samples[0], 3);
    }

    #[tokio::test]
    async fn a_lost_system_capture_is_reported() {
        let (system, system_rx) = mpsc::channel(1);
        let (_switch, switched) = mpsc::channel(1);
        let (out, _heard) = mpsc::channel(1);
        let (lost, told) = oneshot::channel();
        tokio::spawn(mix(Some(system_rx), switched, out, move || {
            let _ = lost.send(());
        }));
        drop(system);
        tokio::time::timeout(Duration::from_secs(1), told)
            .await
            .expect("told")
            .unwrap();
    }
}
