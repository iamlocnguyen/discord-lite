use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, SampleFormat, Stream, StreamConfig};
use opus1::{Application, Channels, OpusDecoder, OpusEncoder, SampleRate};
use tokio::sync::mpsc;

/// Discord standard Opus audio sample rate (48 kHz).
const DISCORD_SAMPLE_RATE: u32 = 48_000;
/// 20 ms frame size per channel at 48 kHz.
const OPUS_FRAME_SAMPLES: usize = 960;
/// Stereo interleaved frame size (960 * 2 = 1920 f32 samples).
const OPUS_STEREO_SAMPLES: usize = OPUS_FRAME_SAMPLES * 2;
/// Maximum buffered speaker samples (~200 ms stereo) to avoid latency drift.
const MAX_PLAYBACK_BUFFER_SAMPLES: usize = OPUS_STEREO_SAMPLES * 10;

/// Snapshot of available Windows WASAPI input and output device descriptions.
#[derive(Debug, Clone, Default)]
pub struct AudioDeviceInventory {
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
}

/// Enumerates active WASAPI microphone and speaker device names via `cpal 0.18`.
///
/// Uses `DeviceTrait::description()` (the non-deprecated `cpal 0.18` API) and deduplicates names.
pub fn list_audio_devices() -> AudioDeviceInventory {
    let host = cpal::default_host();
    let mut inputs = Vec::new();
    if let Ok(devs) = host.input_devices() {
        for dev in devs {
            if let Ok(desc) = dev.description() {
                let name = desc.to_string();
                if !name.is_empty() && !inputs.contains(&name) {
                    inputs.push(name);
                }
            }
        }
    }
    let mut outputs = Vec::new();
    if let Ok(devs) = host.output_devices() {
        for dev in devs {
            if let Ok(desc) = dev.description() {
                let name = desc.to_string();
                if !name.is_empty() && !outputs.contains(&name) {
                    outputs.push(name);
                }
            }
        }
    }
    AudioDeviceInventory { inputs, outputs }
}

/// Holds the active Windows WASAPI microphone and speaker streams.
///
/// Dropping `AudioEngine` stops and releases both hardware audio devices cleanly.
pub struct AudioEngine {
    input_stream: Mutex<Option<Stream>>,
    output_stream: Mutex<Option<Stream>>,
    mic_tx: mpsc::Sender<Vec<u8>>,
    muted: Arc<AtomicBool>,
    local_speaking: Arc<AtomicBool>,
    playback_buf: Arc<Mutex<VecDeque<f32>>>,
    decoders: Mutex<HashMap<u32, OpusDecoder>>,
    deafened: Arc<AtomicBool>,
}

impl AudioEngine {
    /// Initializes default WASAPI microphone capture and speaker playback.
    ///
    /// Delegates to [`Self::start_with_devices`] using OS default devices.
    #[allow(dead_code)]
    pub fn start(
        muted: Arc<AtomicBool>,
        deafened: Arc<AtomicBool>,
    ) -> Result<(Self, mpsc::Receiver<Vec<u8>>), String> {
        Self::start_with_devices(muted, deafened, None, None)
    }

    /// Initializes WASAPI microphone capture and speaker playback for the chosen device names.
    ///
    /// Falls back to OS default devices if a saved device name is missing or unplugged.
    ///
    /// # Errors
    /// Returns a Vietnamese error message if neither input nor output WASAPI device can open.
    pub fn start_with_devices(
        muted: Arc<AtomicBool>,
        deafened: Arc<AtomicBool>,
        input_name: Option<&str>,
        output_name: Option<&str>,
    ) -> Result<(Self, mpsc::Receiver<Vec<u8>>), String> {
        let host = cpal::default_host();
        let (mic_tx, mic_rx) = mpsc::channel::<Vec<u8>>(32);
        let playback_buf: Arc<Mutex<VecDeque<f32>>> =
            Arc::new(Mutex::new(VecDeque::with_capacity(MAX_PLAYBACK_BUFFER_SAMPLES)));
        let local_speaking = Arc::new(AtomicBool::new(false));

        let input_stream = build_input_stream(
            &host,
            input_name,
            mic_tx.clone(),
            Arc::clone(&muted),
            Arc::clone(&local_speaking),
        )
        .ok();
        let output_stream = build_output_stream(
            &host,
            output_name,
            Arc::clone(&playback_buf),
            Arc::clone(&deafened),
        )
        .ok();

        if input_stream.is_none() && output_stream.is_none() {
            return Err("Không tìm thấy thiết bị Micro hoặc Loa mặc định trên Windows.".to_string());
        }

        if let Some(ref s) = input_stream {
            let _ = s.play();
        }
        if let Some(ref s) = output_stream {
            let _ = s.play();
        }

        Ok((
            Self {
                input_stream: Mutex::new(input_stream),
                output_stream: Mutex::new(output_stream),
                mic_tx,
                muted,
                local_speaking,
                playback_buf,
                decoders: Mutex::new(HashMap::new()),
                deafened,
            },
            mic_rx,
        ))
    }

