//! WASAPI shared-mode loopback of the default render endpoint (event-driven).
//!
//! The capture thread owns every COM object (MTA). It exits when the `Receiver` is
//! dropped (checked at least every 100 ms), releasing the device and calling
//! `CoUninitialize`.

use std::time::Duration;

use tokio::sync::mpsc::{self, error::TrySendError};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
    AUDCLNT_STREAMFLAGS_LOOPBACK, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

use crate::{downmix_to_stereo, AudioError, PcmChunk, Resampler, SAMPLE_RATE};

fn dev<E: std::fmt::Display>(what: &'static str) -> impl FnOnce(E) -> AudioError {
    move |e| AudioError::Device(format!("{what}: {e}"))
}

#[derive(Clone, Copy, Debug)]
enum Sample {
    F32,
    I16,
}

#[derive(Clone, Copy, Debug)]
struct Format {
    rate: u32,
    channels: usize,
    kind: Sample,
    mask: u32,
}

/// Capture the system output mix as 44.1 kHz stereo i16 chunks.
///
/// No chunks are produced while nothing is playing (WASAPI loopback limitation); see
/// [`PcmChunk::silence`]. Dropping the receiver stops the capture thread.
pub fn start_loopback() -> Result<mpsc::Receiver<PcmChunk>, AudioError> {
    start_loopback_on().map(|(rx, _)| rx)
}

/// [`start_loopback`], also naming the output that is captured, for [`crate::mute_output`].
pub fn start_loopback_on() -> Result<(mpsc::Receiver<PcmChunk>, String), AudioError> {
    let (tx, rx) = mpsc::channel(64);
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("lorikeet-audio-loopback".into())
        .spawn(move || {
            // SAFETY: balanced with CoUninitialize below; this thread owns all COM objects.
            let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if com.is_err() {
                let _ = ready_tx.send(Err(AudioError::Device(format!("CoInitializeEx: {com:?}"))));
                return;
            }
            // SAFETY: COM initialised on this thread; objects dropped before CoUninitialize.
            unsafe { run(tx, ready_tx) };
            // SAFETY: matches the successful CoInitializeEx above.
            unsafe { CoUninitialize() };
        })
        .map_err(dev("spawn"))?;
    let id = ready_rx
        .recv()
        .map_err(|_| AudioError::Device("capture thread died".into()))??;
    Ok((rx, id))
}

/// # Safety
/// COM must be initialised on the calling thread.
unsafe fn run(
    tx: mpsc::Sender<PcmChunk>,
    ready: std::sync::mpsc::Sender<Result<String, AudioError>>,
) {
    // SAFETY: caller guarantees COM init.
    match unsafe { open() } {
        Ok((client, capture, event, fmt, id)) => {
            let _ = ready.send(Ok(id));
            // SAFETY: objects were created on this thread and stay on it.
            unsafe { pump(&client, &capture, event, fmt, &tx) };
            // SAFETY: client is valid until dropped at end of scope.
            let _ = unsafe { client.Stop() };
        }
        Err(e) => {
            let _ = ready.send(Err(e));
        }
    }
}

type Opened = (IAudioClient, IAudioCaptureClient, HANDLE, Format, String);

unsafe fn open() -> Result<Opened, AudioError> {
    // SAFETY: COM initialised by caller; all calls below are plain COM method calls on
    // interfaces we just obtained, and the mix-format pointer is freed after use.
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(dev("enumerator"))?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(dev("default render endpoint"))?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None).map_err(dev("activate"))?;
        let pfmt = client.GetMixFormat().map_err(dev("GetMixFormat"))?;
        let fmt = parse_format(pfmt);
        let init = fmt
            .as_ref()
            .map_err(|e| AudioError::Device(e.to_string()))
            .and_then(|_| {
                client
                    .Initialize(
                        AUDCLNT_SHAREMODE_SHARED,
                        AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                        2_000_000, // 200 ms buffer
                        0,
                        pfmt,
                        None,
                    )
                    .map_err(dev("Initialize loopback"))
            });
        CoTaskMemFree(Some(pfmt as *const _));
        let fmt = fmt?;
        init?;
        let event = CreateEventW(None, false, false, None).map_err(dev("CreateEvent"))?;
        client
            .SetEventHandle(event)
            .map_err(dev("SetEventHandle"))?;
        let capture: IAudioCaptureClient = client.GetService().map_err(dev("GetService"))?;
        client.Start().map_err(dev("Start"))?;
        let id = crate::mute::id_of(&device).map_err(dev("device id"))?;
        Ok((client, capture, event, fmt, id))
    }
}

