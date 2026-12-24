//! Lorikeet tray app. `Controller` is the whole command logic (state machine over a
//! [`Backend`]); `shell` wires it to the real network/capture stack and to Tauri.
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use lorikeet_cli::Controls;
use serde::Serialize;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

pub mod receive;
pub mod settings;
pub mod shell;
mod vdisplay;

pub use settings::{Settings, Source};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReceiverDto {
    pub id: String,
    pub name: String,
    pub model: String,
    pub paired: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Fail {
    BadPin,
    Cancelled,
    Other(String),
}

/// PINs typed in the popup. The pairing code awaits [`Pins::ask`] after the receiver shows its code.
#[derive(Clone)]
pub struct Pins {
    rx: Arc<tokio::sync::Mutex<mpsc::UnboundedReceiver<String>>>,
    on_ask: Arc<dyn Fn() + Send + Sync>,
}

impl Pins {
    /// The next PIN (state `needs-pin` while waiting); `None` when the attempt was cancelled.
    pub async fn ask(&self) -> Option<String> {
        let mut rx = self.rx.lock().await;
        if let Ok(p) = rx.try_recv() {
            return Some(p);
        }
        (self.on_ask)();
        rx.recv().await
    }
}

/// What is being shared (`mirror-info` event payload).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MirrorInfo {
    pub source: String,
    /// Size of the source; 0 for audio only.
    pub width: u32,
    pub height: u32,
    /// Configured targets, not measurements.
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub paused: bool,
}

/// A change to a running mirror.
pub enum Live {
    /// Share something else in the same session. On `Err` the old source stays.
    Source(Source, oneshot::Sender<Result<(), String>>),
    Cursor(bool),
}

/// One mirror run, for [`Backend::mirror`].
pub struct Job {
    pub source: Source,
    pub settings: Settings,
    /// Pause and volume, read continuously.
    pub controls: Arc<Controls>,
    pub live: mpsc::UnboundedReceiver<Live>,
    /// Call once streaming, saying whether the TV gets the PC's sound.
    pub ready: Box<dyn FnOnce(bool) + Send>,
    /// Call with every source that starts being shared.
    pub info: Arc<dyn Fn(MirrorInfo) + Send + Sync>,
}

/// What the commands need from the outside world; tests use fakes.
pub trait Backend: Send + Sync + 'static {
    fn discover(&self) -> impl Future<Output = Vec<ReceiverDto>> + Send;
    fn paired(&self, id: &str) -> bool;
    /// Pairs with `id` and stores the credentials only on success.
    fn pair(&self, id: &str, pins: Pins) -> impl Future<Output = Result<(), Fail>> + Send;
    /// Mirrors until `stop` fires (`Ok`) or the receiver or source goes away (`Err`).
    fn mirror(
        &self,
        id: &str,
        job: Job,
        stop: oneshot::Receiver<()>,
    ) -> impl Future<Output = Result<(), String>> + Send;
    /// Silences (or gives back) the PC's own speakers. Called only when the wish changes.
    fn set_pc_muted(&self, muted: bool);
}

struct Inner {
    /// The running mirror delivers the PC's sound to the TV.
    tv_hears: bool,
    /// The last `set_pc_muted` wish.
    pc_muted: bool,
    state: String,
    /// Bumped on every start/stop so a finished stale task cannot overwrite the state.
    gen: u64,
    source: Source,
    settings: Settings,
    info: Option<MirrorInfo>,
    live_tx: Option<mpsc::UnboundedSender<Live>>,
    /// Receiver id of the pairing waiting for a PIN.
    pending: String,
    pin_tx: Option<mpsc::UnboundedSender<String>>,
    stop_tx: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
}

enum Event {
    State(String),
    Info(MirrorInfo),
}

