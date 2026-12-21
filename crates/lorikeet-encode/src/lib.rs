//! H.264 encoding of captured BGRA frames via a Media Foundation encoder MFT.
//!
//! * Hardware MFT first (NVENC / Quick Sync / AMF, whichever `MFTEnumEx` reports for the
//!   frame textures' adapter), driven asynchronously and fed NV12 D3D11 textures: BGRA is
//!   converted (and scaled) on the GPU by an `ID3D11VideoProcessor`, so frames never touch
//!   system memory. If no hardware MFT can be configured, the Microsoft software encoder is
//!   used (warning on stderr, once per process) with an NV12 read-back through a staging
//!   texture.
//! * Settings: CBR, low-latency mode, no B-frames, IDR every [`gop`], Main profile (decoded by
//!   every Apple TV; avoids the High-profile avcC extension fields), BT.709 limited range.
//! * Output: [`Encoded::nals_avcc`] holds the access unit as 4-byte big-endian length-prefixed
//!   NAL units (AirPlay mirroring framing). SPS/PPS and AUDs are stripped from frames;
//!   [`Encoder::avcc_config`] returns them as an AVCDecoderConfigurationRecord. It is filled
//!   from `MF_MT_MPEG_SEQUENCE_HEADER` when the MFT provides one, and refreshed from every IDR;
//!   callers should re-send it when it changes after a keyframe.
//! * `pts`: relative to the first frame passed to [`Encoder::encode`] (capture timestamps are
//!   absolute QPC time). A frame whose pts does not advance (a repeated frame) is stamped 1 ms
//!   after the previous one; a whole frame interval would push every later frame back too.
//! * Frame sizes: the encode size is the configured size rounded down to even
//!   ([`Encoder::encode_size`]); frames of any other size are scaled to it, keeping their
//!   aspect ratio on a black background.
//! * Threading: [`Encoder::new`] / [`Encoder::with_device`] initialise COM as MTA on the
//!   calling thread if it has no apartment yet (an existing STA is left alone) and never
//!   uninitialise it. Media Foundation is started once per process and never shut down.
//!   The shared D3D11 device's immediate context is made multithread-protected.
#![deny(unsafe_op_in_unsafe_fn)]

use std::mem::ManuallyDrop;
use std::sync::{Once, OnceLock};
use std::time::{Duration, Instant};

use lorikeet_capture::Frame;
use windows::core::{Interface, GUID, PWSTR};
use windows::Win32::Foundation::{RECT, VARIANT_TRUE};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Variant::{VARIANT, VT_BOOL, VT_UI4};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncoderConfig {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
}

