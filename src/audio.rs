use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, SampleFormat, Stream, StreamConfig};
use opus1::{Application, Bitrate, Channels, InbandFec, OpusDecoder, OpusEncoder, SampleRate};
use tokio::sync::mpsc;

use crate::models::{sanitize_audio_gain, sanitize_noise_gate};

/// Discord standard Opus audio sample rate (48 kHz).
const DISCORD_SAMPLE_RATE: u32 = 48_000;
/// 20 ms frame size per channel at 48 kHz.
const OPUS_FRAME_SAMPLES: usize = 960;
/// Stereo interleaved frame size (960 * 2 = 1920 f32 samples).
const OPUS_STEREO_SAMPLES: usize = OPUS_FRAME_SAMPLES * 2;
/// Initial jitter pre-buffer target (40 ms stereo = 2 Opus frames) before playback starts.
const JITTER_PREBUFFER_SAMPLES: usize = OPUS_STEREO_SAMPLES * 2;
/// Hard ceiling for buffered speaker samples per participant (120 ms stereo) to prevent burst latency drift.
const MAX_PLAYBACK_BUFFER_SAMPLES: usize = OPUS_STEREO_SAMPLES * 6;
/// Silent/underrun frame count (~100 ms at 48 kHz) before resetting jitter priming for the next talk spurt.
const UNDERRUN_RESET_FRAMES: usize = 4800;
/// Idle timeout before pruning an inactive remote speaker stream (seconds).
const SPEAKER_IDLE_TIMEOUT_SECS: u64 = 5;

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

/// Per-participant decoded audio jitter buffer and fractional playback cursor.
struct SpeakerStream {
    buf: VecDeque<f32>,
    pos: f64,
    last_l: f32,
    last_r: f32,
    primed: bool,
    wait_callbacks: u32,
    empty_frames: usize,
    last_seq: Option<u16>,
    last_active: Instant,
}

impl SpeakerStream {
    fn new() -> Self {
        Self {
            buf: VecDeque::with_capacity(MAX_PLAYBACK_BUFFER_SAMPLES),
            pos: 0.0,
            last_l: 0.0,
            last_r: 0.0,
            primed: false,
            wait_callbacks: 0,
            empty_frames: 0,
            last_seq: None,
            last_active: Instant::now(),
        }
    }
}

/// Real-time lock-free audio gain, noise-gate, and live RMS meter state shared across
/// WASAPI callbacks, live mic testing, and settings UI.
pub struct AudioControls {
    output_gain: AtomicU32,
    mic_gain: AtomicU32,
    noise_gate: AtomicU32,
    latest_mic_rms: AtomicU32,
}

impl Default for AudioControls {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioControls {
    /// Creates default unity-gain controls (`output = 1.0`, `mic = 1.0`, `gate = 0.0`).
    pub fn new() -> Self {
        Self {
            output_gain: AtomicU32::new(1.0f32.to_bits()),
            mic_gain: AtomicU32::new(1.0f32.to_bits()),
            noise_gate: AtomicU32::new(0.0f32.to_bits()),
            latest_mic_rms: AtomicU32::new(0.0f32.to_bits()),
        }
    }

    /// Updates speaker gain, mic gain, and noise-gate threshold atomically with NaN/range guards.
    pub fn set_tuning(&self, output_gain: f32, mic_gain: f32, noise_gate: f32) {
        self.output_gain
            .store(sanitize_audio_gain(output_gain).to_bits(), Ordering::Relaxed);
        self.mic_gain
            .store(sanitize_audio_gain(mic_gain).to_bits(), Ordering::Relaxed);
        self.noise_gate
            .store(sanitize_noise_gate(noise_gate).to_bits(), Ordering::Relaxed);
    }

    #[inline]
    pub fn output_gain(&self) -> f32 {
        f32::from_bits(self.output_gain.load(Ordering::Relaxed))
    }

    #[inline]
    pub fn mic_gain(&self) -> f32 {
        f32::from_bits(self.mic_gain.load(Ordering::Relaxed))
    }

