//! Lorikeet tray app. `Controller` is the whole command logic (state machine over a
//! [`Backend`]); `shell` wires it to the real network/capture stack and to Tauri.
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde::Serialize;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

pub mod shell;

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

/// What the commands need from the outside world; tests use fakes.
pub trait Backend: Send + Sync + 'static {
    fn discover(&self) -> impl Future<Output = Vec<ReceiverDto>> + Send;
    fn paired(&self, id: &str) -> bool;
    /// Pairs with `id` and stores the credentials only on success.
    fn pair(&self, id: &str, pins: Pins) -> impl Future<Output = Result<(), Fail>> + Send;
    /// Mirrors until `stop` fires (`Ok`) or the receiver goes away (`Err`); `ready` once streaming.
    fn mirror(
        &self,
        id: &str,
        monitor: usize,
        ready: Box<dyn FnOnce() + Send>,
        stop: oneshot::Receiver<()>,
    ) -> impl Future<Output = Result<(), String>> + Send;
}

struct Inner {
    state: String,
    /// Bumped on every start/stop so a finished stale task cannot overwrite the state.
    gen: u64,
    monitor: usize,
    /// Receiver id of the pairing waiting for a PIN.
    pending: String,
    pin_tx: Option<mpsc::UnboundedSender<String>>,
    stop_tx: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
}

struct Shared<B> {
    backend: B,
    /// States go to a forwarder thread that calls the `emit` callback, so a slow or blocked
    /// callback (tray icon on the main thread) can never hold up the state lock.
    events: std::sync::mpsc::Sender<String>,
    inner: Mutex<Inner>,
}

impl<B> Shared<B> {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn set_locked(&self, i: &mut Inner, s: &str) {
        if i.state != s {
            i.state = s.to_string();
            let _ = self.events.send(s.to_string());
        }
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
    /// `emit` is called with every new state (`mirror-state` event payload).
    pub fn new(backend: B, emit: impl Fn(&str) + Send + Sync + 'static) -> Self {
        let inner = Inner {
            state: "idle".into(),
            gen: 0,
            monitor: 0,
            pending: String::new(),
            pin_tx: None,
            stop_tx: None,
            task: None,
        };
        let (events, rx) = std::sync::mpsc::channel::<String>();
        std::thread::spawn(move || rx.into_iter().for_each(|s| emit(&s)));
        Controller {
            s: Arc::new(Shared {
                backend,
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

    pub fn set_monitor(&self, monitor: usize) {
        self.s.lock().monitor = monitor;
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
                return Err("another device is waiting for its PIN".into());
            }
            if let (Some(p), Some(tx)) = (pin, &i.pin_tx) {
                let _ = tx.send(p);
                s.set_locked(&mut i, "connecting");
            }
            return Ok(());
        }
        if i.state == "connecting" || i.state == "streaming" {
            return Err("already mirroring".into());
        }
        i.gen += 1;
        let gen = i.gen;
        let monitor = i.monitor;
        s.set_locked(&mut i, "connecting");
        let (tx, rx) = mpsc::unbounded_channel();
        if let Some(p) = pin {
            let _ = tx.send(p);
        }
        i.pending = id.to_string();
        i.pin_tx = Some(tx);
        i.stop_tx = None;
        let id = id.to_string();
        i.task = Some(tokio::spawn(run(s.clone(), gen, id, monitor, rx)));
        Ok(())
    }

    /// Ends the mirror (TEARDOWN when streaming) or cancels a pairing; the state is `idle` after.
    pub async fn stop_mirror(&self) {
        let (tx, task) = {
            let mut i = self.s.lock();
            i.gen += 1;
            i.pin_tx = None;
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
    monitor: usize,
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
            Err(Fail::BadPin) => return s.set(gen, "error:Wrong PIN"),
            Err(Fail::Cancelled) => return s.set(gen, "idle"),
            Err(Fail::Other(m)) => return s.set(gen, &format!("error:{m}")),
        }
    }
    let (stop_tx, stop_rx) = oneshot::channel();
    {
        let mut i = s.lock();
        if i.gen != gen {
            return;
        }
        i.pin_tx = None;
        i.stop_tx = Some(stop_tx);
    }
    let s2 = s.clone();
    let ready = Box::new(move || s2.set(gen, "streaming"));
    match s.backend.mirror(&id, monitor, ready, stop_rx).await {
        Ok(()) => s.set(gen, "idle"),
        Err(m) => s.set(gen, &format!("error:{m}")),
    }
}