#[derive(Debug, Clone)]
pub struct Encoded {
    /// One access unit, 4-byte big-endian length-prefixed NAL units, no SPS/PPS/AUD.
    pub nals_avcc: Vec<u8>,
    pub is_keyframe: bool,
    /// Relative to the first frame given to the encoder.
    pub pts: Duration,
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum EncodeError {
    #[error("invalid encoder config: {0}")]
    InvalidConfig(&'static str),
    /// The GPU was removed, reset or hung (driver update, TDR): recreate capture and encoder.
    #[error("GPU device lost: {0}")]
    DeviceLost(windows::core::Error),
    /// The hardware encoder did not ask for input within [`ENCODER_WAIT`].
    #[error("encoder did not respond in time")]
    Timeout,
    #[error("windows error: {0}")]
    Windows(windows::core::Error),
}

/// Time between periodic keyframes: `LORIKEET_GOP_SECS` (1 to 60), 2 s by default.
pub fn gop() -> Duration {
    gop_from(std::env::var("LORIKEET_GOP_SECS").ok().as_deref())
}

fn gop_from(v: Option<&str>) -> Duration {
    let secs = v.and_then(|v| v.trim().parse::<u64>().ok());
    Duration::from_secs(secs.map_or(2, |s| s.clamp(1, 60)))
}

impl From<windows::core::Error> for EncodeError {
    fn from(e: windows::core::Error) -> Self {
        use windows::Win32::Graphics::Dxgi::{
            DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET,
        };
        let lost = [
            DXGI_ERROR_DEVICE_REMOVED,
            DXGI_ERROR_DEVICE_RESET,
            DXGI_ERROR_DEVICE_HUNG,
        ];
        if lost.contains(&e.code()) {
            EncodeError::DeviceLost(e)
        } else {
            EncodeError::Windows(e)
        }
    }
}

/// How long `encode` waits for an asynchronous hardware MFT to hand back the frame it was
/// just given. Anything later is returned by a subsequent call.
const OUTPUT_WAIT: Duration = Duration::from_millis(40);
/// Upper bound for waiting on an async MFT to request input; past it `encode` fails with
/// [`EncodeError::Timeout`] instead of hanging on a wedged driver.
pub const ENCODER_WAIT: Duration = Duration::from_millis(500);

/// One poll of an async MFT's event queue.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    /// The awaited condition holds.
    Done,
    /// An event was handled; poll again right away.
    Progress,
    /// Nothing queued.
    Idle,
}

/// While idle, `wait_for` only yields for this long before it starts sleeping, so a hardware
/// encoder that answers within a few ms is not delayed by sleep granularity (up to ~15.6 ms
/// on Windows without a high-resolution timer).
const SPIN: Duration = Duration::from_millis(2);

/// Polls `step` until it reports [`Step::Done`], an error, or `timeout` elapses
/// ([`EncodeError::Timeout`]). Idle polls yield for the first [`SPIN`], then sleep 1 ms.
// ponytail: polling; an IMFAsyncCallback (BeginGetEvent) would avoid it entirely.
fn wait_for(
    timeout: Duration,
    mut step: impl FnMut() -> Result<Step, EncodeError>,
) -> Result<(), EncodeError> {
    let start = Instant::now();
    loop {
        match step()? {
            Step::Done => return Ok(()),
            Step::Progress => continue,
            Step::Idle if start.elapsed() >= timeout => return Err(EncodeError::Timeout),
            Step::Idle if start.elapsed() < SPIN => std::thread::yield_now(),
            Step::Idle => std::thread::sleep(Duration::from_millis(1)),
        }
    }
}

/// What an async MFT event means for us; `MEError` (and any failed event status) is an error.
#[derive(Debug, PartialEq, Eq)]
enum Event {
    NeedInput,
    HaveOutput,
    DrainComplete,
    Other,
}

fn classify(ty: MF_EVENT_TYPE, status: windows::core::HRESULT) -> Result<Event, EncodeError> {
    if ty == MEError || status.is_err() {
        let code = if status.is_err() {
            status
        } else {
            windows::Win32::Foundation::E_FAIL
        };
        return Err(windows::core::Error::from(code).into());
    }
    Ok(match ty {
        t if t == METransformNeedInput => Event::NeedInput,
        t if t == METransformHaveOutput => Event::HaveOutput,
        t if t == METransformDrainComplete => Event::DrainComplete,
        _ => Event::Other,
    })
}

struct Mft {
    transform: IMFTransform,
    activate: Option<IMFActivate>,
    codec: Option<ICodecAPI>,
    /// `Some` for asynchronous (hardware) MFTs.
    events: Option<IMFMediaEventGenerator>,
    /// Input is fed as D3D11 surfaces (D3D manager accepted).
    gpu_input: bool,
    in_id: u32,
    out_id: u32,
    /// Reusable output sample when the MFT does not allocate its own.
    out_sample: Option<IMFSample>,
    name: String,
    seq_header: Vec<u8>,
}

struct VideoProcessor {
    input: (u32, u32),
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
}

pub struct Encoder {
    cfg: EncoderConfig,
    size: (u32, u32),
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    _manager: IMFDXGIDeviceManager,
    vp: Option<VideoProcessor>,
    staging: Option<ID3D11Texture2D>,
    mft: Mft,
    need_input: u32,
    first_pts: Option<Duration>,
    last_pts: Option<Duration>,
    force_keyframe: bool,
    /// Output not yet returned to the caller (survives a failed `encode`).
    pending: Vec<Encoded>,
    drained: bool,
    sps: Vec<u8>,
    pps: Vec<u8>,
}

// SAFETY: every COM object here is used from one thread at a time (`&mut self`). The D3D11
// device/context are multithread-protected, MF objects live in the MTA (or are free-threaded
// MFTs), so moving the encoder to another thread is sound.
unsafe impl Send for Encoder {}

impl Encoder {
    /// Creates an encoder on its own hardware D3D11 device (see [`Encoder::device`]).
    pub fn new(cfg: EncoderConfig) -> Result<Encoder, EncodeError> {
        init()?;
        let mut device = None;
        // SAFETY: out-pointer is a valid local.
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )?
        };
        let device = device.ok_or(EncodeError::InvalidConfig("no D3D11 device"))?;
        Self::with_device(cfg, &device)
    }

    /// Creates an encoder on `device`, the device the frame textures live on
    /// (`lorikeet_capture::Capturer::device`).
    pub fn with_device(cfg: EncoderConfig, device: &ID3D11Device) -> Result<Encoder, EncodeError> {
        if cfg.fps == 0 || cfg.bitrate_kbps == 0 {
            return Err(EncodeError::InvalidConfig(
                "fps and bitrate must be non-zero",
            ));
        }
        let size = (cfg.width & !1, cfg.height & !1);
        if size.0 == 0 || size.1 == 0 {
            return Err(EncodeError::InvalidConfig("size must be at least 2x2"));
        }
        init()?;
        // SAFETY: plain COM calls on valid interfaces.
        let context = unsafe { device.GetImmediateContext() }?;
        // SAFETY: as above.
        let _ = unsafe {
            context
                .cast::<ID3D11Multithread>()?
                .SetMultithreadProtected(true)
        };
        let video_device: ID3D11VideoDevice = device.cast()?;
        let video_context: ID3D11VideoContext = context.cast()?;

        let mut token = 0;
        let mut manager = None;
        // SAFETY: out-pointers are valid locals; the device outlives the manager's use.
        unsafe { MFCreateDXGIDeviceManager(&mut token, &mut manager) }?;
        let manager = manager.ok_or(EncodeError::InvalidConfig("no DXGI device manager"))?;
        // SAFETY: valid device and the token just issued.
        unsafe { manager.ResetDevice(device, token) }?;

        let mut mft = None;
        let hw = if std::env::var_os("LORIKEET_SOFTWARE_ENCODER").is_some() {
            Vec::new() // troubleshooting / tests: force the software path
        } else {
            hardware_encoders(adapter_vendor(device))
        };
        for (activate, name) in hw {
            match open_hardware(activate, name.clone(), &manager, &cfg, size) {
                Ok(m) => {
                    mft = Some(m);
                    break;
                }
                Err(e) => eprintln!("lorikeet-encode: {name} unusable: {e}"),
            }
        }
        let mft = match mft {
            Some(m) => m,
            None => {
                static WARN: Once = Once::new();
                WARN.call_once(|| {
                    eprintln!(
                        "lorikeet-encode: no usable hardware H.264 encoder, using the software \
                         encoder (higher CPU use and latency)"
                    )
                });
                // SAFETY: standard in-proc COM activation of a system MFT.
                let t: IMFTransform = unsafe {
                    CoCreateInstance(&CLSID_MSH264EncoderMFT, None, CLSCTX_INPROC_SERVER)
                }?;
                configure(
                    t,
                    None,
                    None,
                    "Microsoft H.264 software encoder".into(),
                    &cfg,
                    size,
                )?
            }
        };

        let mut enc = Encoder {
            cfg,
            size,
            device: device.clone(),
            context,
            video_device,
            video_context,
            _manager: manager,
            vp: None,
            staging: None,
            mft,
            need_input: 0,
            first_pts: None,
            last_pts: None,
            force_keyframe: false,
            pending: Vec::new(),
            drained: false,
            sps: Vec::new(),
            pps: Vec::new(),
        };
        let header = std::mem::take(&mut enc.mft.seq_header);
        enc.take_parameter_sets(&header);
        Ok(enc)
    }

    /// The D3D11 device frames must live on.
    pub fn device(&self) -> &ID3D11Device {
        &self.device
    }

    /// Actual encoded picture size (configured size rounded down to even).
    pub fn encode_size(&self) -> (u32, u32) {
        self.size
    }

    pub fn is_hardware(&self) -> bool {
        self.mft.gpu_input
    }

    /// Friendly name of the MFT in use (e.g. "NVIDIA H.264 Encoder MFT").
    pub fn encoder_name(&self) -> &str {
        &self.mft.name
    }

    /// AVCDecoderConfigurationRecord (starts with 0x01) for the current SPS/PPS; empty until
    /// they are known (at the latest after the first keyframe). The SPS/PPS are refreshed from
    /// every IDR, so callers should compare this after each keyframe and re-send the codec
    /// configuration when it changed.
    pub fn avcc_config(&self) -> Vec<u8> {
        avcc_record(&self.sps, &self.pps)
    }

    /// Encodes one frame. May return zero packets (encoder still busy) or several, including
    /// packets produced during an earlier call that failed.
    ///
    /// On `Err(Timeout)` the frame was not submitted; the encoder stays usable and output
    /// already produced is kept for the next successful call. A skipped frame leaves no gap in
    /// the bitstream (it was simply never encoded), so no keyframe is needed for that; after
    /// other errors call [`Encoder::request_keyframe`] or recreate the encoder.
    /// Frames still inside the MFT at stream end are only returned by [`Encoder::flush`].
    pub fn encode(&mut self, f: &Frame) -> Result<Vec<Encoded>, EncodeError> {
        let first = *self.first_pts.get_or_insert(f.pts);
        let mut pts = f.pts.saturating_sub(first);
        if let Some(last) = self.last_pts.filter(|&l| pts <= l) {
            pts = last + Duration::from_millis(1);
        }
        let sample = self.input_sample(f, pts)?;

        if let Some(events) = self.mft.events.clone() {
            wait_for(ENCODER_WAIT, || {
                if self.need_input > 0 {
                    return Ok(Step::Done);
                }
                self.pump(&events)
            })?;
            self.process_input(&sample)?;
            self.need_input -= 1;
            // Give the MFT a moment to return this frame; drain everything already queued.
            let before = self.pending.len();
            let r = wait_for(OUTPUT_WAIT, || match self.pump(&events)? {
                Step::Idle if self.pending.len() > before => Ok(Step::Done),
                s => Ok(s),
            });
            match r {
                Ok(()) | Err(EncodeError::Timeout) => {} // late output comes with the next call
                Err(e) => return Err(e),
            }
        } else {
            self.process_input(&sample)?;
            while self.pull()? {}
        }
        self.last_pts = Some(pts);
        Ok(std::mem::take(&mut self.pending))
    }

    /// Drains the encoder: returns every frame still in flight (plus any kept from a failed
    /// call). Bounded by [`ENCODER_WAIT`]. The encoder accepts new frames afterwards.
    pub fn flush(&mut self) -> Result<Vec<Encoded>, EncodeError> {
        // SAFETY: plain COM call.
        unsafe {
            self.mft
                .transform
                .ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, self.mft.in_id as usize)
        }?;
        if let Some(events) = self.mft.events.clone() {
            self.drained = false;
            wait_for(ENCODER_WAIT, || {
                if self.drained {
                    return Ok(Step::Done);
                }
                self.pump(&events)
            })?;
            // A drained async MFT (NVENC at least) asks for input again only after a new
            // start-of-stream notification.
            // SAFETY: plain COM call.
            unsafe {
                self.mft
                    .transform
                    .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
            }?;
        } else {
            while self.pull()? {}
        }
        Ok(std::mem::take(&mut self.pending))
    }

    /// The next encoded frame will be an IDR.
    pub fn request_keyframe(&mut self) {
        self.force_keyframe = true;
    }

    /// Changes the CBR target on the fly. Ignored by encoders that cannot change it.
    pub fn set_bitrate(&mut self, kbps: u32) {
        self.cfg.bitrate_kbps = kbps.max(1);
        if let Some(c) = &self.mft.codec {
            set_codec(
                c,
                &CODECAPI_AVEncCommonMeanBitRate,
                var_u32(kbps.max(1).saturating_mul(1000)),
            );
        }
    }

    fn process_input(&mut self, sample: &IMFSample) -> Result<(), EncodeError> {
        if std::mem::take(&mut self.force_keyframe) {
            if let Some(c) = &self.mft.codec {
                set_codec(c, &CODECAPI_AVEncVideoForceKeyFrame, var_u32(1));
            }
        }
        // SAFETY: valid sample; stream id from the MFT.
        unsafe { self.mft.transform.ProcessInput(self.mft.in_id, sample, 0) }?;
        Ok(())
    }

    /// Handles at most one queued event of an async MFT, never blocking.
    fn pump(&mut self, events: &IMFMediaEventGenerator) -> Result<Step, EncodeError> {
        // SAFETY: plain COM call.
        let ev = match unsafe { events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
            Ok(ev) => ev,
            Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(Step::Idle),
            Err(e) => return Err(e.into()),
        };
        // SAFETY: plain COM calls.
        let (ty, status) = unsafe { (ev.GetType()?, ev.GetStatus()?) };
        match classify(MF_EVENT_TYPE(ty as i32), status)? {
            Event::NeedInput => self.need_input += 1,
            Event::HaveOutput => {
                self.pull()?;
            }
            Event::DrainComplete => self.drained = true,
            Event::Other => {}
        }
        Ok(Step::Progress)
    }

    /// One `ProcessOutput`. Returns false when the MFT needs more input.
    fn pull(&mut self) -> Result<bool, EncodeError> {
        let t = self.mft.transform.clone();
        loop {
            let mut buf = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: self.mft.out_id,
                pSample: ManuallyDrop::new(self.mft.out_sample.clone()),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            }];
            let mut status = 0;
            // SAFETY: one output buffer for the MFT's single output stream.
            let r = unsafe { t.ProcessOutput(0, &mut buf, &mut status) };
            // SAFETY: taken exactly once each; ownership of whatever the MFT put there is ours.
            let (sample, _events) = unsafe {
                (
                    ManuallyDrop::take(&mut buf[0].pSample),
                    ManuallyDrop::take(&mut buf[0].pEvents),
                )
            };
            match r {
                Ok(()) => {
                    if let Some(s) = sample {
                        self.collect(&s)?;
                    }
                    return Ok(true);
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(false),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    // SAFETY: plain COM calls.
                    unsafe {
                        let ty = t.GetOutputAvailableType(self.mft.out_id, 0)?;
                        t.SetOutputType(self.mft.out_id, &ty, 0)?;
                    }
                }
                Err(e) => return Err(e.into()),
            }
        }
    }

    fn collect(&mut self, s: &IMFSample) -> Result<(), EncodeError> {
        // SAFETY: the buffer is locked for the duration of the copy only.
        let data = unsafe {
            let b = s.ConvertToContiguousBuffer()?;
            let mut p = std::ptr::null_mut();
            let mut len = 0;
            b.Lock(&mut p, None, Some(&mut len))?;
            let data = std::slice::from_raw_parts(p, len as usize).to_vec();
            b.Unlock()?;
            b.SetCurrentLength(0)?;
            data
        };
        // SAFETY: plain COM call.
        let time = unsafe { s.GetSampleTime() }.unwrap_or(0).max(0) as u64;
        self.take_parameter_sets(&data);
        let (nals_avcc, is_keyframe) = frame_nals(&data);
        if !nals_avcc.is_empty() {
            self.pending.push(Encoded {
                nals_avcc,
                is_keyframe,
                pts: Duration::from_nanos(time * 100),
            });
        }
        Ok(())
    }

    fn take_parameter_sets(&mut self, annexb: &[u8]) {
        for nal in annexb_nals(annexb) {
            match nal[0] & 0x1f {
                7 if nal.len() >= 4 => self.sps = nal.to_vec(),
                8 => self.pps = nal.to_vec(),
                _ => {}
            }
        }
    }

    fn input_sample(&mut self, f: &Frame, pts: Duration) -> Result<IMFSample, EncodeError> {
        let nv12 = self.convert_nv12(f)?;
        // SAFETY: plain MF/COM calls on valid objects.
        unsafe {
            let buffer = if self.mft.gpu_input {
                let b = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, &nv12, 0, false)?;
                let len = b.cast::<IMF2DBuffer>()?.GetContiguousLength()?;
                b.SetCurrentLength(len)?;
                b
            } else {
                self.read_back(&nv12)?
            };
            let s = MFCreateSample()?;
            s.AddBuffer(&buffer)?;
            s.SetSampleTime((pts.as_nanos() / 100) as i64)?;
            s.SetSampleDuration(10_000_000 / self.cfg.fps as i64)?;
            Ok(s)
        }
    }

    /// BGRA (any size) -> NV12 at the encode size, on the GPU.
    fn convert_nv12(&mut self, f: &Frame) -> Result<ID3D11Texture2D, EncodeError> {
        let input = (f.width, f.height);
        if self.vp.as_ref().is_none_or(|v| v.input != input) {
            self.vp = Some(self.video_processor(input)?);
        }
        let vp = self.vp.as_ref().expect("just set");
        let (w, h) = self.size;
        // ponytail: fresh NV12 texture per frame (the async MFT may still read the last one);
        // recycle a small ring if allocation shows in profiles.
        let nv12 = texture(
            &self.device,
            w,
            h,
            D3D11_USAGE_DEFAULT,
            D3D11_BIND_RENDER_TARGET.0 as u32,
            0,
        )?;
        let in_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPIV {
                    MipSlice: 0,
                    ArraySlice: 0,
                },
            },
        };
        let out_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
            },
        };
        let mut iv = None;
        let mut ov = None;
        // SAFETY: both textures are on `self.device`; descriptors and out-pointers are locals.
        unsafe {
            self.video_device.CreateVideoProcessorInputView(
                &f.texture,
                &vp.enumerator,
                &in_desc,
                Some(&mut iv),
            )?;
            self.video_device.CreateVideoProcessorOutputView(
                &nv12,
                &vp.enumerator,
                &out_desc,
                Some(&mut ov),
            )?;
        }
        let ov = ov.ok_or(EncodeError::InvalidConfig("no output view"))?;
        let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: ManuallyDrop::new(iv),
            ..Default::default()
        }];
        // SAFETY: views and processor are valid; the stream's input view is released below.
        let r = unsafe {
            self.video_context
                .VideoProcessorBlt(&vp.processor, &ov, 0, &streams)
        };
        // SAFETY: dropped exactly once.
        unsafe { ManuallyDrop::drop(&mut streams[0].pInputSurface) };
        r?;
        Ok(nv12)
    }

    fn video_processor(&self, input: (u32, u32)) -> Result<VideoProcessor, EncodeError> {
        let rate = DXGI_RATIONAL {
            Numerator: self.cfg.fps,
            Denominator: 1,
        };
        let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: input.0,
            InputHeight: input.1,
            OutputFrameRate: rate,
            OutputWidth: self.size.0,
            OutputHeight: self.size.1,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        };
        // SAFETY: plain COM calls with valid descriptors.
        unsafe {
            let enumerator = self.video_device.CreateVideoProcessorEnumerator(&desc)?;
            let processor = self.video_device.CreateVideoProcessor(&enumerator, 0)?;
            let vc = &self.video_context;
            vc.VideoProcessorSetStreamFrameFormat(
                &processor,
                0,
                D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            );
            vc.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            // Input: full-range RGB (all bits 0). Output: YCbCr BT.709 (bit 2), 16-235 (bits 4-5 = 1).
            let rgb_full = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 };
            let bt709_limited = D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                _bitfield: (1 << 2) | (1 << 4),
            };
            vc.VideoProcessorSetStreamColorSpace(&processor, 0, &rgb_full);
            vc.VideoProcessorSetOutputColorSpace(&processor, &bt709_limited);
            let (x, y, w, h) = letterbox(input, self.size);
            let dest = RECT {
                left: x as i32,
                top: y as i32,
                right: (x + w) as i32,
                bottom: (y + h) as i32,
            };
            vc.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&dest));
            // Given as YCbCr: an RGB colour came out as luma 0 instead of 16 (NVIDIA).
            let black = D3D11_VIDEO_COLOR {
                Anonymous: D3D11_VIDEO_COLOR_0 {
                    YCbCr: D3D11_VIDEO_COLOR_YCbCrA {
                        Y: 16.0 / 255.0,
                        Cb: 128.0 / 255.0,
                        Cr: 128.0 / 255.0,
                        A: 1.0,
                    },
                },
            };
            vc.VideoProcessorSetOutputBackgroundColor(&processor, true, &black);
            Ok(VideoProcessor {
                input,
                enumerator,
                processor,
            })
        }
    }

    /// Software-encoder path: NV12 texture -> tightly packed system-memory buffer.
    fn read_back(&mut self, nv12: &ID3D11Texture2D) -> Result<IMFMediaBuffer, EncodeError> {
        let (w, h) = (self.size.0 as usize, self.size.1 as usize);
        if self.staging.is_none() {
            self.staging = Some(texture(
                &self.device,
                w as u32,
                h as u32,
                D3D11_USAGE_STAGING,
                0,
                D3D11_CPU_ACCESS_READ.0 as u32,
            )?);
        }
        let staging = self.staging.as_ref().expect("just set");
        let len = w * h * 3 / 2;
        // SAFETY: same-size NV12 textures on one device; the mapping is read only within its
        // pitch-bounded rows (NV12 maps as `h` luma rows then `h/2` chroma rows, each `RowPitch`
        // apart), the MF buffer is written within `len`, and both are unlocked afterwards.
        unsafe {
            self.context.CopyResource(staging, nv12);
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
            let buffer = MFCreateMemoryBuffer(len as u32)?;
            let mut dst = std::ptr::null_mut();
            if let Err(e) = buffer.Lock(&mut dst, None, None) {
                self.context.Unmap(staging, 0);
                return Err(e.into());
            }
            for row in 0..h + h / 2 {
                std::ptr::copy_nonoverlapping(
                    (m.pData as *const u8).add(row * m.RowPitch as usize),
                    dst.add(row * w),
                    w,
                );
            }
            self.context.Unmap(staging, 0);
            buffer.Unlock()?;
            buffer.SetCurrentLength(len as u32)?;
            Ok(buffer)
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        if let Some(a) = &self.mft.activate {
            // SAFETY: plain COM call; the transform is not used afterwards.
            let _ = unsafe { a.ShutdownObject() };
        }
    }
}