    /// Hot-swaps the active WASAPI input and output devices without dropping the voice call.
    ///
    /// Releases previous hardware stream handles before opening the newly selected devices
    /// so Windows WASAPI never conflicts on re-opened devices.
    pub fn switch_devices(
        &self,
        input_name: Option<&str>,
        output_name: Option<&str>,
    ) -> Result<(), String> {
        let host = cpal::default_host();

        // Drop existing streams first so Windows releases exclusive/shared device handles cleanly.
        if let Ok(mut guard) = self.input_stream.lock() {
            *guard = None;
        }
        if let Ok(mut guard) = self.output_stream.lock() {
            *guard = None;
        }
        self.local_speaking.store(false, Ordering::Relaxed);

        let new_in = build_input_stream(
            &host,
            input_name,
            self.mic_tx.clone(),
            Arc::clone(&self.muted),
            Arc::clone(&self.local_speaking),
        );
        let new_out = build_output_stream(
            &host,
            output_name,
            Arc::clone(&self.playback_buf),
            Arc::clone(&self.deafened),
        );

        let mut errs = Vec::new();
        match new_in {
            Ok(s) => {
                let _ = s.play();
                if let Ok(mut guard) = self.input_stream.lock() {
                    *guard = Some(s);
                }
            }
            Err(e) => errs.push(format!("Micro: {e}")),
        }
        match new_out {
            Ok(s) => {
                let _ = s.play();
                if let Ok(mut guard) = self.output_stream.lock() {
                    *guard = Some(s);
                }
            }
            Err(e) => errs.push(format!("Loa: {e}")),
        }

        if errs.is_empty() {
            Ok(())
        } else {
            Err(errs.join(" | "))
        }
    }

    /// Returns `true` while local microphone audio exceeds the speech threshold and is unmuted.
    pub fn is_local_speaking(&self) -> bool {
        !self.muted.load(Ordering::Relaxed) && self.local_speaking.load(Ordering::Relaxed)
    }

    /// Decodes an incoming Opus packet for `ssrc` and mixes it into the speaker buffer.
    pub fn push_incoming_opus(&self, ssrc: u32, opus_packet: &[u8]) {
        if self.deafened.load(Ordering::Relaxed) || opus_packet.is_empty() {
            return;
        }

        let mut pcm = [0.0f32; OPUS_STEREO_SAMPLES];
        let decoded_samples = {
            let Ok(mut map) = self.decoders.lock() else {
                return;
            };
            let decoder = map.entry(ssrc).or_insert_with(|| {
                OpusDecoder::new(SampleRate::Hz48000, Channels::Stereo)
                    .expect("Failed to initialize OpusDecoder")
            });
            match decoder.decode(opus_packet, OPUS_FRAME_SAMPLES, &mut pcm) {
                Ok(n) => n * 2,
                Err(_) => return,
            }
        };

        if let Ok(mut buf) = self.playback_buf.lock() {
            if buf.len() + decoded_samples > MAX_PLAYBACK_BUFFER_SAMPLES {
                let excess = (buf.len() + decoded_samples) - MAX_PLAYBACK_BUFFER_SAMPLES;
                let drain_len = excess.min(buf.len());
                buf.drain(..drain_len);
            }
            buf.extend(&pcm[..decoded_samples]);
        }
    }
}

/// Resolves the preferred WASAPI input device by description, falling back to OS default.
fn resolve_input_device(host: &cpal::Host, preferred: Option<&str>) -> Option<Device> {
    if let Some(target) = preferred.map(str::trim).filter(|s| !s.is_empty())
        && let Ok(devs) = host.input_devices()
    {
        for dev in devs {
            if dev.description().is_ok_and(|d| d.to_string() == target) {
                return Some(dev);
            }
        }
    }
    host.default_input_device()
}

/// Resolves the preferred WASAPI output device by description, falling back to OS default.
fn resolve_output_device(host: &cpal::Host, preferred: Option<&str>) -> Option<Device> {
    if let Some(target) = preferred.map(str::trim).filter(|s| !s.is_empty())
        && let Ok(devs) = host.output_devices()
    {
        for dev in devs {
            if dev.description().is_ok_and(|d| d.to_string() == target) {
                return Some(dev);
            }
        }
    }
    host.default_output_device()
}

