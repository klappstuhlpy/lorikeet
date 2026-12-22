//! A media file as a source: Media Foundation decodes it, paced to real time.
//!
//! Picture and sound each get their own source reader and thread, so neither waits for the
//! other's place in the file; both count from the same instant.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lorikeet_audio::PcmChunk;
use tokio::sync::mpsc;
use windows::core::{GUID, HSTRING};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

use crate::{capture_now, CaptureError, Frame, CHANNEL_DEPTH};

/// The file is played once: after the end the last picture stays and `audio` closes.
pub struct Player {
    pub frames: mpsc::Receiver<Frame>,
    pub audio: mpsc::Receiver<PcmChunk>,
}

type Paused = Arc<dyn Fn() -> bool + Send + Sync>;

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;

/// Opens `path` for playing into textures on `device`. A file without a picture shows black.
/// Blocks briefly. Dropping both receivers stops the threads.
pub fn play(
    path: &Path,
    device: &ID3D11Device,
    paused: impl Fn() -> bool + Send + Sync + 'static,
) -> Result<Player, CaptureError> {
    let paused: Paused = Arc::new(paused);
    let url = HSTRING::from(path.as_os_str());
    let (frame_tx, frames) = mpsc::channel(CHANNEL_DEPTH);
    let (audio_tx, audio) = mpsc::channel(64);
    let start = Instant::now();
    let device = device.clone();
    let video = spawn(url.clone(), VIDEO, {
        let (paused, black) = (paused.clone(), Frame::black(&device, 1280, 720)?);
        move |reader| match reader {
            Some(r) => pictures(&r, &device, &frame_tx, start, &paused),
            None => {
                let _ = frame_tx.blocking_send(black);
                hold(&frame_tx);
            }
        }
    })?;
    let sound = spawn(url, AUDIO, move |reader| {
        if let Some(r) = reader {
            sounds(&r, &audio_tx, start, &paused);
        }
    })?;
    if !video && !sound {
        return Err(windows::core::Error::from(MF_E_INVALIDMEDIATYPE).into());
    }
    Ok(Player { frames, audio })
}

/// Runs `body` on a thread with COM and Media Foundation set up, giving it a reader for
/// `stream` if the file has one. Returns whether it has; fails if the file cannot be opened.
fn spawn(
    url: HSTRING,
    stream: u32,
    body: impl FnOnce(Option<IMFSourceReader>) + Send + 'static,
) -> Result<bool, CaptureError> {
    let (ready_tx, ready) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("lorikeet-media".into())
        .spawn(move || {
            // SAFETY: balanced below; every COM object lives and dies on this thread.
            let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            // SAFETY: plain startup call, balanced below.
            let mf = unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) };
            match mf.and_then(|()| open(&url, stream)) {
                Ok(reader) => {
                    let _ = ready_tx.send(Ok(reader.is_some()));
                    body(reader);
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                }
            }
            // SAFETY: matches the calls above; `body` has released the reader.
            unsafe {
                let _ = MFShutdown();
                if com.is_ok() {
                    CoUninitialize();
                }
            }
        })
        .map_err(|_| windows::core::Error::from(MF_E_UNEXPECTED))?;
    Ok(ready
        .recv()
        .map_err(|_| windows::core::Error::from(MF_E_UNEXPECTED))??)
}

/// A reader delivering only `stream`, as BGRA or 44.1 kHz stereo i16.
fn open(url: &HSTRING, stream: u32) -> windows::core::Result<Option<IMFSourceReader>> {
    // SAFETY: COM and MF are initialised on this thread; out-pointers are locals.
    unsafe {
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 1)?;
        let attrs = attrs.expect("MFCreateAttributes returned none");
        attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
        let reader = MFCreateSourceReaderFromURL(url, &attrs)?;
        if reader.GetNativeMediaType(stream, 0).is_err() {
            return Ok(None);
        }
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        reader.SetStreamSelection(stream, true)?;
        let t = MFCreateMediaType()?;
        let major = |t: &IMFMediaType, major: &GUID, sub: &GUID| {
            t.SetGUID(&MF_MT_MAJOR_TYPE, major)?;
            t.SetGUID(&MF_MT_SUBTYPE, sub)
        };
        if stream == VIDEO {
            major(&t, &MFMediaType_Video, &MFVideoFormat_RGB32)?;
        } else {
            major(&t, &MFMediaType_Audio, &MFAudioFormat_PCM)?;
            t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, lorikeet_audio::SAMPLE_RATE)?;
            t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
            t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        }
        reader.SetCurrentMediaType(stream, None, &t)?;
        Ok(Some(reader))
    }
}

/// The next sample and its place in the file; `None` at the end or on a broken file.
fn read(reader: &IMFSourceReader, stream: u32) -> Option<(IMFSample, Duration)> {
    loop {
        let (mut flags, mut time, mut sample) = (0u32, 0i64, None);
        // SAFETY: out-pointers are locals; the reader is synchronous.
        unsafe {
            reader.ReadSample(
                stream,
                0,
                None,
                Some(&mut flags),
                Some(&mut time),
                Some(&mut sample),
            )
        }
        .ok()?;
        let end = MF_SOURCE_READERF_ENDOFSTREAM.0 | MF_SOURCE_READERF_ERROR.0;
        if flags & end as u32 != 0 {
            return None;
        }
        // A gap in the stream delivers no sample: read on.
        if let Some(s) = sample {
            return Some((s, Duration::from_nanos(time.max(0) as u64 * 100)));
        }
    }
}

