use crate::settings::{Codec, Quality};
use std::path::Path;
use std::time::{Duration, Instant};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use windows::core::{implement, Interface, Ref, GUID, IUnknown, PCWSTR};
use windows::Win32::Foundation::{E_NOTIMPL, LUID};
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::VARIANT;

pub const HNS: i64 = 10_000_000;
const AUDIO_RATE: i64 = 48_000;
const AUDIO_TICK_HNS: i64 = HNS / 100;

fn e(what: &str) -> impl Fn(windows::core::Error) -> String + '_ {
    move |err| format!("{what}: {err}")
}

fn pack(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | lo as u64
}

fn codec_name(c: Codec) -> &'static str {
    match c {
        Codec::Hevc => "HEVC",
        Codec::Av1 => "AV1",
        Codec::H264 => "H.264",
    }
}

fn codec_guid(c: Codec) -> GUID {
    match c {
        // `route` sends AV1 to ffmpeg
        Codec::Hevc | Codec::Av1 => MFVideoFormat_HEVC,
        Codec::H264 => MFVideoFormat_H264,
    }
}

fn attrs(n: u32) -> Result<IMFAttributes, String> {
    let mut a = None;
    unsafe { MFCreateAttributes(&mut a, n) }.map_err(e("MFCreateAttributes"))?;
    a.ok_or_else(|| "MFCreateAttributes returned nothing".to_string())
}

fn media_type() -> Result<IMFMediaType, String> {
    unsafe { MFCreateMediaType() }.map_err(e("MFCreateMediaType"))
}

pub fn has_hardware_encoder(codec: Codec, luid: LUID) -> Result<(), String> {
    let none = || format!("no hardware {} encoder available", codec_name(codec));
    let filter = attrs(1)?;
    unsafe { filter.SetUINT64(&MFT_ENUM_ADAPTER_LUID, pack(luid.HighPart as u32, luid.LowPart)) }
        .map_err(e("set adapter LUID"))?;
    let out = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: codec_guid(codec) };
    let (mut list, mut n) = (std::ptr::null_mut(), 0u32);
    unsafe {
        MFTEnum2(MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER, None, Some(&out), &filter, &mut list, &mut n)
    }
    .map_err(|_| none())?;
    unsafe {
        for i in 0..n as usize {
            drop(std::ptr::read(list.add(i)));
        }
        CoTaskMemFree(Some(list as *const _));
    }
    if n == 0 {
        Err(none())
    } else {
        Ok(())
    }
}

/// Marks a pooled texture reusable once Media Foundation drops its last reference to the sample.
#[implement(IMFAsyncCallback)]
struct SlotFree(Arc<AtomicBool>);

impl IMFAsyncCallback_Impl for SlotFree_Impl {
    fn GetParameters(&self, _: *mut u32, _: *mut u32) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn Invoke(&self, _: Ref<IMFAsyncResult>) -> windows::core::Result<()> {
        self.0.store(true, Ordering::Release);
        Ok(())
    }
}

pub struct Writer {
    sw: IMFSinkWriter,
    video: u32,
    audio: Option<u32>,
    start: Instant,
    frame_hns: i64,
    audio_frames: i64,
    audio_offset: Option<i64>,
    /// Total time spent paused; video timestamps subtract it (audio is counted in samples, so a pause drops none).
    pub paused: Duration,
    pub error: Option<String>,
}

// SAFETY: MF/D3D objects here are free-threaded (MTA) and every access goes through the shared Mutex.
unsafe impl Send for Writer {}

pub struct Format {
    pub codec: Codec,
    pub quality: Quality,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub audio: bool,
}