    #[inline]
    pub fn noise_gate(&self) -> f32 {
        f32::from_bits(self.noise_gate.load(Ordering::Relaxed))
    }

    #[inline]
    pub fn latest_mic_rms(&self) -> f32 {
        f32::from_bits(self.latest_mic_rms.load(Ordering::Relaxed))
    }

    #[inline]
    pub fn store_mic_rms(&self, rms: f32) {
        let safe = if rms.is_finite() { rms.clamp(0.0, 1.0) } else { 0.0 };
        self.latest_mic_rms.store(safe.to_bits(), Ordering::Relaxed);
    }
}

/// Applies microphone gain and a smooth envelope-follower noise gate in-place, returning post-gate RMS.
fn apply_mic_gain_and_gate(
    buf: &mut [f32],
    gain: f32,
    gate_threshold: f32,
    gate_env: &mut f32,
) -> f32 {
    if buf.is_empty() {
        return 0.0;
    }
    let mut sum_sq = 0.0f64;
    for s in buf.iter_mut() {
        let boosted = (*s * gain).clamp(-1.0, 1.0);
        *s = boosted;
        let d = f64::from(boosted);
        sum_sq += d * d;
    }
    let raw_rms = (sum_sq / buf.len() as f64).sqrt() as f32;

    if gate_threshold <= 0.0001 {
        *gate_env = 1.0;
        return raw_rms;
    }

    let target = if raw_rms >= gate_threshold { 1.0 } else { 0.0 };
    let coeff = if target > *gate_env { 0.15 } else { 0.03 };
    *gate_env += (target - *gate_env) * coeff;

    let mut gated_sq = 0.0f64;
    for s in buf.iter_mut() {
        *s *= *gate_env;
        let d = f64::from(*s);
        gated_sq += d * d;
    }
    (gated_sq / buf.len() as f64).sqrt() as f32
}

/// Temporary WASAPI microphone monitor used in Settings when no voice call is active.
///
/// Dropping `MicTestSession` releases the Windows WASAPI capture handle immediately so
/// joining a call never hits device-busy conflicts.
pub struct MicTestSession {
    _stream: Stream,
}

impl MicTestSession {
    /// Opens the chosen (or default) WASAPI microphone solely to measure live RMS with current tuning.
    pub fn start(
        input_name: Option<&str>,
        controls: Arc<AudioControls>,
    ) -> Result<Self, String> {
        let host = cpal::default_host();
        let mut gate_env = 1.0f32;
        let mut scratch = Vec::with_capacity(2048);
        let stream = open_normalized_input_stream(&host, input_name, move |samples, _, _| {
            scratch.clear();
            scratch.extend_from_slice(samples);
            let rms = apply_mic_gain_and_gate(
                &mut scratch,
                controls.mic_gain(),
                controls.noise_gate(),
                &mut gate_env,
            );
            controls.store_mic_rms(rms);
        })?;
        let _ = stream.play();
        Ok(Self { _stream: stream })
    }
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
    controls: Arc<AudioControls>,
    playback_streams: Arc<Mutex<HashMap<u32, SpeakerStream>>>,
    decoders: Mutex<HashMap<u32, OpusDecoder>>,
    deafened: Arc<AtomicBool>,
    startup_warning: Mutex<Option<String>>,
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

    /// Initializes WASAPI microphone capture and speaker playback with default unity [`AudioControls`].
    pub fn start_with_devices(
        muted: Arc<AtomicBool>,
        deafened: Arc<AtomicBool>,
        input_name: Option<&str>,
        output_name: Option<&str>,
    ) -> Result<(Self, mpsc::Receiver<Vec<u8>>), String> {
        Self::start_with_devices_and_controls(
            muted,
            deafened,
            input_name,
            output_name,
            Arc::new(AudioControls::new()),
        )
    }

