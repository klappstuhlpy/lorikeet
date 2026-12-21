use std::io::Write as _;
use std::time::{Duration, Instant};

use lorikeet_airplay::{AirPlayError, PairError, Receiver};
use lorikeet_capture::{Capturer, Target};
use lorikeet_cli::{
    controller_id, exit_code, fit_1080p, mirror, pick, SendError, SendOptions, Video,
};
use lorikeet_encode::{Encoder, EncoderConfig};
use lorikeet_pairing::{CredentialStore, KeyringStore};

const USAGE: &str = "usage: lorikeet [-v] <command>
  list                                     show AirPlay receivers on the network
  pair <name|ip>                           pair with a receiver (enter the PIN shown on the TV)
  send <name|ip> [--monitor N] [--fps 30] [--bitrate 8000]
                                           mirror a monitor (and system audio) until Ctrl-C
  --version
  -v / LORIKEET_LOG=1 (or =trace)          print every handshake step to stderr (no secrets)
  LORIKEET_ALAC=verbatim                   send uncompressed ALAC (audio bring-up switch)";

const DISCOVERY: Duration = Duration::from_secs(4);
const PIN_ATTEMPTS: usize = 3;

/// Stderr logger for the lorikeet crates only (mDNS internals stay quiet).
struct StderrLog {
    start: Instant,
    level: log::LevelFilter,
}

impl log::Log for StderrLog {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= self.level && m.target().starts_with("lorikeet")
    }
    fn log(&self, r: &log::Record) {
        if self.enabled(r.metadata()) {
            eprintln!(
                "[{:7.3}s {}] {}",
                self.start.elapsed().as_secs_f64(),
                r.target(),
                r.args()
            );
        }
    }
    fn flush(&self) {}
}

fn fail(msg: impl std::fmt::Display) -> ! {
    eprintln!("lorikeet: {msg}");
    std::process::exit(1)
}

#[tokio::main]
async fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let env = std::env::var("LORIKEET_LOG").unwrap_or_default();
    let verbose =
        args.iter().any(|a| a == "-v" || a == "--verbose") || !matches!(env.as_str(), "" | "0");
    args.retain(|a| a != "-v" && a != "--verbose");
    if verbose {
        let level = if env.eq_ignore_ascii_case("trace") {
            log::LevelFilter::Trace
        } else {
            log::LevelFilter::Debug
        };
        let _ = log::set_logger(Box::leak(Box::new(StderrLog {
            start: Instant::now(),
            level,
        })));
        log::set_max_level(level);
    }
    let code = match args.first().map(String::as_str) {
        Some("--version") => {
            println!("lorikeet {}", env!("CARGO_PKG_VERSION"));
            0
        }
        Some("list") => list().await,
        Some("pair") if args.len() == 2 => pair(&args[1]).await,
        Some("send") if args.len() >= 2 => send(&args[1], &args[2..], verbose).await,
        _ => {
            eprintln!("{USAGE}");
            1
        }
    };
    std::process::exit(code);
}

async fn discover() -> Vec<Receiver> {
    lorikeet_discovery::discover(DISCOVERY)
        .await
        .unwrap_or_else(|e| fail(format!("discovery failed: {e}")))
}

async fn list() -> i32 {
    for r in discover().await {
        let addrs: Vec<String> = r.addrs.iter().map(|a| a.to_string()).collect();
        println!("{}\t{}\t{}\t{}", r.name, r.model, addrs.join(","), r.port);
    }
    0
}

async fn find(target: &str) -> Receiver {
    let found = discover().await;
    let r = pick(&found, target).unwrap_or_else(|| {
        let names: Vec<&str> = found.iter().map(|r| r.name.as_str()).collect();
        fail(format!(
            "no AirPlay receiver named or at {target:?} (found: {})",
            if names.is_empty() {
                "none".into()
            } else {
                names.join(", ")
            }
        ))
    });
    log::debug!(
        "{} ({}) at {:?} port {}, features {:#x}",
        r.name,
        r.id,
        r.addrs,
        r.port,
        r.features
    );
    r
}

async fn read_pin() -> Option<String> {
    tokio::task::spawn_blocking(|| {
        print!("Enter the 4-digit PIN shown on the TV: ");
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        match std::io::stdin().read_line(&mut line) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(line.trim().to_string()),
        }
    })
    .await
    .ok()
    .flatten()
}

