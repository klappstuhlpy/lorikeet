//! Controller behaviour against a fake backend: no GPU, network, window or Tauri runtime.
use std::sync::{Arc, Mutex};
use std::time::Duration;

use app_lib::settings::{Quality, Theme};
use app_lib::{
    Backend, Controller, Fail, Job, Live, MirrorInfo, Pins, ReceiverDto, Settings, Source,
};
use lorikeet_cli::Controls;
use tokio::sync::oneshot;

#[derive(Default)]
struct Fake {
    paired: Mutex<bool>,
    /// The mirror ends by itself after this long (receiver vanishing).
    vanish_after: Option<Duration>,
    /// The first PIN is refused with a fresh code request (HKP fallback): ask again.
    ask_twice: bool,
    /// What the mirror was told, in order.
    seen: Arc<Mutex<Vec<String>>>,
    controls: Mutex<Option<Arc<Controls>>>,
    /// Every `set_pc_muted` call.
    pc: Arc<Mutex<Vec<bool>>>,
    /// The TV gets no sound (old receiver, or the PC sound cannot be captured).
    deaf: bool,
}

impl Backend for Fake {
    fn set_pc_muted(&self, muted: bool) {
        self.pc.lock().unwrap().push(muted);
    }
    async fn discover(&self) -> Vec<ReceiverDto> {
        vec![ReceiverDto {
            id: "AA".into(),
            name: "TV".into(),
            model: "AppleTV".into(),
            paired: *self.paired.lock().unwrap(),
        }]
    }
    fn paired(&self, _id: &str) -> bool {
        *self.paired.lock().unwrap()
    }
    async fn pair(&self, _id: &str, pins: Pins) -> Result<(), Fail> {
        if self.ask_twice {
            pins.ask().await;
        }
        match pins.ask().await.as_deref() {
            Some("1234") => {
                *self.paired.lock().unwrap() = true;
                Ok(())
            }
            Some(_) => Err(Fail::BadPin),
            None => Err(Fail::Cancelled),
        }
    }
    async fn mirror(
        &self,
        _id: &str,
        mut job: Job,
        mut stop: oneshot::Receiver<()>,
    ) -> Result<(), String> {
        let info = |s: &Source| {
            (job.info)(MirrorInfo {
                source: format!("{s:?}"),
                width: 0,
                height: 0,
                fps: job.settings.fps,
                bitrate_kbps: job.settings.effective_kbps(),
                paused: false,
            })
        };
        self.seen
            .lock()
            .unwrap()
            .push(format!("start {:?}", job.source));
        *self.controls.lock().unwrap() = Some(job.controls.clone());
        info(&job.source);
        (job.ready)(!self.deaf);
        let end = tokio::time::sleep(self.vanish_after.unwrap_or(Duration::from_secs(3600)));
        tokio::pin!(end);
        loop {
            tokio::select! {
                _ = &mut stop => return Ok(()),
                _ = &mut end => return Err("receiver_disconnected".into()),
                Some(l) = job.live.recv() => match l {
                    Live::Source(Source::Window { id: 666 }, done) => {
                        let _ = done.send(Err("window_closed".into()));
                    }
                    Live::Source(s, done) => {
                        self.seen.lock().unwrap().push(format!("switch {s:?}"));
                        info(&s);
                        let _ = done.send(Ok(()));
                    }
                    Live::Cursor(on) => self.seen.lock().unwrap().push(format!("cursor {on}")),
                },
            }
        }
    }
}

type Log = Arc<Mutex<Vec<String>>>;

fn ctl(fake: Fake) -> (Controller<Fake>, Log) {
    let log: Log = Default::default();
    let l = log.clone();
    (
        Controller::new(fake, move |s| l.lock().unwrap().push(s.to_string())),
        log,
    )
}