struct Shared<B> {
    backend: B,
    controls: Arc<Controls>,
    /// Where the settings live; `None` keeps them in memory.
    file: Option<PathBuf>,
    /// Events go to a forwarder thread that calls the `emit` callback, so a slow or blocked
    /// callback (tray icon on the main thread) can never hold up the state lock.
    events: std::sync::mpsc::Sender<Event>,
    inner: Mutex<Inner>,
}

impl<B: Backend> Shared<B> {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The PC is silent while the TV plays its sound. A media file has its own sound, so the
    /// PC is left to the user then.
    fn sync_pc(&self, i: &mut Inner) {
        let want = i.state == "streaming"
            && i.tv_hears
            && !self.controls.paused()
            && i.settings.share_audio
            && !matches!(i.source, Source::File { .. });
        if want != i.pc_muted {
            i.pc_muted = want;
            self.backend.set_pc_muted(want);
        }
    }

    fn set_locked(&self, i: &mut Inner, s: &str) {
        if i.state != s {
            i.state = s.to_string();
            let _ = self.events.send(Event::State(s.to_string()));
            if s != "streaming" {
                self.controls.set_paused(false);
            }
            self.sync_pc(i);
        }
    }

    fn emit_info(&self, i: &mut Inner, mut info: MirrorInfo) {
        info.paused = self.controls.paused();
        if i.info.as_ref() != Some(&info) {
            i.info = Some(info.clone());
            let _ = self.events.send(Event::Info(info));
        }
    }

    /// Replaces the settings, applies the live ones and stores them.
    fn apply(&self, i: &mut Inner, new: Settings) -> Result<(), String> {
        let new = new.sanitized();
        self.controls.set_gain(new.gain());
        if new.show_cursor != i.settings.show_cursor {
            if let Some(tx) = &i.live_tx {
                let _ = tx.send(Live::Cursor(new.show_cursor));
            }
        }
        let changed = new != i.settings;
        i.settings = new;
        self.sync_pc(i); // also after a source change that leaves the settings as they are
        if !changed {
            return Ok(());
        }
        match &self.file {
            Some(f) => i
                .settings
                .save(f)
                .map_err(|e| format!("settings_save_failed:{e}")),
            None => Ok(()),
        }
    }

    fn set_source(&self, i: &mut Inner, source: Source) {
        i.source = source.clone();
        let last_source = Some(source);
        let new = Settings {
            last_source,
            ..i.settings.clone()
        };
        let _ = self.apply(i, new); // the choice holds for this run even if it cannot be saved
    }

    fn set(&self, gen: u64, s: &str) {
        let mut i = self.lock();
        if i.gen == gen {
            self.set_locked(&mut i, s);
        }
    }
}

pub struct Controller<B> {
    s: Arc<Shared<B>>,
}

impl<B: Backend> Controller<B> {
    /// Failures travel as `code` or `code:detail`; the UI translates the code.
    /// `emit` is called with every new state (`mirror-state` event payload).
    pub fn new(backend: B, emit: impl Fn(&str) + Send + Sync + 'static) -> Self {
        Self::with_settings(backend, None, emit, |_| {})
    }

    /// [`Controller::new`] with settings kept in `file`; `emit_info` gets every `mirror-info`.
    pub fn with_settings(
        backend: B,
        file: Option<PathBuf>,
        emit: impl Fn(&str) + Send + Sync + 'static,
        emit_info: impl Fn(&MirrorInfo) + Send + Sync + 'static,
    ) -> Self {
        let settings = file.as_deref().map(Settings::load).unwrap_or_default();
        let controls = Arc::new(Controls::default());
        controls.set_gain(settings.gain());
        let inner = Inner {
            pc_muted: false,
            tv_hears: false,
            state: "idle".into(),
            gen: 0,
            source: settings
                .last_source
                .clone()
                .unwrap_or(Source::Display { index: 0 }),
            settings,
            info: None,
            live_tx: None,
            pending: String::new(),
            pin_tx: None,
            stop_tx: None,
            task: None,
        };
        let (events, rx) = std::sync::mpsc::channel::<Event>();
        std::thread::spawn(move || {
            rx.into_iter().for_each(|e| match e {
                Event::State(s) => emit(&s),
                Event::Info(i) => emit_info(&i),
            })
        });
        Controller {
            s: Arc::new(Shared {
                backend,
                controls,
                file,
                events,
                inner: Mutex::new(inner),
            }),
        }
    }