async fn pair(target: &str) -> i32 {
    let r = find(target).await;
    let store = KeyringStore;
    let id = controller_id();
    for attempt in 1..=PIN_ATTEMPTS {
        match lorikeet_airplay::pair(&r, &id, read_pin, &store).await {
            Ok(c) => {
                // Reaching here took the PIN shown on the TV, so this is a deliberate (re-)pair:
                // replace any stored entry (`save` refuses to overwrite an existing one).
                store.forget(&r.id);
                store.save(&c);
                if store.load(&r.id).is_none() {
                    fail("paired, but the credentials could not be stored in the Windows Credential Manager");
                }
                println!("Paired with {}. Run: lorikeet send \"{}\"", r.name, r.name);
                return 0;
            }
            Err(AirPlayError::Pairing(PairError::BadPin)) if attempt < PIN_ATTEMPTS => {
                eprintln!("Wrong PIN. The TV shows a new PIN; try again.");
            }
            Err(AirPlayError::Pairing(PairError::BadPin)) => {
                fail("wrong PIN (3 attempts); run `lorikeet pair` again")
            }
            Err(AirPlayError::Cancelled) => fail("cancelled"),
            Err(e) => fail(format!("pairing failed: {e}")),
        }
    }
    1
}

fn flag(args: &[String], name: &str, default: u32) -> u32 {
    match args.iter().position(|a| a == name) {
        None => default,
        Some(i) => args
            .get(i + 1)
            .and_then(|v| v.parse().ok())
            .filter(|v| *v > 0)
            .unwrap_or_else(|| fail(format!("{name} needs a positive number\n{USAGE}"))),
    }
}

async fn send(target: &str, args: &[String], verbose: bool) -> i32 {
    let monitor = flag(args, "--monitor", 0) as usize;
    let opts = SendOptions {
        fps: flag(args, "--fps", 30).min(60),
        bitrate_kbps: flag(args, "--bitrate", 8000),
        verbatim_alac: std::env::var("LORIKEET_ALAC")
            .is_ok_and(|v| v.eq_ignore_ascii_case("verbatim")),
    };
    let r = find(target).await;
    let Some(creds) = KeyringStore.load(&r.id) else {
        fail(format!(
            "not paired with {}; run: lorikeet pair \"{}\"",
            r.name, r.name
        ))
    };
    let (capturer, mut frames) = Capturer::start(Target::Monitor(monitor), opts.fps)
        .unwrap_or_else(|e| fail(format!("screen capture: {e}")));
    let first = match tokio::time::timeout(Duration::from_secs(5), frames.recv()).await {
        Ok(Some(f)) => f,
        _ => fail(format!(
            "screen capture delivered no frame{}",
            capturer
                .last_error()
                .map(|e| format!(": {e}"))
                .unwrap_or_default()
        )),
    };
    let (width, height) = fit_1080p(first.width, first.height);
    let cfg = EncoderConfig {
        width,
        height,
        fps: opts.fps,
        bitrate_kbps: opts.bitrate_kbps,
    };
    let encoder = Encoder::with_device(cfg, capturer.device())
        .unwrap_or_else(|e| fail(format!("video encoder: {e}")));
    let audio = lorikeet_audio::start_loopback()
        .map_err(|e| eprintln!("lorikeet: no system audio ({e}); sending silence"))
        .ok();
    if opts.verbatim_alac {
        log::debug!("LORIKEET_ALAC=verbatim: uncompressed ALAC");
    }
    println!(
        "Mirroring monitor {monitor} ({}x{} -> {width}x{height}) to {}. Press Ctrl-C to stop.",
        first.width, first.height, r.name
    );
    let stop = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    let res = mirror(
        &r,
        &creds,
        Video {
            encoder,
            first,
            frames,
        },
        audio,
        opts,
        stop,
    )
    .await;
    drop(capturer);
    match &res {
        Ok(()) => println!("Stopped."),
        Err(SendError::Disconnected(why)) => {
            eprintln!("lorikeet: receiver disconnected");
            if verbose {
                eprintln!("  ({why})");
            }
        }
        Err(SendError::AirPlay(AirPlayError::Pairing(
            PairError::NotPaired | PairError::Unauthenticated(_),
        ))) => {
            eprintln!(
                "lorikeet: {} no longer accepts this PC's pairing; run: lorikeet pair \"{}\"",
                r.name, r.name
            )
        }
        Err(e) => eprintln!("lorikeet: {e}"),
    }
    exit_code(&res)
}