async fn wait_log(log: &Log, n: usize) {
    for _ in 0..200 {
        if log.lock().unwrap().len() >= n {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("only {:?}", log.lock().unwrap());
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
    wait_log(&log, 4).await; // events are forwarded on their own thread
    assert_eq!(
        *log.lock().unwrap(),
        ["connecting", "needs-pin", "connecting", "streaming"]
    );
}

#[tokio::test]
async fn wrong_pin_is_an_error_and_retry_works() {
    let (c, _) = ctl(Fake::default());
    c.start_mirror("AA", None).await.unwrap();
    wait(&c, "needs-pin").await;
    c.start_mirror("AA", Some("0000".into())).await.unwrap();
    wait(&c, "error:wrong_pin").await;
    assert!(!c.backend().paired("AA"), "nothing stored");
    c.start_mirror("AA", None).await.unwrap();
    wait(&c, "needs-pin").await;
    c.start_mirror("AA", Some("1234".into())).await.unwrap();
    wait(&c, "streaming").await;
}

#[tokio::test]
async fn paired_receiver_streams_without_pin_and_stop_returns_idle() {
    let (c, _) = ctl(Fake {
        paired: Mutex::new(true),
        ..Fake::default()
    });
    c.start_mirror("AA", None).await.unwrap();
    wait(&c, "streaming").await;
    assert!(
        c.start_mirror("AA", None).await.is_err(),
        "already mirroring"
    );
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
    let (c, _) = ctl(Fake {
        paired: Mutex::new(true),
        vanish_after: Some(Duration::from_millis(100)),
        ..Fake::default()
    });
    c.start_mirror("AA", None).await.unwrap();
    wait(&c, "error:receiver_disconnected").await;
}

#[tokio::test]
async fn lists_receivers() {
    let (c, _) = ctl(Fake::default());
    assert_eq!(c.list_receivers().await[0].name, "TV");
}

#[tokio::test]
async fn second_pin_request_in_one_attempt_emits_needs_pin_again() {
    let (c, log) = ctl(Fake {
        ask_twice: true,
        ..Fake::default()
    });
    c.start_mirror("AA", None).await.unwrap();
    wait(&c, "needs-pin").await;
    c.start_mirror("AA", Some("9999".into())).await.unwrap();
    wait_log(&log, 4).await;
    assert_eq!(
        *log.lock().unwrap(),
        ["connecting", "needs-pin", "connecting", "needs-pin"]
    );
    c.start_mirror("AA", Some("1234".into())).await.unwrap();
    wait(&c, "streaming").await;
}

#[tokio::test]
async fn pin_for_another_device_is_refused() {
    let (c, _) = ctl(Fake::default());
    c.start_mirror("AA", None).await.unwrap();
    wait(&c, "needs-pin").await;
    assert!(c.start_mirror("BB", Some("1234".into())).await.is_err());
    assert_eq!(c.state(), "needs-pin");
}

/// The emit callback (tray icon on the main thread) may block; stop must not wait for it.
#[tokio::test]
async fn blocked_emit_does_not_block_stop() {
    let gate = Arc::new(std::sync::Barrier::new(2));
    let g = gate.clone();
    let c = Controller::new(
        Fake {
            paired: Mutex::new(true),
            ..Fake::default()
        },
        move |s| {
            if s == "streaming" {
                g.wait(); // blocks until the test releases it
            }
        },
    );
    c.start_mirror("AA", None).await.unwrap();
    wait(&c, "streaming").await;
    tokio::time::timeout(Duration::from_secs(5), c.stop_mirror())
        .await
        .expect("stop_mirror hung behind a blocked emit");
    assert_eq!(c.state(), "idle");
    gate.wait();
}

#[test]
fn gui_lookup_matches_device_id_only() {
    use lorikeet_discovery::Receiver;
    let rx = |name: &str, id: &str, ip: &str| Receiver {
        id: id.into(),
        name: name.into(),
        model: "m".into(),
        addrs: vec![ip.parse().unwrap()],
        port: 7000,
        features: 0,
        requires_pin: true,
    };
    let found = [rx("BB", "AA", "10.0.0.1"), rx("TV", "BB", "10.0.0.2")];
    assert_eq!(
        app_lib::shell::by_id(&found, "bb").unwrap().addrs[0].to_string(),
        "10.0.0.2"
    );
    assert!(app_lib::shell::by_id(&found, "10.0.0.1").is_none());
    assert!(app_lib::shell::by_id(&found, "TV").is_none());
}

fn paired() -> Fake {
    Fake {
        paired: Mutex::new(true),
        ..Fake::default()
    }
}

type Infos = Arc<Mutex<Vec<MirrorInfo>>>;

fn ctl_info(fake: Fake) -> (Controller<Fake>, Infos) {
    let infos: Infos = Default::default();
    let l = infos.clone();
    let c = Controller::with_settings(
        fake,
        None,
        |_| {},
        move |i| l.lock().unwrap().push(i.clone()),
    );
    (c, infos)
}

async fn wait_info(infos: &Infos, n: usize) -> MirrorInfo {
    for _ in 0..200 {
        if let Some(i) = infos.lock().unwrap().get(n - 1) {
            return i.clone();
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("only {:?}", infos.lock().unwrap());
}

#[tokio::test]
async fn pause_needs_a_mirror_and_ends_with_it() {
    let (c, infos) = ctl_info(paired());
    assert!(c.pause_mirror(true).is_err());
    c.start_mirror("AA", None).await.unwrap();
    wait(&c, "streaming").await;
    assert!(!wait_info(&infos, 1).await.paused);
    c.pause_mirror(true).unwrap();
    assert!(wait_info(&infos, 2).await.paused);
    let controls = c.backend().controls.lock().unwrap().clone().unwrap();
    assert!(controls.paused());
    assert_eq!(controls.gain(), 0);
    assert_eq!(c.state(), "streaming", "the session stays up");
    c.pause_mirror(false).unwrap();
    assert!(!wait_info(&infos, 3).await.paused);
    c.pause_mirror(true).unwrap();
    c.stop_mirror().await;
    assert!(!controls.paused(), "the next mirror does not start paused");
}

#[tokio::test]
async fn volume_is_clamped_and_mute_keeps_it() {
    let (c, _) = ctl(paired());
    c.start_mirror("AA", None).await.unwrap();
    wait(&c, "streaming").await;
    let controls = c.backend().controls.lock().unwrap().clone().unwrap();
    c.set_volume(250);
    assert_eq!((c.settings().volume, controls.gain()), (100, 100));
    c.set_volume(40);
    c.set_mute(true);
    assert_eq!((c.settings().volume, controls.gain()), (40, 0));
    c.set_mute(false);
    assert_eq!(controls.gain(), 40);
    let share_audio = false;
    c.set_settings(Settings {
        share_audio,
        ..c.settings()
    })
    .unwrap();
    assert_eq!(controls.gain(), 0, "sharing audio off is live");
}

#[tokio::test]
async fn source_chosen_while_idle_is_used_at_start() {
    let (c, _) = ctl(paired());
    assert_eq!(c.source(), Source::Display { index: 0 });
    c.set_source(Source::Audio).await.unwrap();
    assert_eq!(c.state(), "idle");
    c.start_mirror("AA", None).await.unwrap();
    wait(&c, "streaming").await;
    assert_eq!(*c.backend().seen.lock().unwrap(), ["start Audio"]);
}

#[tokio::test]
async fn source_and_cursor_change_within_the_running_session() {
    let (c, infos) = ctl_info(paired());
    c.start_mirror("AA", None).await.unwrap();
    wait(&c, "streaming").await;
    c.set_source(Source::Window { id: 7 }).await.unwrap();
    assert_eq!(wait_info(&infos, 2).await.source, "Window { id: 7 }");
    let err = c.set_source(Source::Window { id: 666 }).await.unwrap_err();
    assert!(err == "window_closed");
    assert_eq!(c.source(), Source::Window { id: 7 }, "the old source stays");
    assert_eq!(c.state(), "streaming");
    let show_cursor = false;
    c.set_settings(Settings {
        show_cursor,
        ..c.settings()
    })
    .unwrap();
    c.set_source(Source::Audio).await.unwrap(); // also flushes the cursor message
    assert_eq!(
        *c.backend().seen.lock().unwrap(),
        [
            "start Display { index: 0 }",
            "switch Window { id: 7 }",
            "cursor false",
            "switch Audio"
        ]
    );
}

/// A private file under the target dir, removed at the end.
struct TmpFile(std::path::PathBuf);

impl TmpFile {
    fn new(name: &str) -> Self {
        let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = std::fs::remove_dir_all(&dir);
        TmpFile(dir.join("settings.json"))
    }
}

impl Drop for TmpFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.0.parent().unwrap());
    }
}

fn with_file(f: &TmpFile) -> Controller<Fake> {
    Controller::with_settings(paired(), Some(f.0.clone()), |_| {}, |_| {})
}

#[tokio::test]
async fn settings_survive_a_restart() {
    let f = TmpFile::new("survive");
    let c = with_file(&f);
    assert_eq!(c.settings(), Settings::default());
    let stale = c.settings();
    c.set_volume(30);
    c.set_source(Source::Display { index: 1 }).await.unwrap();
    c.start_mirror("AA", None).await.unwrap();
    let got = c
        .set_settings(Settings {
            quality: Quality::High,
            theme: Theme::Dark,
            animations: false,
            fps: 47,
            bitrate_kbps: Some(1),
            ..stale
        })
        .unwrap();
    assert_eq!((got.fps, got.bitrate_kbps), (30, Some(1000)));
    let again = with_file(&f);
    assert_eq!(again.settings(), got);
    assert!(!got.animations && Settings::default().animations);
    assert_eq!(got.volume, 30, "a stale UI copy does not undo the volume");
    assert_eq!(got.last_device.as_deref(), Some("AA"));
    assert_eq!(again.source(), Source::Display { index: 1 });

    // Window handles are not carried over, and nothing is with `remember` off.
    c.set_source(Source::Window { id: 7 }).await.unwrap();
    assert_eq!(with_file(&f).source(), Source::Display { index: 0 });
    let remember = false;
    c.set_settings(Settings {
        remember,
        ..c.settings()
    })
    .unwrap();
    assert_eq!(with_file(&f).settings().last_device, None);
}

#[test]
fn damaged_settings_file_means_defaults() {
    let f = TmpFile::new("damaged");
    std::fs::create_dir_all(f.0.parent().unwrap()).unwrap();
    for bad in [
        "",
        "{",
        "[]",
        "null",
        "\u{0}\u{0}",
        r#"{"volume": "loud"}"#,
        r#"{"volume": 999}"#,
        r#"{"quality": "ultra"}"#,
        r#"{"schema": 99, "volume": 5}"#,
    ] {
        std::fs::write(&f.0, bad).unwrap();
        assert_eq!(Settings::load(&f.0), Settings::default(), "{bad:?}");
    }
    std::fs::write(&f.0, r#"{"schema": 1, "volume": 5, "gone": true}"#).unwrap();
    let s = Settings::load(&f.0);
    assert_eq!(s.volume, 5, "missing and unknown fields are fine");
    assert_eq!(s.fps, 30);
}

#[test]
fn auto_bitrate_follows_quality_and_fps() {
    let mut s = Settings::default();
    assert_eq!((s.size(), s.effective_kbps()), ((1920, 1080), 8000));
    s.fps = 60;
    assert_eq!(s.effective_kbps(), 12_000);
    s.quality = Quality::Low;
    assert_eq!((s.size(), s.effective_kbps()), ((1280, 720), 6000));
    s.bitrate_kbps = Some(5000);
    assert_eq!(s.effective_kbps(), 5000);
}

/// The UI translates these; a sentence here would reach the user untranslated.
#[tokio::test]
async fn refused_commands_answer_with_codes() {
    let (c, _) = ctl(Fake::default());
    assert_eq!(c.pause_mirror(true).unwrap_err(), "not_mirroring");
    c.start_mirror("AA", None).await.unwrap();
    wait(&c, "needs-pin").await;
    assert_eq!(c.start_mirror("BB", None).await.unwrap_err(), "pin_pending");
    c.start_mirror("AA", Some("1234".into())).await.unwrap();
    wait(&c, "streaming").await;
    assert_eq!(
        c.start_mirror("AA", None).await.unwrap_err(),
        "already_mirroring"
    );
}

#[test]
fn language_setting_survives_and_tolerates_unknown_values() {
    use app_lib::settings::Language;
    let f = TmpFile::new("language");
    let s = Settings {
        language: Language::De,
        ..Settings::default()
    };
    s.save(&f.0).unwrap();
    assert_eq!(Settings::load(&f.0).language, Language::De);
    std::fs::write(&f.0, r#"{"schema": 1, "language": "tlh", "volume": 5}"#).unwrap();
    let s = Settings::load(&f.0);
    assert_eq!(
        (s.language, s.volume),
        (Language::System, 5),
        "only the language is reset"
    );
}

#[tokio::test]
async fn the_pc_is_muted_only_while_the_tv_plays_its_sound() {
    let (c, _) = ctl(paired());
    let pc = c.backend().pc.clone();
    let seen = || pc.lock().unwrap().clone();
    c.start_mirror("AA", None).await.unwrap();
    wait(&c, "streaming").await;
    assert_eq!(seen(), [true]);
    c.set_volume(40);
    c.set_mute(true); // mutes the TV, not the choice of where sound goes
    assert_eq!(seen(), [true], "told only about changes");
    c.pause_mirror(true).unwrap();
    c.pause_mirror(false).unwrap();
    assert_eq!(seen(), [true, false, true]);
    let to = |share_audio| Settings {
        share_audio,
        ..c.settings()
    };
    c.set_settings(to(false)).unwrap();
    c.set_settings(to(true)).unwrap();
    assert_eq!(seen(), [true, false, true, false, true]);
    c.set_source(Source::File {
        path: "a.mp4".into(),
    })
    .await
    .unwrap();
    assert_eq!(seen().last(), Some(&false), "a file leaves the PC alone");
    c.set_source(Source::Audio).await.unwrap();
    assert_eq!(seen().last(), Some(&true));
    c.stop_mirror().await;
    assert_eq!(seen().last(), Some(&false));
}

#[tokio::test]
async fn the_pc_is_unmuted_when_the_receiver_vanishes() {
    let (c, _) = ctl(Fake {
        vanish_after: Some(Duration::from_millis(50)),
        ..paired()
    });
    c.start_mirror("AA", None).await.unwrap();
    wait(&c, "error:receiver_disconnected").await;
    assert_eq!(*c.backend().pc.lock().unwrap(), [true, false]);
}

#[tokio::test]
async fn the_pc_stays_audible_when_the_tv_gets_no_sound() {
    let (c, _) = ctl(Fake {
        deaf: true,
        ..paired()
    });
    c.start_mirror("AA", None).await.unwrap();
    wait(&c, "streaming").await;
    c.pause_mirror(true).unwrap();
    c.pause_mirror(false).unwrap();
    c.stop_mirror().await;
    assert!(c.backend().pc.lock().unwrap().is_empty());
}
