//! "Receive" switched on: the AirPlay server, its mDNS announcement and the viewer window.
//! The video goes to the viewer as H.264; WebView2 decodes it.
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use lorikeet_receiver::{advertise, serve, Advert, Event, Identity, Server};
use serde::Serialize;
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tokio::net::TcpListener;

use crate::shell::Real;
use crate::Controller;

const VIEWER: &str = "viewer";
/// Tauri's defaults, plus sound without a click in the viewer.
const BROWSER_ARGS: &str = "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --autoplay-policy=no-user-gesture-required";
/// Frames held while the viewer is still loading (about half a minute).
const BACKLOG: usize = 900;

/// First byte of every message to the viewer.
const CONFIG: u8 = 0;
const DELTA: u8 = 1;
const KEY: u8 = 2;
const RESET: u8 = 3;
/// Little-endian f32 samples, interleaved stereo at 44.1 kHz.
const AUDIO: u8 = 4;
/// One little-endian f32 gain.
const VOLUME: u8 = 5;

#[derive(Debug, Clone, Serialize)]
pub struct ReceiveStatus {
    /// What the iPhone shows under Screen Mirroring.
    pub name: String,
    pub device: Option<String>,
    pub error: Option<String>,
}

#[derive(Default)]
struct Inner {
    running: Option<(Server, Advert)>,
    device: Option<String>,
    error: Option<String>,
    viewer: Option<Channel<InvokeResponseBody>>,
    backlog: Vec<Vec<u8>>,
}

impl Inner {
    fn send(&mut self, tag: u8, data: &[u8]) {
        let message = [&[tag], data].concat();
        match &self.viewer {
            Some(v) => {
                let _ = v.send(InvokeResponseBody::Raw(message));
            }
            None if self.backlog.len() < BACKLOG => self.backlog.push(message),
            None => {}
        }
    }
}

#[derive(Default)]
pub struct Receive {
    inner: Mutex<Inner>,
    /// One `apply` at a time, so switching off cannot overtake a start in progress.
    switching: tokio::sync::Mutex<()>,
}

fn pc_name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Lorikeet".into())
}

impl Receive {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn status(&self) -> ReceiveStatus {
        let i = self.lock();
        ReceiveStatus {
            name: pc_name(),
            device: i.device.clone(),
            error: i.error.clone(),
        }
    }

    pub fn disconnect(&self) {
        if let Some((server, _)) = &self.lock().running {
            server.disconnect();
        }
    }

    pub fn stop(&self) {
        let running = self.lock().running.take();
        drop(running); // outside the lock: dropping may wait for the mDNS goodbye
    }

    pub fn watch(&self, viewer: Channel<InvokeResponseBody>) {
        let mut i = self.lock();
        for m in std::mem::take(&mut i.backlog) {
            let _ = viewer.send(InvokeResponseBody::Raw(m));
        }
        i.viewer = Some(viewer);
    }
}

fn publish(app: &AppHandle) {
    let _ = app.emit("receive-status", app.state::<Receive>().status());
}

fn on_event(app: &AppHandle, event: Event) {
    let state = app.state::<Receive>();
    let window = app.get_webview_window(VIEWER);
    match event {
        Event::Connected(name) => {
            state.lock().device = Some(name.clone());
            if let Some(w) = &window {
                let _ = w.set_title(&format!("{name} - Lorikeet"));
                let _ = w.show();
                let _ = w.set_focus();
            }
            publish(app);
        }
        Event::Config(avcc) => state.lock().send(CONFIG, &avcc),
        Event::Frame { keyframe, data } => {
            state.lock().send(if keyframe { KEY } else { DELTA }, &data)
        }
        // Sound that nobody can play yet is dropped, not saved up.
        Event::Audio(pcm) => {
            let bytes: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
            let mut i = state.lock();
            if i.viewer.is_some() {
                i.send(AUDIO, &bytes);
            }
        }
        Event::Volume(gain) => state.lock().send(VOLUME, &gain.to_le_bytes()),
        Event::Disconnected => {
            {
                let mut i = state.lock();
                i.device = None;
                i.backlog.clear();
                i.send(RESET, &[]);
            }
            if let Some(w) = &window {
                let _ = w.set_fullscreen(false);
                let _ = w.hide();
            }
            publish(app);
        }
    }
}

/// The key pair that makes this PC the same receiver after a restart.
fn seed(file: &Path) -> std::io::Result<[u8; 32]> {
    if let Some(s) = std::fs::read(file).ok().and_then(|b| b.try_into().ok()) {
        return Ok(s);
    }
    let s: [u8; 32] = rand::random();
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(file, s)?;
    Ok(s)
}

fn open_viewer(app: &AppHandle) -> tauri::Result<()> {
    if app.get_webview_window(VIEWER).is_some() {
        return Ok(());
    }
    // Created now, hidden, so it is ready when the first frame arrives.
    let w = WebviewWindowBuilder::new(app, VIEWER, WebviewUrl::App("index.html?viewer".into()))
        .title("Lorikeet")
        // Must equal the main window's (tauri.conf.json): one WebView2 environment.
        .additional_browser_args(BROWSER_ARGS)
        .inner_size(960.0, 600.0)
        .visible(false)
        .build()?;
    let app = app.clone();
    w.on_window_event(move |e| {
        if let WindowEvent::CloseRequested { api, .. } = e {
            api.prevent_close();
            app.state::<Receive>().disconnect();
            if let Some(w) = app.get_webview_window(VIEWER) {
                let _ = w.hide();
            }
        }
    });
    Ok(())
}

async fn start(app: &AppHandle) -> Result<(Server, Advert), String> {
    let dir = app.path().app_config_dir().map_err(|e| e.to_string())?;
    let seed = seed(&dir.join("receiver.key")).map_err(|e| e.to_string())?;
    let identity = Identity::new(&pc_name(), seed);
    let listener = TcpListener::bind("0.0.0.0:0")
        .await
        .map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    open_viewer(app).map_err(|e| e.to_string())?;
    let events = app.clone();
    let server = serve(listener, identity.clone(), move |e| on_event(&events, e));
    let advert = advertise(&identity, port).map_err(|e| e.to_string())?;
    Ok((server, advert))
}

/// Brings the receiver in line with the setting, as it is once it is our turn.
pub async fn apply(app: &AppHandle) {
    let state = app.state::<Receive>();
    let _turn = state.switching.lock().await;
    let on = app.state::<Controller<Real>>().settings().receive;
    let running = state.lock().running.is_some();
    if on && !running {
        let res = start(app).await;
        let mut i = state.lock();
        match res {
            Ok(r) => (i.running, i.error) = (Some(r), None),
            Err(e) => i.error = Some(format!("receive_failed:{e}")),
        }
    } else if !on {
        state.stop();
        {
            let mut i = state.lock();
            (i.device, i.error, i.viewer) = (None, None, None);
            i.backlog.clear();
        }
        if let Some(w) = app.get_webview_window(VIEWER) {
            let _ = w.destroy();
        }
    }
    publish(app);
}