    pub fn backend(&self) -> &B {
        &self.s.backend
    }

    pub fn state(&self) -> String {
        self.s.lock().state.clone()
    }

    /// Selects a display for the next start; [`Controller::set_source`] also acts live.
    pub fn set_monitor(&self, index: usize) {
        let mut i = self.s.lock();
        self.s.set_source(&mut i, Source::Display { index });
    }

    pub fn source(&self) -> Source {
        self.s.lock().source.clone()
    }

    /// Selects what to share. A running mirror switches over within its session; if the new
    /// source cannot be captured, the old one stays and the reason is returned.
    pub async fn set_source(&self, source: Source) -> Result<(), String> {
        let (tx, rx) = oneshot::channel();
        {
            let mut i = self.s.lock();
            let sent = i
                .live_tx
                .as_ref()
                .is_some_and(|l| l.send(Live::Source(source.clone(), tx)).is_ok());
            if !sent {
                self.s.set_source(&mut i, source);
                return Ok(());
            }
        }
        // No answer: the mirror ended meanwhile, so the choice is for the next start.
        rx.await.unwrap_or(Ok(()))?;
        let mut i = self.s.lock();
        self.s.set_source(&mut i, source);
        Ok(())
    }

    /// Freezes or resumes the picture and sound without ending the session.
    pub fn pause_mirror(&self, on: bool) -> Result<(), String> {
        let mut i = self.s.lock();
        if i.state != "streaming" {
            return Err("not_mirroring".into());
        }
        self.s.controls.set_paused(on);
        self.s.sync_pc(&mut i);
        if let Some(info) = i.info.clone() {
            self.s.emit_info(&mut i, info);
        }
        Ok(())
    }

    pub fn set_volume(&self, volume: u8) {
        let mut i = self.s.lock();
        let new = Settings {
            volume,
            ..i.settings.clone()
        };
        let _ = self.s.apply(&mut i, new); // audible either way; a failed save only forgets it
    }

    pub fn set_mute(&self, muted: bool) {
        let mut i = self.s.lock();
        let new = Settings {
            muted,
            ..i.settings.clone()
        };
        let _ = self.s.apply(&mut i, new);
    }

    pub fn settings(&self) -> Settings {
        self.s.lock().settings.clone()
    }

    /// Audio sharing and the cursor change at once; quality, frame rate and bitrate with the
    /// next start. Volume, mute and the remembered choices have their own commands and are
    /// kept, so a stale copy from the UI cannot undo them. Returns the settings in force.
    pub fn set_settings(&self, new: Settings) -> Result<Settings, String> {
        let mut i = self.s.lock();
        let old = i.settings.clone();
        let new = Settings {
            volume: old.volume,
            muted: old.muted,
            last_source: old.last_source,
            last_device: old.last_device,
            ..new
        };
        self.s.apply(&mut i, new)?;
        Ok(i.settings.clone())
    }

    pub async fn list_receivers(&self) -> Vec<ReceiverDto> {
        self.s.backend.discover().await
    }