    /// Initializes WASAPI microphone capture and speaker playback for the chosen device names and controls.
    ///
    /// Falls back to OS default devices if a saved device name is missing or unplugged.
    ///
    /// # Errors
    /// Returns a Vietnamese error message if neither input nor output WASAPI device can open.
    pub fn start_with_devices_and_controls(
        muted: Arc<AtomicBool>,
        deafened: Arc<AtomicBool>,
        input_name: Option<&str>,
        output_name: Option<&str>,
        controls: Arc<AudioControls>,
    ) -> Result<(Self, mpsc::Receiver<Vec<u8>>), String> {
        let host = cpal::default_host();
        let (mic_tx, mic_rx) = mpsc::channel::<Vec<u8>>(32);
        let playback_streams: Arc<Mutex<HashMap<u32, SpeakerStream>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let local_speaking = Arc::new(AtomicBool::new(false));

        let in_res = build_input_stream(
            &host,
            input_name,
            mic_tx.clone(),
            Arc::clone(&muted),
            Arc::clone(&local_speaking),
            Arc::clone(&controls),
        );
        let out_res = build_output_stream(
            &host,
            output_name,
            Arc::clone(&playback_streams),
            Arc::clone(&deafened),
            Arc::clone(&controls),
        );

        let mut warnings = Vec::new();
        let input_stream = match in_res {
            Ok(s) => Some(s),
            Err(e) => {
                warnings.push(format!("Micro: {e}"));
                None
            }
        };
        let output_stream = match out_res {
            Ok(s) => Some(s),
            Err(e) => {
                warnings.push(format!("Loa: {e}"));
                None
            }
        };

        if input_stream.is_none() && output_stream.is_none() {
            return Err("Không tìm thấy thiết bị Micro hoặc Loa mặc định trên Windows.".to_string());
        }

        if let Some(ref s) = input_stream {
            let _ = s.play();
        }
        if let Some(ref s) = output_stream {
            let _ = s.play();
        }

        let startup_warning = if warnings.is_empty() {
            None
        } else {
            Some(warnings.join(" | "))
        };

        Ok((
            Self {
                input_stream: Mutex::new(input_stream),
                output_stream: Mutex::new(output_stream),
                mic_tx,
                muted,
                local_speaking,
                controls,
                playback_streams,
                decoders: Mutex::new(HashMap::new()),
                deafened,
                startup_warning: Mutex::new(startup_warning),
            },
            mic_rx,
        ))
    }