unsafe fn parse_format(p: *const WAVEFORMATEX) -> Result<Format, AudioError> {
    // SAFETY: p comes from GetMixFormat; packed structs are read unaligned.
    let f = unsafe { p.read_unaligned() };
    let (tag, bits, channels, rate) = (
        f.wFormatTag,
        f.wBitsPerSample,
        f.nChannels as usize,
        f.nSamplesPerSec,
    );
    let mut mask = 0u32;
    let tag = if tag == 0xFFFE {
        // SAFETY: WAVE_FORMAT_EXTENSIBLE guarantees the larger struct.
        let e = unsafe { (p as *const WAVEFORMATEXTENSIBLE).read_unaligned() };
        mask = e.dwChannelMask;
        e.SubFormat.data1 as u16 // 1 = PCM, 3 = IEEE float
    } else {
        tag
    };
    let kind = match (tag, bits) {
        (3, 32) => Sample::F32,
        (1, 16) => Sample::I16,
        _ => {
            return Err(AudioError::Device(format!(
                "unsupported mix format tag {tag} bits {bits}"
            )))
        }
    };
    if channels == 0 || rate == 0 {
        return Err(AudioError::Device("bad mix format".into()));
    }
    Ok(Format {
        rate,
        channels,
        kind,
        mask,
    })
}

/// Interleaved device frames -> stereo f32 (see `downmix_to_stereo`).
fn to_stereo(raw: *const u8, frames: usize, fmt: Format, silent: bool) -> Vec<f32> {
    if silent {
        return vec![0.0; frames * 2];
    }
    let n = frames * fmt.channels;
    let all: Vec<f32> = (0..n)
        .map(|i| {
            // SAFETY: `raw` points to frames*channels valid samples from GetBuffer.
            match fmt.kind {
                Sample::F32 => unsafe { (raw as *const f32).add(i).read_unaligned() },
                Sample::I16 => {
                    f32::from(unsafe { (raw as *const i16).add(i).read_unaligned() }) / 32768.0
                }
            }
        })
        .collect();
    downmix_to_stereo(&all, fmt.channels, fmt.mask)
}

unsafe fn pump(
    _client: &IAudioClient,
    capture: &IAudioCaptureClient,
    event: HANDLE,
    fmt: Format,
    tx: &mpsc::Sender<PcmChunk>,
) {
    let mut resampler = (fmt.rate != SAMPLE_RATE).then(|| Resampler::new(fmt.rate, SAMPLE_RATE, 2));
    let mut first_qpc: Option<u64> = None;
    let mut next_pts = Duration::ZERO; // end of last emitted chunk, keeps pts monotonic
    loop {
        if tx.is_closed() {
            return;
        }
        // SAFETY: event is a valid handle owned by this thread.
        unsafe { WaitForSingleObject(event, 100) };
        loop {
            // SAFETY: capture is a valid client; buffer pointer is only used before ReleaseBuffer.
            let (stereo, qpc) = unsafe {
                match capture.GetNextPacketSize() {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(_) => return, // device lost / format changed
                }
                let (mut data, mut frames, mut flags, mut qpc) =
                    (std::ptr::null_mut(), 0u32, 0u32, 0u64);
                if capture
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut qpc))
                    .is_err()
                {
                    return;
                }
                let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
                let s = to_stereo(data, frames as usize, fmt, silent);
                let _ = capture.ReleaseBuffer(frames);
                (s, qpc)
            };
            let stereo = match resampler.as_mut() {
                Some(r) => r.process(&stereo),
                None => stereo,
            };
            if stereo.is_empty() {
                continue;
            }
            // qpc is in 100 ns units
            let first = *first_qpc.get_or_insert(qpc);
            let pts = Duration::from_nanos(qpc.saturating_sub(first) * 100).max(next_pts);
            let samples: Vec<i16> = stereo
                .iter()
                .map(|&v| (v * 32767.0).round().clamp(-32768.0, 32767.0) as i16)
                .collect();
            next_pts =
                pts + Duration::from_secs_f64(samples.len() as f64 / 2.0 / f64::from(SAMPLE_RATE));
            match tx.try_send(PcmChunk { samples, pts }) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => {} // consumer too slow: drop
                Err(TrySendError::Closed(_)) => return,
            }
        }
    }
}