/// Sleeps until `at` in playing time, which stands still while paused. `false` once nobody
/// listens.
fn wait(at: Duration, start: &mut Instant, paused: &Paused, closed: impl Fn() -> bool) -> bool {
    const STEP: Duration = Duration::from_millis(20);
    loop {
        if closed() {
            return false;
        }
        if paused() {
            let before = Instant::now();
            std::thread::sleep(STEP);
            *start += before.elapsed();
            continue;
        }
        let left = at.saturating_sub(start.elapsed());
        if left.is_zero() {
            return true;
        }
        std::thread::sleep(left.min(STEP));
    }
}

/// Keeps the channel open, so the last picture stays, until the session drops it.
fn hold(tx: &mpsc::Sender<Frame>) {
    while !tx.is_closed() {
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn pictures(
    reader: &IMFSourceReader,
    device: &ID3D11Device,
    tx: &mpsc::Sender<Frame>,
    mut start: Instant,
    paused: &Paused,
) {
    let mut first = true;
    while let Some((sample, at)) = read(reader, VIDEO) {
        // The first picture is wanted at once, even while paused: the session needs it to start.
        if !std::mem::take(&mut first) && !wait(at, &mut start, paused, || tx.is_closed()) {
            return;
        }
        let frame = match picture(reader, &sample, device) {
            Ok(f) => f,
            Err(e) => {
                log::warn!("media picture: {e}");
                break;
            }
        };
        if tx.blocking_send(frame).is_err() {
            return;
        }
    }
    hold(tx);
}

/// Uploads one decoded BGRA picture to a texture of its own.
// ponytail: decodes to system memory and uploads; hand the reader the D3D device if large files
// cost too much CPU. Rotation metadata of phone videos is not applied.
fn picture(
    reader: &IMFSourceReader,
    sample: &IMFSample,
    device: &ID3D11Device,
) -> windows::core::Result<Frame> {
    // SAFETY: the reader and sample are valid; the locked buffer is read as a slice of the length
    // it reports and unlocked before returning.
    unsafe {
        let media = reader.GetCurrentMediaType(VIDEO)?;
        let size = media.GetUINT64(&MF_MT_FRAME_SIZE)?;
        let (width, height) = ((size >> 32) as u32, size as u32);
        let row = width as usize * 4;
        // Bytes between rows; negative for a bottom-up picture.
        let stride = media
            .GetUINT32(&MF_MT_DEFAULT_STRIDE)
            .map_or(row as isize, |s| s as i32 as isize);
        let pitch = stride.unsigned_abs();
        let mut px = vec![0u8; row * height as usize];
        let buffer = sample.ConvertToContiguousBuffer()?;
        let (mut data, mut len) = (std::ptr::null_mut(), 0u32);
        buffer.Lock(&mut data, None, Some(&mut len))?;
        let bytes = std::slice::from_raw_parts(data, len as usize);
        let whole = pitch >= row && bytes.len() >= pitch * height as usize;
        if whole {
            for (y, out) in px.chunks_exact_mut(row).enumerate() {
                let y = if stride < 0 {
                    height as usize - 1 - y
                } else {
                    y
                };
                out.copy_from_slice(&bytes[y * pitch..][..row]);
            }
        }
        buffer.Unlock()?;
        if !whole {
            return Err(MF_E_BUFFERTOOSMALL.into());
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
            ..Default::default()
        };
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: px.as_ptr().cast(),
            SysMemPitch: width * 4,
            SysMemSlicePitch: 0,
        };
        let mut tex = None;
        device.CreateTexture2D(&desc, Some(&init), Some(&mut tex))?;
        Ok(Frame {
            texture: tex.expect("CreateTexture2D returned no texture"),
            width,
            height,
            pts: capture_now(),
        })
    }
}

fn sounds(
    reader: &IMFSourceReader,
    tx: &mpsc::Sender<PcmChunk>,
    mut start: Instant,
    paused: &Paused,
) {
    while let Some((sample, at)) = read(reader, AUDIO) {
        if !wait(at, &mut start, paused, || tx.is_closed()) {
            return;
        }
        // SAFETY: the buffer stays locked while its `len` bytes are copied.
        let samples = unsafe {
            sample.ConvertToContiguousBuffer().and_then(|b| {
                let (mut data, mut len) = (std::ptr::null_mut(), 0u32);
                b.Lock(&mut data, None, Some(&mut len))?;
                let bytes = std::slice::from_raw_parts(data, len as usize);
                let pcm: Vec<i16> = bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|s| i16::from_le_bytes(*s))
                    .collect();
                b.Unlock()?;
                Ok(pcm)
            })
        };
        let Ok(samples) = samples else { return };
        if tx.blocking_send(PcmChunk { samples, pts: at }).is_err() {
            return;
        }
    }
}
