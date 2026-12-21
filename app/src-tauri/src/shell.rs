//! The real backend (discovery, Windows credential store, capture -> encode -> AirPlay) and
//! the Tauri tray/window wiring. Needs a desktop session, the network and a GPU encoder, so
//! it is not unit-tested; `Controller` carries the logic.
use std::sync::Mutex;
use std::time::Duration;
use std::time::Instant;

use lorikeet_airplay::{AirPlayError, PairError, Receiver};
use lorikeet_capture::{Capturer, Target};
use lorikeet_cli::{controller_id, fit_1080p, mirror_notify, pick, SendError, SendOptions, Video};
use lorikeet_encode::{Encoder, EncoderConfig};
use lorikeet_pairing::{CredentialStore, KeyringStore};
use tauri::image::Image;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Emitter, Manager, PhysicalPosition, State, WindowEvent};
use tokio::sync::oneshot;

use crate::{Backend, Controller, Fail, Pins, ReceiverDto};

const DISCOVERY: Duration = Duration::from_secs(3);
const FPS: u32 = 30;
const BITRATE_KBPS: u32 = 8000;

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
            .map_err(|e| format!("discovery failed: {e}"))?;
        by_id(&found, id).ok_or_else(|| "receiver not found".to_string())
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
                    return Err(Fail::Other(
                        "could not store credentials in Windows Credential Manager".into(),
                    ));
                }
                Ok(())
            }
            Err(AirPlayError::Pairing(PairError::BadPin)) => Err(Fail::BadPin),
            Err(AirPlayError::Cancelled) => Err(Fail::Cancelled),
            Err(e) => Err(Fail::Other(e.to_string())),
        }
    }

    async fn mirror(
        &self,
        id: &str,
        monitor: usize,
        ready: Box<dyn FnOnce() + Send>,
        stop: oneshot::Receiver<()>,
    ) -> Result<(), String> {
        let r = self.lookup(id).await?;
        let creds = KeyringStore.load(&r.id).ok_or("not paired")?;
        let opts = SendOptions {
            fps: FPS,
            bitrate_kbps: BITRATE_KBPS,
            verbatim_alac: false,
        };
        let (capturer, mut frames) = Capturer::start(Target::Monitor(monitor), opts.fps)
            .map_err(|e| format!("screen capture: {e}"))?;
        let first = match tokio::time::timeout(Duration::from_secs(5), frames.recv()).await {
            Ok(Some(f)) => f,
            _ => return Err("screen capture delivered no frame".into()),
        };
        let (width, height) = fit_1080p(first.width, first.height);
        let cfg = EncoderConfig {
            width,
            height,
            fps: opts.fps,
            bitrate_kbps: opts.bitrate_kbps,
        };
        let encoder = Encoder::with_device(cfg, capturer.device())
            .map_err(|e| format!("video encoder: {e}"))?;
        let audio = lorikeet_audio::start_loopback().ok(); // no loopback: silence is sent
        let res = mirror_notify(
            &r,
            &creds,
            Video {
                encoder,
                first,
                frames,
            },
            audio,
            opts,
            async {
                let _ = stop.await;
            },
            ready,
        )
        .await;
        drop(capturer);
        res.map_err(|e| match e {
            SendError::AirPlay(AirPlayError::Pairing(PairError::NotPaired)) => {
                // The receiver forgot us: drop our copy so the next click asks for a PIN.
                KeyringStore.forget(&r.id);
                "pairing no longer accepted; pair again".to_string()
            }
            SendError::AirPlay(AirPlayError::Pairing(PairError::Unauthenticated(_))) => {
                "pairing no longer accepted; pair again".to_string()
            }
            e => e.to_string(),
        })
    }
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

#[tauri::command]
fn set_monitor(c: State<'_, C>, index: usize) {
    c.set_monitor(index);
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
            current_state
        ])
        .setup(move |app| {
            let h = app.handle().clone();
            let (i2, a2) = (idle.clone(), active);
            app.manage(Controller::new(Real::default(), move |s| {
                let _ = h.emit("mirror-state", s);
                if let Some(t) = h.tray_by_id("main") {
                    let _ = t.set_icon(Some(if s == "streaming" {
                        a2.clone()
                    } else {
                        i2.clone()
                    }));
                }
            }));
            let quit = MenuItem::with_id(app, "quit", "Quit Lorikeet", true, None::<&str>)?;
            TrayIconBuilder::with_id("main")
                .icon(idle)
                .tooltip("Lorikeet")
                .menu(&Menu::with_items(app, &[&quit])?)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, e| {
                    if e.id() == "quit" {
                        // TEARDOWN first so the TV does not hang on a frozen picture.
                        tauri::async_runtime::block_on(app.state::<C>().stop_mirror());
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