/// Where an `input`-sized picture goes in an `out`-sized one: centred, aspect ratio kept,
/// as `(x, y, w, h)` on even coordinates (NV12). Gaps of a few pixels (rounding) are filled.
fn letterbox(input: (u32, u32), out: (u32, u32)) -> (u32, u32, u32, u32) {
    let (iw, ih) = (u64::from(input.0.max(1)), u64::from(input.1.max(1)));
    let (ow, oh) = (u64::from(out.0), u64::from(out.1));
    let fit = |v: u64, max: u64| match (v & !1).max(2) {
        v if v + 8 >= max => max as u32,
        v => v as u32,
    };
    let (w, h) = if iw * oh > ow * ih {
        (out.0, fit(ih * ow / iw, oh))
    } else {
        (fit(iw * oh / ih, ow), out.1)
    };
    (((out.0 - w) / 2) & !1, ((out.1 - h) / 2) & !1, w, h)
}

fn init() -> Result<(), EncodeError> {
    // SAFETY: plain call; S_FALSE / RPC_E_CHANGED_MODE (thread already has an apartment) are fine.
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    static STARTED: OnceLock<windows::core::Result<()>> = OnceLock::new();
    // SAFETY: plain call, once per process.
    STARTED
        .get_or_init(|| unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) })
        .clone()?;
    Ok(())
}