impl Writer {
    pub fn new(device: &ID3D11Device, f: &Format, out: &Path, start: Instant) -> Result<Writer, String> {
        let mut token = 0;
        let mut mgr = None;
        unsafe { MFCreateDXGIDeviceManager(&mut token, &mut mgr) }.map_err(e("MFCreateDXGIDeviceManager"))?;
        let mgr = mgr.ok_or("MFCreateDXGIDeviceManager returned nothing")?;
        unsafe { mgr.ResetDevice(device, token) }.map_err(e("IMFDXGIDeviceManager::ResetDevice"))?;

        let a = attrs(4)?;
        unsafe {
            // Throttling made WriteSample block for 200-400 ms bursts at 4K60 (avg 45 fps); pacing is ours.
            a.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1).map_err(e("disable throttling"))?;
            a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1).map_err(e("enable hardware transforms"))?;
            a.SetUnknown(&MF_SINK_WRITER_D3D_MANAGER, &mgr).map_err(e("set D3D manager"))?;
            // shortcut: the fragmented sink rejects HEVC at BeginWriting (0xC00D36B4), so native HEVC stays a plain MP4 (not crash-safe).
            let container = if f.codec == Codec::H264 { MFTranscodeContainerType_FMPEG4 } else { MFTranscodeContainerType_MPEG4 };
            a.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &container).map_err(e("set container"))?;
        }
        let url: Vec<u16> = out.as_os_str().to_string_lossy().encode_utf16().chain([0]).collect();
        let sw = unsafe { MFCreateSinkWriterFromURL(PCWSTR(url.as_ptr()), None, &a) }.map_err(e("create MP4 writer"))?;

        let video = Self::add_video(&sw, f)?;
        let audio = if f.audio { Some(Self::add_audio(&sw)?) } else { None };
        Self::set_rate_control(&sw, video, f)?;
        unsafe { sw.BeginWriting() }.map_err(e("BeginWriting"))?;
        Ok(Writer { sw, video, audio, start, frame_hns: HNS / f.fps as i64, audio_frames: 0, audio_offset: None, paused: Duration::ZERO, error: None })
    }

    fn add_video(sw: &IMFSinkWriter, f: &Format) -> Result<u32, String> {
        let common = |t: &IMFMediaType, sub: &GUID| -> Result<(), String> {
            unsafe {
                t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(e("major type"))?;
                t.SetGUID(&MF_MT_SUBTYPE, sub).map_err(e("subtype"))?;
                t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).map_err(e("interlace"))?;
                t.SetUINT64(&MF_MT_FRAME_SIZE, pack(f.width, f.height)).map_err(e("frame size"))?;
                t.SetUINT64(&MF_MT_FRAME_RATE, pack(f.fps, 1)).map_err(e("frame rate"))?;
                t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1)).map_err(e("pixel aspect"))?;
            }
            Ok(())
        };
        let out = media_type()?;
        common(&out, &codec_guid(f.codec))?;
        unsafe { out.SetUINT32(&MF_MT_AVG_BITRATE, fallback_bitrate(f)) }.map_err(e("bitrate"))?;
        if f.codec == Codec::H264 {
            // NVENC's MFT defaults to Constrained Baseline (no CABAC/B-frames: much larger files).
            unsafe { out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32) }.map_err(e("h264 profile"))?;
        }
        let inp = media_type()?;
        common(&inp, &MFVideoFormat_NV12)?;
        unsafe {
            inp.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32).map_err(e("yuv matrix"))?;
            inp.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32).map_err(e("nominal range"))?;
        }
        let idx = unsafe { sw.AddStream(&out) }.map_err(e("add video stream"))?;
        unsafe { sw.SetInputMediaType(idx, &inp, None) }
            .map_err(|err| format!("no hardware {} encoder available ({err})", codec_name(f.codec)))?;
        Ok(idx)
    }

    fn add_audio(sw: &IMFSinkWriter) -> Result<u32, String> {
        let set = |t: &IMFMediaType, sub: &GUID, bits: u32, align: u32, bps: u32| -> Result<(), String> {
            unsafe {
                t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).map_err(e("audio major"))?;
                t.SetGUID(&MF_MT_SUBTYPE, sub).map_err(e("audio subtype"))?;
                t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, AUDIO_RATE as u32).map_err(e("audio rate"))?;
                t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2).map_err(e("audio channels"))?;
                t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, bits).map_err(e("audio bits"))?;
                t.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, align).map_err(e("audio align"))?;
                t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bps).map_err(e("audio bytes/s"))?;
            }
            Ok(())
        };
        let out = media_type()?;
        set(&out, &MFAudioFormat_AAC, 16, 1, 20_000)?;
        unsafe {
            out.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0).map_err(e("aac payload"))?;
            out.SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29).map_err(e("aac profile"))?;
        }
        let inp = media_type()?;
        set(&inp, &MFAudioFormat_Float, 32, 8, (AUDIO_RATE * 8) as u32)?;
        let idx = unsafe { sw.AddStream(&out) }.map_err(e("add audio stream"))?;
        unsafe { sw.SetInputMediaType(idx, &inp, None) }.map_err(e("AAC encoder input"))?;
        Ok(idx)
    }

    fn set_rate_control(sw: &IMFSinkWriter, video: u32, f: &Format) -> Result<(), String> {
        let ex: IMFSinkWriterEx = sw.cast().map_err(e("IMFSinkWriterEx"))?;
        for i in 0.. {
            let (mut cat, mut t) = (GUID::zeroed(), None);
            if unsafe { ex.GetTransformForStream(video, i, Some(&mut cat), &mut t) }.is_err() {
                return Err("video encoder transform not found".into());
            }
            if cat != MFT_CATEGORY_VIDEO_ENCODER {
                continue;
            }
            let t = t.ok_or("encoder transform missing")?;
            // ENABLE_HARDWARE_TRANSFORMS only prefers hardware; MF may still have loaded the software MFT.
            let hardware = unsafe { t.GetAttributes() }.is_ok_and(|a| unsafe {
                a.GetStringLength(&MFT_ENUM_HARDWARE_URL_Attribute).is_ok() || a.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) == 1
            });
            if !hardware {
                return Err(format!("no hardware {} encoder available", codec_name(f.codec)));
            }
            let api: ICodecAPI = t.cast().map_err(e("ICodecAPI"))?;
            let q = match f.quality {
                Quality::Small => 50u32,
                Quality::Balanced => 70,
                Quality::High => 85,
            };
            let set = |k: &GUID, v: u32| unsafe { api.SetValue(k, &VARIANT::from(v)) };
            let quality = set(&CODECAPI_AVEncCommonRateControlMode, eAVEncCommonRateControlMode_Quality.0 as u32)
                .and_then(|_| set(&CODECAPI_AVEncCommonQuality, q));
            if quality.is_err() {
                // Untested on this host (NVENC accepts Quality mode): encoder without quality mode gets VBR at the AVG_BITRATE target.
                set(&CODECAPI_AVEncCommonRateControlMode, eAVEncCommonRateControlMode_UnconstrainedVBR.0 as u32)
                    .and_then(|_| set(&CODECAPI_AVEncCommonMeanBitRate, fallback_bitrate(f)))
                    .map_err(e("encoder rate control"))?;
            }
            return Ok(());
        }
        Ok(())
    }

    pub fn write_video(&mut self, tex: &ID3D11Texture2D, slot: &Arc<AtomicBool>, at: Instant) {
        if self.error.is_some() {
            slot.store(true, Ordering::Release);
            return;
        }
        if let Err(err) = self.try_write_video(tex, slot, at) {
            slot.store(true, Ordering::Release);
            self.error = Some(err);
        }
    }

    fn try_write_video(&mut self, tex: &ID3D11Texture2D, slot: &Arc<AtomicBool>, at: Instant) -> Result<(), String> {
        unsafe {
            let buf = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, tex, 0, false).map_err(e("DXGI surface buffer"))?;
            let len = buf.cast::<IMF2DBuffer>().map_err(e("IMF2DBuffer"))?.GetContiguousLength().map_err(e("buffer length"))?;
            buf.SetCurrentLength(len).map_err(e("buffer length"))?;
            let tracked = MFCreateTrackedSample().map_err(e("MFCreateTrackedSample"))?;
            let cb: IMFAsyncCallback = SlotFree(slot.clone()).into();
            tracked.SetAllocator(&cb, None::<&IUnknown>).map_err(e("SetAllocator"))?;
            let s: IMFSample = tracked.cast().map_err(e("IMFSample"))?;
            s.AddBuffer(&buf).map_err(e("add buffer"))?;
            s.SetSampleTime(hns(shifted(at, self.start, self.paused))).map_err(e("sample time"))?;
            s.SetSampleDuration(self.frame_hns).map_err(e("sample duration"))?;
            self.sw.WriteSample(self.video, &s).map_err(e("write video sample"))
        }
    }

    pub fn write_audio(&mut self, samples: &[f32]) {
        let Some(stream) = self.audio else { return };
        if self.error.is_some() {
            return;
        }
        if let Err(err) = self.try_write_audio(stream, samples) {
            self.error = Some(err);
        }
    }

    fn try_write_audio(&mut self, stream: u32, samples: &[f32]) -> Result<(), String> {
        let frames = (samples.len() / 2) as i64;
        // The mixer delivers a chunk when its 10 ms have elapsed, so it began one tick earlier.
        let offset = *self.audio_offset.get_or_insert_with(|| (hns(self.start.elapsed()) - AUDIO_TICK_HNS).max(0));
        let bytes = samples.len() * 4;
        unsafe {
            let buf = MFCreateMemoryBuffer(bytes as u32).map_err(e("audio buffer"))?;
            let mut p = std::ptr::null_mut();
            buf.Lock(&mut p, None, None).map_err(e("lock audio buffer"))?;
            std::ptr::copy_nonoverlapping(samples.as_ptr() as *const u8, p, bytes);
            buf.Unlock().map_err(e("unlock audio buffer"))?;
            buf.SetCurrentLength(bytes as u32).map_err(e("audio length"))?;
            let s = MFCreateSample().map_err(e("MFCreateSample"))?;
            s.AddBuffer(&buf).map_err(e("add audio buffer"))?;
            s.SetSampleTime(offset + self.audio_frames * HNS / AUDIO_RATE).map_err(e("audio time"))?;
            s.SetSampleDuration(frames * HNS / AUDIO_RATE).map_err(e("audio duration"))?;
            self.sw.WriteSample(stream, &s).map_err(e("write audio sample"))?;
        }
        self.audio_frames += frames;
        Ok(())
    }

    pub fn finalize(&mut self) -> Result<(), String> {
        let fin = unsafe { self.sw.Finalize() }.map_err(e("Finalize"));
        match self.error.take() {
            Some(err) => Err(err),
            None => fin,
        }
    }
}

/// Media time of a frame captured at `at`: wall time since start minus time paused.
pub(crate) fn shifted(at: Instant, start: Instant, paused: Duration) -> Duration {
    at.saturating_duration_since(start).saturating_sub(paused)
}

fn hns(d: Duration) -> i64 {
    (d.as_nanos() / 100) as i64
}

/// Unconstrained-VBR fallback target: pixels/s x bits-per-pixel by quality (H.264 needs ~1.6x HEVC).
fn fallback_bitrate(f: &Format) -> u32 {
    let bpp = match f.quality {
        Quality::Small => 0.03,
        Quality::Balanced => 0.05,
        Quality::High => 0.09,
    } * if f.codec == Codec::H264 { 1.6 } else { 1.0 };
    (f.width as f64 * f.height as f64 * f.fps as f64 * bpp).min(u32::MAX as f64) as u32
}