/// Opens the selected (or default) WASAPI microphone, resamples to 48 kHz stereo, and encodes 20 ms Opus frames.
fn build_input_stream(
    host: &cpal::Host,
    preferred_device: Option<&str>,
    mic_tx: mpsc::Sender<Vec<u8>>,
    muted: Arc<AtomicBool>,
    local_speaking: Arc<AtomicBool>,
) -> Result<Stream, String> {
    let device = resolve_input_device(host, preferred_device)
        .ok_or_else(|| "No default input device".to_string())?;
    let supported = device
        .default_input_config()
        .map_err(|e| e.to_string())?;
    let sample_format = supported.sample_format();
    let config: StreamConfig = supported.into();

    let in_rate = config.sample_rate;
    let in_channels = usize::from(config.channels.max(1));

    let encoder = OpusEncoder::new(SampleRate::Hz48000, Channels::Stereo, Application::Voip)
        .map_err(|e| format!("OpusEncoder init error: {e:?}"))?;

    let state = Arc::new(Mutex::new(MicEncoderState {
        encoder,
        pcm_48k: Vec::with_capacity(OPUS_STEREO_SAMPLES * 2),
        out_buf: [0u8; 1276],
        resample_pos: 0.0,
        last_voice_at: None,
    }));

    let err_fn = |err| tracing::warn!(error = %err, "WASAPI input stream error");

    match sample_format {
        SampleFormat::F32 => {
            let st = Arc::clone(&state);
            let spk = Arc::clone(&local_speaking);
            device
                .build_input_stream(
                    config,
                    move |data: &[f32], _| {
                        process_mic_samples(data, in_channels, in_rate, &muted, &spk, &st, &mic_tx);
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| e.to_string())
        }
        SampleFormat::I16 => {
            let st = Arc::clone(&state);
            let spk = Arc::clone(&local_speaking);
            device
                .build_input_stream(
                    config,
                    move |data: &[i16], _| {
                        let f32_data: Vec<f32> =
                            data.iter().map(|&s| f32::from(s) / 32768.0).collect();
                        process_mic_samples(&f32_data, in_channels, in_rate, &muted, &spk, &st, &mic_tx);
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| e.to_string())
        }
        SampleFormat::U16 => {
            let st = Arc::clone(&state);
            let spk = Arc::clone(&local_speaking);
            device
                .build_input_stream(
                    config,
                    move |data: &[u16], _| {
                        let f32_data: Vec<f32> = data
                            .iter()
                            .map(|&s| (f32::from(s) - 32768.0) / 32768.0)
                            .collect();
                        process_mic_samples(&f32_data, in_channels, in_rate, &muted, &spk, &st, &mic_tx);
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| e.to_string())
        }
        _ => Err("Unsupported microphone sample format".to_string()),
    }
}

struct MicEncoderState {
    encoder: OpusEncoder,
    pcm_48k: Vec<f32>,
    out_buf: [u8; 1276],
    resample_pos: f64,
    last_voice_at: Option<Instant>,
}

/// Converts captured microphone frames to 48 kHz stereo `f32`, updates local VAD speaking flag,
/// encodes 20 ms Opus packets, and forwards them non-blockingly to the UDP sender task.
fn process_mic_samples(
    samples: &[f32],
    in_channels: usize,
    in_rate: u32,
    muted: &AtomicBool,
    local_speaking: &AtomicBool,
    state: &Mutex<MicEncoderState>,
    mic_tx: &mpsc::Sender<Vec<u8>>,
) {
    if muted.load(Ordering::Relaxed) || samples.is_empty() {
        local_speaking.store(false, Ordering::Relaxed);
        return;
    }

    // Simple RMS voice activity detection with 300 ms holdover for smooth green speaking ring.
    let sum_sq: f32 = samples.iter().map(|&s| s * s).sum();
    let rms = (sum_sq / samples.len() as f32).sqrt();

    let Ok(mut st) = state.lock() else {
        return;
    };

    let now = Instant::now();
    if rms > 0.015 {
        st.last_voice_at = Some(now);
        local_speaking.store(true, Ordering::Relaxed);
    } else {
        let active = st
            .last_voice_at
            .is_some_and(|t| now.duration_since(t).as_millis() < 300);
        local_speaking.store(active, Ordering::Relaxed);
    }

    let frames = samples.len() / in_channels;
    if frames == 0 {
        return;
    }

    // Simple linear resampler from device rate (e.g. 44.1 kHz or 48 kHz) to 48 kHz stereo.
    let step = f64::from(in_rate) / f64::from(DISCORD_SAMPLE_RATE);
    let mut pos = st.resample_pos;
    while (pos as usize) < frames {
        let idx = pos as usize;
        let base = idx * in_channels;
        let left = samples[base];
        let right = if in_channels >= 2 {
            samples[base + 1]
        } else {
            left
        };
        st.pcm_48k.push(left);
        st.pcm_48k.push(right);
        pos += step;
    }
    st.resample_pos = pos - (frames as f64);

    while st.pcm_48k.len() >= OPUS_STEREO_SAMPLES {
        let frame: Vec<f32> = st.pcm_48k.drain(..OPUS_STEREO_SAMPLES).collect();
        let MicEncoderState {
            encoder, out_buf, ..
        } = &mut *st;
        if let Ok(len) = encoder.encode(&frame, OPUS_FRAME_SAMPLES, out_buf) {
            let _ = mic_tx.try_send(out_buf[..len].to_vec());
        }
    }
}

/// Opens the selected (or default) WASAPI speaker stream and drains decoded 48 kHz stereo PCM frames.
fn build_output_stream(
    host: &cpal::Host,
    preferred_device: Option<&str>,
    playback_buf: Arc<Mutex<VecDeque<f32>>>,
    deafened: Arc<AtomicBool>,
) -> Result<Stream, String> {
    let device = resolve_output_device(host, preferred_device)
        .ok_or_else(|| "No default output device".to_string())?;
    let supported = device
        .default_output_config()
        .map_err(|e| e.to_string())?;
    let sample_format = supported.sample_format();
    let config: StreamConfig = supported.into();

    let out_rate = config.sample_rate;
    let out_channels = usize::from(config.channels.max(1));
    let ratio = f64::from(DISCORD_SAMPLE_RATE) / f64::from(out_rate.max(1));
    let frac = Arc::new(Mutex::new(0.0f64));

    let err_fn = |err| tracing::warn!(error = %err, "WASAPI output stream error");

    match sample_format {
        SampleFormat::F32 => {
            let buf = Arc::clone(&playback_buf);
            let fr = Arc::clone(&frac);
            device
                .build_output_stream(
                    config,
                    move |data: &mut [f32], _| {
                        fill_output_f32(data, out_channels, ratio, &deafened, &buf, &fr);
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| e.to_string())
        }
        SampleFormat::I16 => {
            let buf = Arc::clone(&playback_buf);
            let fr = Arc::clone(&frac);
            device
                .build_output_stream(
                    config,
                    move |data: &mut [i16], _| {
                        let mut tmp = vec![0.0f32; data.len()];
                        fill_output_f32(&mut tmp, out_channels, ratio, &deafened, &buf, &fr);
                        for (dst, src) in data.iter_mut().zip(tmp.iter()) {
                            *dst = (src.clamp(-1.0, 1.0) * 32767.0) as i16;
                        }
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| e.to_string())
        }
        _ => Err("Unsupported speaker sample format".to_string()),
    }
}

/// Fills an output audio callback slice from the 48 kHz stereo playback ring buffer.
fn fill_output_f32(
    out: &mut [f32],
    out_channels: usize,
    ratio: f64,
    deafened: &AtomicBool,
    playback_buf: &Mutex<VecDeque<f32>>,
    frac: &Mutex<f64>,
) {
    if deafened.load(Ordering::Relaxed) {
        out.fill(0.0);
        return;
    }

    let Ok(mut buf) = playback_buf.lock() else {
        out.fill(0.0);
        return;
    };
    let Ok(mut acc) = frac.lock() else {
        out.fill(0.0);
        return;
    };

    let frames = out.len() / out_channels;
    for f in 0..frames {
        let mut left = 0.0f32;
        let mut right = 0.0f32;
        *acc += ratio;
        let advance = *acc as usize;
        *acc -= advance as f64;

        for _ in 0..advance.max(1) {
            if buf.len() >= 2 {
                left = buf.pop_front().unwrap_or(0.0);
                right = buf.pop_front().unwrap_or(0.0);
            } else {
                left = 0.0;
                right = 0.0;
                break;
            }
        }

        let base = f * out_channels;
        out[base] = left;
        if out_channels >= 2 {
            out[base + 1] = right;
            for ch in 2..out_channels {
                out[base + ch] = 0.0;
            }
        }
    }
}