fn texture(
    device: &ID3D11Device,
    w: u32,
    h: u32,
    usage: D3D11_USAGE,
    bind: u32,
    cpu: u32,
) -> Result<ID3D11Texture2D, EncodeError> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_NV12,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: usage,
        BindFlags: bind,
        CPUAccessFlags: cpu,
        MiscFlags: 0,
    };
    let mut t = None;
    // SAFETY: valid descriptor (even NV12 size), out-pointer is a local.
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut t)) }?;
    t.ok_or(EncodeError::InvalidConfig("no texture"))
}

fn adapter_vendor(device: &ID3D11Device) -> Option<u32> {
    // SAFETY: plain COM calls.
    let desc = unsafe {
        device
            .cast::<IDXGIDevice>()
            .ok()?
            .GetAdapter()
            .ok()?
            .GetDesc()
            .ok()?
    };
    Some(desc.VendorId)
}

/// Whether an MFT's `MFT_ENUM_HARDWARE_VENDOR_ID_Attribute` ("VEN_10DE") matches the
/// device's PCI vendor; unknown on either side counts as a match.
fn vendor_matches(mft_vendor: Option<&str>, device_vendor: Option<u32>) -> bool {
    let mft = mft_vendor.and_then(|v| u32::from_str_radix(v.strip_prefix("VEN_")?, 16).ok());
    mft.is_none() || device_vendor.is_none() || mft == device_vendor
}