    /// Returns and clears any non-fatal device initialization warning (e.g. half-duplex fallback).
    pub fn take_startup_warning(&self) -> Option<String> {
        self.startup_warning
            .lock()
            .ok()
            .and_then(|mut g| g.take())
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
            Arc::clone(&self.controls),
        );
        let new_out = build_output_stream(
            &host,
            output_name,
            Arc::clone(&self.playback_streams),
            Arc::clone(&self.deafened),
            Arc::clone(&self.controls),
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

    /// Decodes an incoming Opus packet for `ssrc` without sequence FEC tracking.
    #[allow(dead_code)]
    pub fn push_incoming_opus(&self, ssrc: u32, opus_packet: &[u8]) {
        self.push_incoming_opus_seq(ssrc, None, opus_packet);
    }

    /// Decodes an incoming Opus packet for `ssrc`, recovering single-packet loss via In-band FEC when
    /// `rtp_seq` advances by 2, and appends PCM to that speaker's bounded jitter queue.
    pub fn push_incoming_opus_seq(&self, ssrc: u32, rtp_seq: Option<u16>, opus_packet: &[u8]) {
        if self.deafened.load(Ordering::Relaxed) || opus_packet.is_empty() {
            return;
        }

        let prev_seq = self
            .playback_streams
            .lock()
            .ok()
            .and_then(|s| s.get(&ssrc).and_then(|st| st.last_seq));

        if let (Some(seq), Some(prev)) = (rtp_seq, prev_seq)
            && seq == prev
        {
            return; // Ignore duplicate RTP packet.
        }

        let mut fec_pcm = [0.0f32; OPUS_STEREO_SAMPLES];
        let mut fec_samples = 0usize;
        let mut pcm = [0.0f32; OPUS_STEREO_SAMPLES];
        let decoded_samples = {
            let Ok(mut map) = self.decoders.lock() else {
                return;
            };
            let decoder = map.entry(ssrc).or_insert_with(|| {
                OpusDecoder::new(SampleRate::Hz48000, Channels::Stereo)
                    .expect("Failed to initialize OpusDecoder")
            });

            if let (Some(seq), Some(prev)) = (rtp_seq, prev_seq)
                && seq == prev.wrapping_add(2)
                && let Ok(n) = decoder.decode_fec(opus_packet, OPUS_FRAME_SAMPLES, &mut fec_pcm)
            {
                fec_samples = n * 2;
            }

            match decoder.decode(opus_packet, OPUS_FRAME_SAMPLES, &mut pcm) {
                Ok(n) => n * 2,
                Err(_) => return,
            }
        };

        if decoded_samples == 0 && fec_samples == 0 {
            return;
        }

        if let Ok(mut streams) = self.playback_streams.lock() {
            // Prune silent/disconnected SSRCs so stale streams never accumulate.
            let now = Instant::now();
            streams.retain(|&id, st| {
                id == ssrc || now.duration_since(st.last_active).as_secs() < SPEAKER_IDLE_TIMEOUT_SECS
            });

            let stream = streams.entry(ssrc).or_insert_with(SpeakerStream::new);
            stream.last_seq = rtp_seq;
            let total_new = fec_samples + decoded_samples;
            if stream.buf.len() + total_new > MAX_PLAYBACK_BUFFER_SAMPLES {
                let excess = (stream.buf.len() + total_new) - MAX_PLAYBACK_BUFFER_SAMPLES;
                // Keep stereo L/R alignment intact by always draining an even sample count.
                let even_drain = ((excess + 1) & !1).min(stream.buf.len() & !1);
                if even_drain > 0 {
                    stream.buf.drain(..even_drain);
                    let dropped_frames = (even_drain / 2) as f64;
                    stream.pos = (stream.pos - dropped_frames).max(0.0);
                }
            }
            if fec_samples > 0 {
                stream.buf.extend(&fec_pcm[..fec_samples]);
            }
            if decoded_samples > 0 {
                stream.buf.extend(&pcm[..decoded_samples]);
            }
            stream.last_active = now;
        }
    }

    /// Removes a participant's decoder and playback buffer immediately on disconnect (`Op 13`).
    pub fn remove_ssrc(&self, ssrc: u32) {
        if let Ok(mut map) = self.decoders.lock() {
            map.remove(&ssrc);
        }
        if let Ok(mut streams) = self.playback_streams.lock() {
            streams.remove(&ssrc);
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

/// Opens a WASAPI input stream and normalizes F32/I16/U16/I32 callbacks into `&[f32]`.
fn open_normalized_input_stream<F>(
    host: &cpal::Host,
    preferred_device: Option<&str>,
    mut on_samples: F,
) -> Result<Stream, String>
where
    F: FnMut(&[f32], usize, u32) + Send + 'static,
{
    let device = resolve_input_device(host, preferred_device)
        .ok_or_else(|| "No default input device".to_string())?;
    let supported = device
        .default_input_config()
        .map_err(|e| e.to_string())?;
    let sample_format = supported.sample_format();
    let config: StreamConfig = supported.into();

    let in_rate = config.sample_rate;
    let in_channels = usize::from(config.channels.max(1));
    let err_fn = |err| tracing::warn!(error = %err, "WASAPI input stream error");

    match sample_format {
        SampleFormat::F32 => device
            .build_input_stream(
                config,
                move |data: &[f32], _| {
                    on_samples(data, in_channels, in_rate);
                },
                err_fn,
                None,
            )
            .map_err(|e| e.to_string()),
        SampleFormat::I16 => {
            let mut scratch = Vec::with_capacity(2048);
            device
                .build_input_stream(
                    config,
                    move |data: &[i16], _| {
                        scratch.clear();
                        scratch.extend(data.iter().map(|&s| f32::from(s) / 32768.0));
                        on_samples(&scratch, in_channels, in_rate);
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| e.to_string())
        }
        SampleFormat::U16 => {
            let mut scratch = Vec::with_capacity(2048);
            device
                .build_input_stream(
                    config,
                    move |data: &[u16], _| {
                        scratch.clear();
                        scratch.extend(data.iter().map(|&s| (f32::from(s) - 32768.0) / 32768.0));
                        on_samples(&scratch, in_channels, in_rate);
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| e.to_string())
        }
        SampleFormat::I32 => {
            let mut scratch = Vec::with_capacity(2048);
            device
                .build_input_stream(
                    config,
                    move |data: &[i32], _| {
                        scratch.clear();
                        scratch.extend(data.iter().map(|&s| (s as f64 / 2_147_483_648.0) as f32));
                        on_samples(&scratch, in_channels, in_rate);
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| e.to_string())
        }
        _ => Err("Unsupported microphone sample format".to_string()),
    }
}

/// Opens the selected (or default) WASAPI microphone, applies gain/gate, resamples to 48 kHz stereo,
/// and encodes 20 ms Opus frames.
fn build_input_stream(
    host: &cpal::Host,
    preferred_device: Option<&str>,
    mic_tx: mpsc::Sender<Vec<u8>>,
    muted: Arc<AtomicBool>,
    local_speaking: Arc<AtomicBool>,
    controls: Arc<AudioControls>,
) -> Result<Stream, String> {
    let mut encoder = OpusEncoder::new(SampleRate::Hz48000, Channels::Stereo, Application::Voip)
        .map_err(|e| format!("OpusEncoder init error: {e:?}"))?;
    if let Some(bps) = std::num::NonZeroU32::new(64_000) {
        encoder.set_bitrate(Bitrate::BitsPerSecond(bps));
    }
    encoder.set_inband_fec(InbandFec::On);
    let _ = encoder.set_packet_loss_perc(10);

    let state = Arc::new(Mutex::new(MicEncoderState {
        encoder,
        pcm_48k: Vec::with_capacity(OPUS_STEREO_SAMPLES * 2),
        in_scratch: Vec::with_capacity(2048),
        out_buf: [0u8; 1276],
        resample_pos: 0.0,
        gate_env: 1.0,
        last_voice_at: None,
    }));

    open_normalized_input_stream(host, preferred_device, move |data, in_channels, in_rate| {
        process_mic_samples(
            data,
            in_channels,
            in_rate,
            &muted,
            &local_speaking,
            &controls,
            &state,
            &mic_tx,
        );
    })
}

struct MicEncoderState {
    encoder: OpusEncoder,
    pcm_48k: Vec<f32>,
    in_scratch: Vec<f32>,
    out_buf: [u8; 1276],
    resample_pos: f64,
    gate_env: f32,
    last_voice_at: Option<Instant>,
}

/// Converts captured microphone frames to 48 kHz stereo `f32`, applies mic gain + smooth noise gate,
/// updates local VAD & live RMS meter, encodes 20 ms Opus packets, and forwards to UDP sender.
#[allow(clippy::too_many_arguments)]
fn process_mic_samples(
    samples: &[f32],
    in_channels: usize,
    in_rate: u32,
    muted: &AtomicBool,
    local_speaking: &AtomicBool,
    controls: &AudioControls,
    state: &Mutex<MicEncoderState>,
    mic_tx: &mpsc::Sender<Vec<u8>>,
) {
    if muted.load(Ordering::Relaxed) || samples.is_empty() {
        local_speaking.store(false, Ordering::Relaxed);
        controls.store_mic_rms(0.0);
        if let Ok(mut st) = state.lock() {
            st.pcm_48k.clear();
            st.resample_pos = 0.0;
            st.gate_env = 0.0;
            st.last_voice_at = None;
        }
        return;
    }

    let Ok(mut st) = state.lock() else {
        return;
    };

    st.in_scratch.clear();
    st.in_scratch.extend_from_slice(samples);
    let mic_gain = controls.mic_gain();
    let gate_threshold = controls.noise_gate();
    let MicEncoderState {
        in_scratch,
        gate_env,
        ..
    } = &mut *st;
    let rms = apply_mic_gain_and_gate(in_scratch, mic_gain, gate_threshold, gate_env);
    controls.store_mic_rms(rms);

    let now = Instant::now();
    let vad_threshold = gate_threshold.max(0.012);
    if rms > vad_threshold {
        st.last_voice_at = Some(now);
        local_speaking.store(true, Ordering::Relaxed);
    } else {
        let active = st
            .last_voice_at
            .is_some_and(|t| now.duration_since(t).as_millis() < 300);
        local_speaking.store(active, Ordering::Relaxed);
    }

    let frames = st.in_scratch.len() / in_channels;
    if frames == 0 {
        return;
    }

    // Fractional linear interpolation resampler from device rate (16k/44.1k/48k/96k) to 48 kHz stereo.
    let step = f64::from(in_rate) / f64::from(DISCORD_SAMPLE_RATE);
    let mut pos = st.resample_pos;
    while pos < frames as f64 {
        let idx0 = pos as usize;
        let frac = (pos - (idx0 as f64)) as f32;
        let idx1 = (idx0 + 1).min(frames - 1);
        let b0 = idx0 * in_channels;
        let b1 = idx1 * in_channels;
        let l0 = st.in_scratch[b0];
        let left = l0 + (st.in_scratch[b1] - l0) * frac;
        let right = if in_channels >= 2 {
            let r0 = st.in_scratch[b0 + 1];
            r0 + (st.in_scratch[b1 + 1] - r0) * frac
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

/// Opens the selected (or default) WASAPI speaker stream and mixes decoded 48 kHz stereo streams.
fn build_output_stream(
    host: &cpal::Host,
    preferred_device: Option<&str>,
    playback_streams: Arc<Mutex<HashMap<u32, SpeakerStream>>>,
    deafened: Arc<AtomicBool>,
    controls: Arc<AudioControls>,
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

    let err_fn = |err| tracing::warn!(error = %err, "WASAPI output stream error");

    match sample_format {
        SampleFormat::F32 => {
            let streams = Arc::clone(&playback_streams);
            let ctrls = Arc::clone(&controls);
            device
                .build_output_stream(
                    config,
                    move |data: &mut [f32], _| {
                        fill_output_f32(data, out_channels, ratio, &deafened, &ctrls, &streams);
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| e.to_string())
        }
        SampleFormat::I16 => {
            let streams = Arc::clone(&playback_streams);
            let ctrls = Arc::clone(&controls);
            let mut scratch: Vec<f32> = Vec::with_capacity(4096);
            device
                .build_output_stream(
                    config,
                    move |data: &mut [i16], _| {
                        scratch.resize(data.len(), 0.0);
                        fill_output_f32(&mut scratch, out_channels, ratio, &deafened, &ctrls, &streams);
                        for (dst, src) in data.iter_mut().zip(scratch.iter()) {
                            *dst = (src.clamp(-1.0, 1.0) * 32767.0) as i16;
                        }
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| e.to_string())
        }
        SampleFormat::U16 => {
            let streams = Arc::clone(&playback_streams);
            let ctrls = Arc::clone(&controls);
            let mut scratch: Vec<f32> = Vec::with_capacity(4096);
            device
                .build_output_stream(
                    config,
                    move |data: &mut [u16], _| {
                        scratch.resize(data.len(), 0.0);
                        fill_output_f32(&mut scratch, out_channels, ratio, &deafened, &ctrls, &streams);
                        for (dst, src) in data.iter_mut().zip(scratch.iter()) {
                            *dst = ((src.clamp(-1.0, 1.0) * 32767.0) + 32768.0) as u16;
                        }
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| e.to_string())
        }
        SampleFormat::I32 => {
            let streams = Arc::clone(&playback_streams);
            let ctrls = Arc::clone(&controls);
            let mut scratch: Vec<f32> = Vec::with_capacity(4096);
            device
                .build_output_stream(
                    config,
                    move |data: &mut [i32], _| {
                        scratch.resize(data.len(), 0.0);
                        fill_output_f32(&mut scratch, out_channels, ratio, &deafened, &ctrls, &streams);
                        for (dst, src) in data.iter_mut().zip(scratch.iter()) {
                            *dst = (f64::from(src.clamp(-1.0, 1.0)) * 2_147_483_647.0) as i32;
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

/// Mixes all active 48 kHz stereo participant streams and resamples linearly to the output device rate.
///
/// Supports arbitrary Windows WASAPI output rates (`16 kHz` Bluetooth HFP, `44.1 kHz`, `48 kHz`,
/// `96 kHz`, `192 kHz`) without playback speed distortion or per-callback heap allocation.
fn fill_output_f32(
    out: &mut [f32],
    out_channels: usize,
    ratio: f64,
    deafened: &AtomicBool,
    controls: &AudioControls,
    playback_streams: &Mutex<HashMap<u32, SpeakerStream>>,
) {
    if deafened.load(Ordering::Relaxed) {
        out.fill(0.0);
        if let Ok(mut streams) = playback_streams.lock() {
            for st in streams.values_mut() {
                st.buf.clear();
                st.pos = 0.0;
                st.last_l = 0.0;
                st.last_r = 0.0;
                st.primed = false;
                st.wait_callbacks = 0;
                st.empty_frames = 0;
            }
        }
        return;
    }

    let Ok(mut streams) = playback_streams.lock() else {
        out.fill(0.0);
        return;
    };

    // Check jitter pre-buffer priming once per callback so brief 20-40 ms jitter never starves playback.
    for st in streams.values_mut() {
        if !st.primed && !st.buf.is_empty() {
            st.wait_callbacks = st.wait_callbacks.saturating_add(1);
            if st.buf.len() >= JITTER_PREBUFFER_SAMPLES || st.wait_callbacks >= 3 {
                st.primed = true;
                st.wait_callbacks = 0;
                st.empty_frames = 0;
            }
        }
    }

    let frames = out.len() / out_channels.max(1);
    for f in 0..frames {
        let mut mix_l = 0.0f32;
        let mut mix_r = 0.0f32;

        for st in streams.values_mut() {
            if !st.primed {
                continue;
            }
            let avail = st.buf.len() / 2;
            if avail == 0 {
                // Smooth ~5 ms exponential decay avoids audible clicks across brief underruns.
                st.last_l *= 0.992;
                st.last_r *= 0.992;
                mix_l += st.last_l;
                mix_r += st.last_r;
                st.empty_frames = st.empty_frames.saturating_add(1);
                if st.empty_frames >= UNDERRUN_RESET_FRAMES {
                    st.primed = false;
                    st.wait_callbacks = 0;
                    st.last_l = 0.0;
                    st.last_r = 0.0;
                }
                continue;
            }

            st.empty_frames = 0;
            let idx0 = (st.pos.floor() as usize).min(avail - 1);
            let frac = (st.pos - (idx0 as f64)).clamp(0.0, 1.0) as f32;
            let l0 = st.buf[idx0 * 2];
            let r0 = st.buf[idx0 * 2 + 1];
            let (l, r) = if idx0 + 1 < avail {
                let l1 = st.buf[(idx0 + 1) * 2];
                let r1 = st.buf[(idx0 + 1) * 2 + 1];
                (l0 + (l1 - l0) * frac, r0 + (r1 - r0) * frac)
            } else {
                (l0, r0)
            };

            st.last_l = l;
            st.last_r = r;
            mix_l += l;
            mix_r += r;

            st.pos += ratio;
            let consume = (st.pos.floor() as usize).min(avail);
            if consume > 0 {
                st.buf.drain(..consume * 2);
                st.pos -= consume as f64;
            }
        }

        let out_gain = controls.output_gain();
        mix_l = (mix_l * out_gain).clamp(-1.0, 1.0);
        mix_r = (mix_r * out_gain).clamp(-1.0, 1.0);

        let base = f * out_channels;
        if out_channels == 1 {
            out[base] = 0.5 * (mix_l + mix_r);
        } else {
            out[base] = mix_l;
            out[base + 1] = mix_r;
            for ch in 2..out_channels {
                out[base + ch] = 0.0;
            }
        }
    }
}
