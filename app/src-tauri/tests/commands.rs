//! Controller behaviour against a fake backend: no GPU, network, window or Tauri runtime.
use std::sync::{Arc, Mutex};
use std::time::Duration;

use app_lib::{Backend, Controller, Fail, Pins, ReceiverDto};
use tokio::sync::oneshot;

#[derive(Default)]
struct Fake {
    paired: Mutex<bool>,
    /// The mirror ends by itself after this long (receiver vanishing).
    vanish_after: Option<Duration>,
}

impl Backend for Fake {
    async fn discover(&self) -> Vec<ReceiverDto> {
        vec![ReceiverDto { id: "AA".into(), name: "TV".into(), model: "AppleTV".into(), paired: *self.paired.lock().unwrap() }]
    }
    fn paired(&self, _id: &str) -> bool {
        *self.paired.lock().unwrap()
    }
    async fn pair(&self, _id: &str, pins: Pins) -> Result<(), Fail> {
        match pins.ask().await.as_deref() {
            Some("1234") => {
                *self.paired.lock().unwrap() = true;
                Ok(())
            }
            Some(_) => Err(Fail::BadPin),
            None => Err(Fail::Cancelled),
        }
    }
    async fn mirror(&self, _id: &str, _monitor: usize, ready: Box<dyn FnOnce() + Send>, stop: oneshot::Receiver<()>) -> Result<(), String> {
        ready();
        tokio::select! {
            _ = stop => Ok(()),
            _ = tokio::time::sleep(self.vanish_after.unwrap_or(Duration::from_secs(3600))) => Err("receiver disconnected".into()),
        }
    }
}

type Log = Arc<Mutex<Vec<String>>>;

fn ctl(fake: Fake) -> (Controller<Fake>, Log) {
    let log: Log = Default::default();
    let l = log.clone();
    (Controller::new(fake, move |s| l.lock().unwrap().push(s.to_string())), log)
}

async fn wait(c: &Controller<Fake>, want: &str) {
    for _ in 0..200 {
        if c.state() == want {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("state stuck at {:?}, wanted {want:?}", c.state());
}

#[tokio::test]
async fn unpaired_start_asks_for_pin_then_streams() {
    let (c, log) = ctl(Fake::default());
    assert_eq!(c.state(), "idle");
    c.start_mirror("AA", None).await.unwrap();
    wait(&c, "needs-pin").await;
    c.start_mirror("AA", Some("1234".into())).await.unwrap();
    wait(&c, "streaming").await;
    assert_eq!(*log.lock().unwrap(), ["connecting", "needs-pin", "connecting", "streaming"]);
}

#[tokio::test]
async fn wrong_pin_is_an_error_and_retry_works() {
    let (c, _) = ctl(Fake::default());
    c.start_mirror("AA", None).await.unwrap();
    wait(&c, "needs-pin").await;
    c.start_mirror("AA", Some("0000".into())).await.unwrap();
    wait(&c, "error:Wrong PIN").await;
    assert!(!c.backend().paired("AA"), "nothing stored");
    c.start_mirror("AA", None).await.unwrap();
    wait(&c, "needs-pin").await;
    c.start_mirror("AA", Some("1234".into())).await.unwrap();
    wait(&c, "streaming").await;
}

#[tokio::test]
async fn paired_receiver_streams_without_pin_and_stop_returns_idle() {
    let (c, _) = ctl(Fake { paired: Mutex::new(true), ..Fake::default() });
    c.start_mirror("AA", None).await.unwrap();
    wait(&c, "streaming").await;
    assert!(c.start_mirror("AA", None).await.is_err(), "already mirroring");
    c.stop_mirror().await;
    assert_eq!(c.state(), "idle");
    c.start_mirror("AA", None).await.unwrap();
    wait(&c, "streaming").await;
    c.stop_mirror().await;
    assert_eq!(c.state(), "idle");
}

#[tokio::test]
async fn stop_while_waiting_for_pin_is_idle() {
    let (c, _) = ctl(Fake::default());
    c.start_mirror("AA", None).await.unwrap();
    wait(&c, "needs-pin").await;
    c.stop_mirror().await;
    assert_eq!(c.state(), "idle");
}

#[tokio::test]
async fn vanishing_receiver_becomes_an_error() {
    let (c, _) = ctl(Fake { paired: Mutex::new(true), vanish_after: Some(Duration::from_millis(100)), ..Fake::default() });
    c.start_mirror("AA", None).await.unwrap();
    wait(&c, "error:receiver disconnected").await;
}

#[tokio::test]
async fn lists_receivers() {
    let (c, _) = ctl(Fake::default());
    assert_eq!(c.list_receivers().await[0].name, "TV");
}