/// Hardware H.264 encoder activates for the device's GPU vendor (best first, per
/// `MFT_ENUM_FLAG_SORTANDFILTER`), with their friendly names. `MFTEnumEx` reports no adapter
/// LUIDs, so on hybrid machines (AMD iGPU + NVIDIA dGPU here) the vendor is what keeps us
/// from opening the other GPU's encoder.
fn hardware_encoders(vendor: Option<u32>) -> Vec<(IMFActivate, String)> {
    let output = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
    };
    let mut ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut n = 0u32;
    // SAFETY: out-pointers are valid locals.
    let r = unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG(MFT_ENUM_FLAG_HARDWARE.0 | MFT_ENUM_FLAG_SORTANDFILTER.0),
            None,
            Some(&output),
            &mut ptr,
            &mut n,
        )
    };
    if r.is_err() || ptr.is_null() {
        return Vec::new();
    }
    // SAFETY: MFTEnumEx returned `n` activates in a CoTaskMem array that we now own; each
    // element is moved out before the array is freed.
    let list: Vec<IMFActivate> = unsafe {
        let v = std::slice::from_raw_parts_mut(ptr, n as usize)
            .iter_mut()
            .filter_map(Option::take)
            .collect();
        CoTaskMemFree(Some(ptr as *const _));
        v
    };
    list.into_iter()
        .filter(|a| {
            let v = string_attr(a, &MFT_ENUM_HARDWARE_VENDOR_ID_Attribute);
            vendor_matches(v.as_deref(), vendor)
        })
        .map(|a| {
            let name = string_attr(&a, &MFT_FRIENDLY_NAME_Attribute)
                .unwrap_or_else(|| "hardware H.264 encoder".into());
            (a, name)
        })
        .collect()
}

