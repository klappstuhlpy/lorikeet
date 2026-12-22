//! The real backend (discovery, Windows credential store, capture -> encode -> AirPlay) and
//! the Tauri tray/window wiring. Needs a desktop session, the network and a GPU encoder, so
//! it is not unit-tested; `Controller` carries the logic.
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use std::time::Instant;

use lorikeet_airplay::{AirPlayError, PairError, Receiver};
use lorikeet_capture::{Capturer, Frame, Target};
use lorikeet_cli::{controller_id, mirror_notify, pick, NewSource, SendError, SendOptions, Video};
use lorikeet_encode::{Encoder, EncoderConfig};
use lorikeet_pairing::{CredentialStore, KeyringStore};
use serde::Serialize;
use tauri::image::Image;
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Emitter, LogicalSize, Manager, PhysicalPosition, State, WebviewWindow, WindowEvent};
use tokio::sync::{mpsc, oneshot};
use windows::core::{w, HSTRING};
use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::Graphics::Direct3D11::ID3D11Device;
use windows::Win32::System::Registry::{
    RegDeleteKeyValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ,
};

use crate::receive::{self, Receive, ReceiveStatus};
use crate::{
    Backend, Controller, Fail, Job, Live, MirrorInfo, Pins, ReceiverDto, Settings, Source,
};

const DISCOVERY: Duration = Duration::from_secs(3);
/// Popup width in CSS pixels, as in tauri.conf.json.
const WIDTH: f64 = 360.0;

#[derive(Default)]
pub struct Real {
    found: Mutex<Vec<Receiver>>,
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
        let o = open(&source, &settings, cursor, &device).await?;
        info(o.info);
        let video = Video {
            encoder,
            first: o.first,
            frames: o.frames,
        };
        let current = Mutex::new((source, o.feed));
        let (src_tx, sources) = mpsc::channel(1);
        let audio = lorikeet_audio::start_loopback().ok(); // no loopback: silence is sent
        let live = lorikeet_cli::Live { controls, sources };
        let stop = async {
            let _ = stop.await;
        };
        let changes = async {
            while let Some(c) = changes.recv().await {
                match c {
                    Live::Cursor(on) => {
                        cursor = on;
                        if let Feed::Capture(c) = &lock(&current).1 {
                            c.set_cursor(on);
                        }
                    }
                    Live::Source(source, done) => {
                        let res = match open(&source, &settings, cursor, &device).await {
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
            r = mirror_notify(&r, &creds, video, audio, opts, live, stop, ready) => r,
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
                (_, Feed::Capture(c)) if c.last_error().is_some() => {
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
    Capture(Capturer),
    /// Audio only: an open channel without frames. The pipeline then repeats the black first
    /// frame once a second, as it does for an idle desktop.
    Black(#[allow(dead_code)] mpsc::Sender<Frame>),
}

struct Opened {
    first: Frame,
    frames: mpsc::Receiver<Frame>,
    feed: Feed,
    info: MirrorInfo,
}

async fn open(
    source: &Source,
    s: &Settings,
    cursor: bool,
    device: &ID3D11Device,
) -> Result<Opened, String> {
    let info = |source, width, height| MirrorInfo {
        source,
        width,
        height,
        fps: s.fps,
        bitrate_kbps: s.effective_kbps(),
        paused: false,
    };
    let (target, label) = match source {
        Source::Audio => {
            let (w, h) = s.size();
            let first = Frame::black(device, w, h).map_err(|e| format!("capture_failed:{e}"))?;
            let (tx, frames) = mpsc::channel(1);
            return Ok(Opened {
                first,
                frames,
                feed: Feed::Black(tx),
                info: info("Audio only".into(), 0, 0),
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
        feed: Feed::Capture(capturer),
    })
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

type C = Controller<Real>;

/// When the popup last hid because it lost focus: the click on the tray icon that caused it
/// must not re-open it.
static LAST_BLUR_HIDE: Mutex<Option<Instant>> = Mutex::new(None);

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
    receive::apply(&app, saved.receive).await;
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
        .invoke_handler(tauri::generate_handler![
            list_receivers,
            start_mirror,
            stop_mirror,
            list_monitors,
            set_monitor,
            list_sources,
            set_source,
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
                tauri::async_runtime::spawn(async move { receive::apply(&h, true).await });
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
                            let _ = w.show();
                            let _ = w.set_focus();
                        }
                    } else if e.id() == "quit" {
                        // TEARDOWN first so the TV does not hang on a frozen picture.
                        tauri::async_runtime::block_on(app.state::<C>().stop_mirror());
                        app.state::<Receive>().stop(); // says goodbye on mDNS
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
                            let _ = w.hide();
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
                        let _ = w.show();
                        let _ = w.set_focus();
                    }
                })
                .build(app)?;
            if let Some(w) = app.get_webview_window("main") {
                let w2 = w.clone();
                w.on_window_event(move |e| {
                    if let WindowEvent::Focused(false) = e {
                        if !w2.state::<C>().settings().auto_hide {
                            return;
                        }
                        *LAST_BLUR_HIDE.lock().unwrap_or_else(|p| p.into_inner()) =
                            Some(Instant::now());
                        let _ = w2.hide();
                    }
                });
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running Lorikeet");
}