    /// Starts mirroring. Without stored credentials the state becomes `needs-pin`; call again
    /// with the PIN. Errors only when a mirror is already running.
    pub async fn start_mirror(&self, id: &str, pin: Option<String>) -> Result<(), String> {
        let s = self.s.clone();
        let mut i = s.lock();
        if i.state == "needs-pin" {
            if i.pending != id {
                return Err("pin_pending".into());
            }
            if let (Some(p), Some(tx)) = (pin, &i.pin_tx) {
                let _ = tx.send(p);
                s.set_locked(&mut i, "connecting");
            }
            return Ok(());
        }
        if i.state == "connecting" || i.state == "streaming" {
            return Err("already_mirroring".into());
        }
        i.gen += 1;
        let gen = i.gen;
        let last_device = Some(id.to_string());
        let new = Settings {
            last_device,
            ..i.settings.clone()
        };
        let _ = s.apply(&mut i, new);
        s.set_locked(&mut i, "connecting");
        let (tx, rx) = mpsc::unbounded_channel();
        if let Some(p) = pin {
            let _ = tx.send(p);
        }
        i.pending = id.to_string();
        i.pin_tx = Some(tx);
        i.stop_tx = None;
        let id = id.to_string();
        i.task = Some(tokio::spawn(run(s.clone(), gen, id, rx)));
        Ok(())
    }

    /// Ends the mirror (TEARDOWN when streaming) or cancels a pairing; the state is `idle` after.
    pub async fn stop_mirror(&self) {
        let (tx, task) = {
            let mut i = self.s.lock();
            i.gen += 1;
            i.pin_tx = None;
            i.live_tx = None;
            let s = &self.s;
            s.set_locked(&mut i, "idle");
            (i.stop_tx.take(), i.task.take())
        };
        let Some(mut task) = task else { return };
        match tx {
            Some(tx) => {
                let _ = tx.send(());
                if tokio::time::timeout(Duration::from_secs(3), &mut task)
                    .await
                    .is_err()
                {
                    task.abort();
                }
            }
            None => task.abort(),
        }
    }
}

async fn run<B: Backend>(
    s: Arc<Shared<B>>,
    gen: u64,
    id: String,
    rx: mpsc::UnboundedReceiver<String>,
) {
    if !s.backend.paired(&id) {
        let s2 = s.clone();
        let pins = Pins {
            rx: Arc::new(tokio::sync::Mutex::new(rx)),
            on_ask: Arc::new(move || s2.set(gen, "needs-pin")),
        };
        match s.backend.pair(&id, pins).await {
            Ok(()) => s.set(gen, "connecting"),
            Err(Fail::BadPin) => return s.set(gen, "error:wrong_pin"),
            Err(Fail::Cancelled) => return s.set(gen, "idle"),
            Err(Fail::Other(m)) => return s.set(gen, &format!("error:{m}")),
        }
    }
    let (stop_tx, stop_rx) = oneshot::channel();
    let (live_tx, live) = mpsc::unbounded_channel();
    let (s2, s3) = (s.clone(), s.clone());
    let job = {
        let mut i = s.lock();
        if i.gen != gen {
            return;
        }
        i.pin_tx = None;
        i.stop_tx = Some(stop_tx);
        i.live_tx = Some(live_tx);
        i.info = None;
        Job {
            source: i.source.clone(),
            settings: i.settings.clone(),
            controls: s.controls.clone(),
            live,
            ready: Box::new(move |hears| {
                let mut i = s2.lock();
                if i.gen == gen {
                    i.tv_hears = hears;
                    s2.set_locked(&mut i, "streaming");
                }
            }),
            info: Arc::new(move |info| {
                let mut i = s3.lock();
                if i.gen == gen {
                    s3.emit_info(&mut i, info);
                }
            }),
        }
    };
    let res = s.backend.mirror(&id, job, stop_rx).await;
    let mut i = s.lock();
    if i.gen != gen {
        return;
    }
    i.live_tx = None;
    match res {
        Ok(()) => s.set_locked(&mut i, "idle"),
        Err(m) => s.set_locked(&mut i, &format!("error:{m}")),
    }
}

/// The elevated half of the display driver commands; `None` for any other argument.
pub fn driver_command(arg: &str) -> Option<i32> {
    [vdisplay::INSTALL, vdisplay::REMOVE]
        .contains(&arg)
        .then(|| i32::from(vdisplay::run(arg).is_err()))
}