fn string_attr(a: &IMFAttributes, key: &GUID) -> Option<String> {
    let mut p = PWSTR::null();
    let mut len = 0;
    // SAFETY: MF allocates the string with CoTaskMemAlloc; we copy it and free it.
    unsafe {
        a.GetAllocatedString(key, &mut p, &mut len).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

fn open_hardware(
    activate: IMFActivate,
    name: String,
    manager: &IMFDXGIDeviceManager,
    cfg: &EncoderConfig,
    size: (u32, u32),
) -> Result<Mft, EncodeError> {
    // SAFETY: plain COM call.
    let t: IMFTransform = unsafe { activate.ActivateObject() }?;
    let r = configure(t, Some(activate.clone()), Some(manager), name, cfg, size);
    if r.is_err() {
        // SAFETY: plain COM call; the transform is dropped.
        let _ = unsafe { activate.ShutdownObject() };
    }
    r
}

fn configure(
    t: IMFTransform,
    activate: Option<IMFActivate>,
    manager: Option<&IMFDXGIDeviceManager>,
    name: String,
    cfg: &EncoderConfig,
    (w, h): (u32, u32),
) -> Result<Mft, EncodeError> {
    let mut events = None;
    if let Some(m) = manager {
        // SAFETY: plain COM calls; the manager pointer stays valid (held by the Encoder).
        unsafe {
            let attrs = t.GetAttributes()?;
            if attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
                attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
                events = Some(t.cast::<IMFMediaEventGenerator>()?);
            }
            t.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, m.as_raw() as usize)?;
        }
    }
    let (mut in_id, mut out_id) = (0u32, 0u32);
    // SAFETY: one-element out arrays; E_NOTIMPL means ids are 0.
    let _ = unsafe {
        t.GetStreamIDs(
            std::slice::from_mut(&mut in_id),
            std::slice::from_mut(&mut out_id),
        )
    };

    let codec = t.cast::<ICodecAPI>().ok();
    if let Some(c) = &codec {
        // Best effort: an encoder lacking one of these still works.
        set_codec(
            c,
            &CODECAPI_AVEncCommonRateControlMode,
            var_u32(eAVEncCommonRateControlMode_CBR.0 as u32),
        );
        set_codec(
            c,
            &CODECAPI_AVEncCommonMeanBitRate,
            var_u32(cfg.bitrate_kbps.saturating_mul(1000)),
        );
        set_codec(c, &CODECAPI_AVLowLatencyMode, var_true());
        set_codec(c, &CODECAPI_AVEncMPVDefaultBPictureCount, var_u32(0));
        let gop_frames = cfg.fps * gop().as_secs() as u32;
        set_codec(c, &CODECAPI_AVEncMPVGOPSize, var_u32(gop_frames));
    }

    let pack = |a: u32, b: u32| ((a as u64) << 32) | b as u64;
    // SAFETY: plain MF calls on freshly created media types.
    let seq_header = unsafe {
        let video = |subtype: &GUID| -> windows::core::Result<IMFMediaType> {
            let ty = MFCreateMediaType()?;
            ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            ty.SetGUID(&MF_MT_SUBTYPE, subtype)?;
            ty.SetUINT64(&MF_MT_FRAME_SIZE, pack(w, h))?;
            ty.SetUINT64(&MF_MT_FRAME_RATE, pack(cfg.fps, 1))?;
            ty.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
            ty.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            ty.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
            ty.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
            ty.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
            ty.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
            Ok(ty)
        };
        let out = video(&MFVideoFormat_H264)?;
        out.SetUINT32(&MF_MT_AVG_BITRATE, cfg.bitrate_kbps.saturating_mul(1000))?;
        out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Main.0 as u32)?;
        t.SetOutputType(out_id, &out, 0)?;
        t.SetInputType(in_id, &video(&MFVideoFormat_NV12)?, 0)?;

        let mut header = Vec::new();
        if let Ok(cur) = t.GetOutputCurrentType(out_id) {
            if let Ok(n) = cur.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) {
                header.resize(n as usize, 0);
                if cur
                    .GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut header, None)
                    .is_err()
                {
                    header.clear();
                }
            }
        }
        header
    };

    // SAFETY: plain COM calls.
    let info = unsafe { t.GetOutputStreamInfo(out_id) }?;
    let provides = info.dwFlags
        & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32
        != 0;
    let out_sample = if provides {
        None
    } else {
        // SAFETY: plain MF calls. Size: the MFT's hint, at least one raw frame.
        unsafe {
            let s = MFCreateSample()?;
            s.AddBuffer(&MFCreateMemoryBuffer(info.cbSize.max(w * h * 3 / 2))?)?;
            Some(s)
        }
    };
    // SAFETY: plain COM calls.
    unsafe {
        t.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        t.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
    }
    Ok(Mft {
        transform: t,
        activate,
        codec,
        events,
        gpu_input: manager.is_some(),
        in_id,
        out_id,
        out_sample,
        name,
        seq_header,
    })
}

fn var_u32(v: u32) -> VARIANT {
    let mut var = VARIANT::default();
    // SAFETY: filling the plain-data arm of a zeroed VARIANT; VT_UI4 owns nothing.
    unsafe {
        let inner = &mut *var.Anonymous.Anonymous;
        inner.vt = VT_UI4;
        inner.Anonymous.ulVal = v;
    }
    var
}

fn var_true() -> VARIANT {
    let mut var = VARIANT::default();
    // SAFETY: as in `var_u32`; VT_BOOL owns nothing.
    unsafe {
        let inner = &mut *var.Anonymous.Anonymous;
        inner.vt = VT_BOOL;
        inner.Anonymous.boolVal = VARIANT_TRUE;
    }
    var
}

fn set_codec(c: &ICodecAPI, key: &GUID, v: VARIANT) -> bool {
    // SAFETY: key and value are valid for the duration of the call.
    unsafe { c.SetValue(key, &v) }.is_ok()
}

/// NAL units of an Annex B byte stream (3- or 4-byte start codes), without start codes and
/// trailing zero bytes. Bytes before the first start code are ignored.
pub fn annexb_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new(); // (start code offset, payload offset)
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push((i, i + 3));
            i += 3;
        } else {
            i += 1;
        }
    }
    starts
        .iter()
        .enumerate()
        .filter_map(|(k, &(_, s))| {
            let end = starts.get(k + 1).map_or(data.len(), |&(sc, _)| sc);
            let mut nal = &data[s..end];
            while let [rest @ .., 0] = nal {
                nal = rest;
            }
            (!nal.is_empty()).then_some(nal)
        })
        .collect()
}

/// Annex B -> 4-byte big-endian length-prefixed NAL units (all NALs kept).
pub fn annexb_to_avcc(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    for nal in annexb_nals(data) {
        out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
        out.extend_from_slice(nal);
    }
    out
}

/// Frame payload for AirPlay: AVCC without SPS (7), PPS (8) and AUD (9); keyframe = has IDR (5).
fn frame_nals(annexb: &[u8]) -> (Vec<u8>, bool) {
    let mut out = Vec::with_capacity(annexb.len());
    let mut key = false;
    for nal in annexb_nals(annexb) {
        match nal[0] & 0x1f {
            7..=9 => continue,
            5 => key = true,
            _ => {}
        }
        out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
        out.extend_from_slice(nal);
    }
    (out, key)
}

/// AVCDecoderConfigurationRecord with one SPS and one PPS, 4-byte NAL lengths; empty if
/// either is missing.
pub fn avcc_record(sps: &[u8], pps: &[u8]) -> Vec<u8> {
    if sps.len() < 4 || pps.is_empty() {
        return Vec::new();
    }
    let mut r = vec![1, sps[1], sps[2], sps[3], 0xFF, 0xE1];
    r.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    r.extend_from_slice(sps);
    r.push(1);
    r.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    r.extend_from_slice(pps);
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A white square in a 16:9 picture: white in the middle, black (Y 16, neutral chroma) bars.
    #[test]
    fn other_aspect_ratio_gets_black_bars() {
        let cfg = EncoderConfig {
            width: 640,
            height: 360,
            fps: 30,
            bitrate_kbps: 1000,
        };
        let Ok(mut enc) = Encoder::new(cfg) else {
            eprintln!("SKIPPED: no D3D11 H.264 encoder");
            return;
        };
        let mut f = Frame::black(enc.device(), 200, 200).unwrap();
        let mut rtv = None;
        // SAFETY: the texture is a render target on the encoder's device.
        unsafe {
            enc.device
                .CreateRenderTargetView(&f.texture, None, Some(&mut rtv))
                .unwrap();
            enc.context
                .ClearRenderTargetView(rtv.as_ref().unwrap(), &[1.0; 4]);
        }
        f.pts = Duration::ZERO;
        let nv12 = enc.convert_nv12(&f).unwrap();
        let buf = enc.read_back(&nv12).unwrap();
        let mut p = std::ptr::null_mut();
        // SAFETY: tightly packed 640x360 NV12, copied while locked.
        let px = unsafe {
            buf.Lock(&mut p, None, None).unwrap();
            let v = std::slice::from_raw_parts(p, 640 * 360 * 3 / 2).to_vec();
            buf.Unlock().unwrap();
            v
        };
        let luma = |x: usize, y: usize| px[y * 640 + x];
        assert!(luma(320, 180) > 225, "centre {}", luma(320, 180));
        let chroma = |x: usize| &px[640 * 360 + 90 * 640 + x..][..2];
        eprintln!("{} {:?} {:?}", luma(20, 180), chroma(20), chroma(320));
        for x in [20, 120, 520, 620] {
            assert!((14..=18).contains(&luma(x, 180)), "x {x}: {}", luma(x, 180));
        }
        for c in [chroma(20), chroma(320)].concat() {
            assert!((126..=130).contains(&c), "chroma {c}");
        }
    }

    #[test]
    fn gop_override_is_parsed_and_clamped() {
        let secs = |v| gop_from(v).as_secs();
        assert_eq!(secs(None), 2);
        assert_eq!(secs(Some("10")), 10);
        assert_eq!(secs(Some("0")), 1);
        assert_eq!(secs(Some("x")), 2);
    }

    #[test]
    fn letterbox_keeps_aspect_and_ignores_rounding() {
        let out = (1920, 1080);
        assert_eq!(letterbox((2560, 1440), out), (0, 0, 1920, 1080));
        assert_eq!(letterbox((1000, 1000), out), (420, 0, 1080, 1080));
        assert_eq!(letterbox((3440, 1440), out), (0, 138, 1920, 802));
        assert_eq!(letterbox((3440, 1440), (1920, 802)), (0, 0, 1920, 802));
        assert_eq!(letterbox((1, 5000), out), (958, 0, 2, 1080));
        assert_eq!(letterbox((0, 0), out).3, 1080);
    }

    #[test]
    fn annexb_to_avcc_handles_3_and_4_byte_start_codes() {
        let annexb = [
            0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 4, 5, 6, 0,
        ];
        assert_eq!(
            annexb_to_avcc(&annexb),
            [0, 0, 0, 3, 0x67, 1, 2, 0, 0, 0, 2, 0x68, 3, 0, 0, 0, 4, 0x65, 4, 5, 6]
        );
    }

    #[test]
    fn annexb_edge_cases() {
        assert!(annexb_to_avcc(&[]).is_empty());
        assert!(annexb_to_avcc(&[0, 0, 0, 1]).is_empty());
        assert!(annexb_to_avcc(&[9, 9, 9]).is_empty(), "no start code");
        // Emulation-prevented payload (00 00 03) stays intact.
        assert_eq!(
            annexb_to_avcc(&[0, 0, 1, 0x41, 0, 0, 3, 1]),
            [0, 0, 0, 5, 0x41, 0, 0, 3, 1]
        );
    }

    #[test]
    fn frame_nals_strips_parameter_sets_and_flags_idr() {
        let au = [
            0, 0, 0, 1, 9, 0xF0, 0, 0, 0, 1, 0x67, 1, 2, 3, 0, 0, 1, 0x68, 4, 0, 0, 1, 0x65, 7,
        ];
        assert_eq!(frame_nals(&au), (vec![0, 0, 0, 2, 0x65, 7], true));
        assert_eq!(
            frame_nals(&[0, 0, 1, 0x41, 7]),
            (vec![0, 0, 0, 2, 0x41, 7], false)
        );
    }

    #[test]
    fn wait_for_times_out_when_idle() {
        let start = Instant::now();
        let r = wait_for(Duration::from_millis(30), || Ok(Step::Idle));
        assert!(matches!(r, Err(EncodeError::Timeout)));
        let took = start.elapsed();
        assert!(
            took >= Duration::from_millis(30) && took < Duration::from_secs(2),
            "{took:?}"
        );
    }

    #[test]
    fn wait_for_notices_quick_readiness_without_a_sleep_tick() {
        // Ready 1 ms in: inside the yield-only window, so no 1 ms (or 15.6 ms) sleep overshoot.
        let start = Instant::now();
        let mut polls = 0u32;
        wait_for(Duration::from_secs(1), || {
            polls += 1;
            Ok(if start.elapsed() >= Duration::from_millis(1) {
                Step::Done
            } else {
                Step::Idle
            })
        })
        .unwrap();
        let took = start.elapsed();
        assert!(took < Duration::from_millis(10), "{took:?}");
        assert!(polls > 2, "yield phase polls repeatedly ({polls})");
    }

    #[test]
    fn wait_for_returns_done_and_keeps_polling_on_progress() {
        let mut n = 0;
        let r = wait_for(Duration::from_millis(10), || {
            n += 1;
            Ok(if n < 5 { Step::Progress } else { Step::Done })
        });
        assert!(r.is_ok());
        assert_eq!(n, 5);
    }

    #[test]
    fn mf_error_event_surfaces_as_error_not_hang() {
        use windows::Win32::Foundation::{E_FAIL, S_OK};
        use windows::Win32::Graphics::Dxgi::DXGI_ERROR_DEVICE_REMOVED;
        // Injected MEError carrying device-removed: wait_for returns it immediately.
        let start = Instant::now();
        let r = wait_for(Duration::from_secs(10), || {
            classify(MEError, DXGI_ERROR_DEVICE_REMOVED).map(|_| Step::Progress)
        });
        assert!(matches!(r, Err(EncodeError::DeviceLost(_))), "{r:?}");
        assert!(start.elapsed() < Duration::from_secs(1));
        // MEError with a success status is still an error.
        assert!(
            matches!(classify(MEError, S_OK), Err(EncodeError::Windows(e)) if e.code() == E_FAIL)
        );
        // Failed status on any event is an error; normal events classify.
        assert!(classify(METransformNeedInput, E_FAIL).is_err());
        assert_eq!(
            classify(METransformNeedInput, S_OK).unwrap(),
            Event::NeedInput
        );
        assert_eq!(
            classify(METransformHaveOutput, S_OK).unwrap(),
            Event::HaveOutput
        );
        assert_eq!(
            classify(METransformDrainComplete, S_OK).unwrap(),
            Event::DrainComplete
        );
        assert_eq!(classify(METransformMarker, S_OK).unwrap(), Event::Other);
    }

    #[test]
    fn device_lost_hresults_map_to_device_lost() {
        use windows::Win32::Foundation::E_FAIL;
        use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_RESET};
        for h in [DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_DEVICE_HUNG] {
            assert!(matches!(
                EncodeError::from(windows::core::Error::from(h)),
                EncodeError::DeviceLost(_)
            ));
        }
        assert!(matches!(
            EncodeError::from(windows::core::Error::from(E_FAIL)),
            EncodeError::Windows(_)
        ));
    }

    #[test]
    fn vendor_filter() {
        assert!(vendor_matches(Some("VEN_10DE"), Some(0x10de)));
        assert!(!vendor_matches(Some("VEN_1002"), Some(0x10de)));
        assert!(vendor_matches(None, Some(0x10de)));
        assert!(vendor_matches(Some("VEN_1002"), None));
    }

    #[test]
    fn avcc_record_layout() {
        let r = avcc_record(&[0x67, 77, 0, 40, 9], &[0x68, 1]);
        assert_eq!(
            r,
            [1, 77, 0, 40, 0xFF, 0xE1, 0, 5, 0x67, 77, 0, 40, 9, 1, 0, 2, 0x68, 1]
        );
        assert!(avcc_record(&[], &[0x68]).is_empty());
    }
}
