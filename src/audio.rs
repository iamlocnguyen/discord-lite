use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, SampleFormat, Stream, StreamConfig};
use opus1::{Application, Bitrate, Channels, InbandFec, OpusDecoder, OpusEncoder, SampleRate};
use tokio::sync::mpsc;

use crate::models::{sanitize_audio_gain, sanitize_noise_gate};

/// Discord standard Opus audio sample rate (48 kHz).
const DISCORD_SAMPLE_RATE: u32 = 48_000;
/// 20 ms frame size per channel at 48 kHz (used for outbound frames and FEC/PLC synthesis).
const OPUS_FRAME_SAMPLES: usize = 960;
/// Maximum Opus packet duration per RFC 6716 (120 ms at 48 kHz) to accept 20/40/60 ms browser/mobile peers.
const OPUS_MAX_FRAME_SAMPLES: usize = OPUS_FRAME_SAMPLES * 6;
/// Stereo interleaved frame size (960 * 2 = 1920 f32 samples).
const OPUS_STEREO_SAMPLES: usize = OPUS_FRAME_SAMPLES * 2;
/// Stereo interleaved scratch buffer size for decoding up to 120 ms Opus packets.
const OPUS_MAX_STEREO_SAMPLES: usize = OPUS_MAX_FRAME_SAMPLES * 2;
/// Initial jitter pre-buffer target (60 ms stereo = 3 Opus frames) before playback starts.
const JITTER_PREBUFFER_SAMPLES: usize = OPUS_STEREO_SAMPLES * 3;
/// Maximum buffered playback wait (~60 ms at 48 kHz) before forcing start of a short lone talkspurt.
const JITTER_PREBUFFER_MAX_WAIT_FRAMES: usize = 2880;
/// Target playback buffer depth after trimming overflow bursts (120 ms stereo).
const OVERFLOW_TRIM_TARGET_SAMPLES: usize = OPUS_STEREO_SAMPLES * 6;
/// Hard ceiling for buffered speaker samples per participant (200 ms stereo = 10 Opus frames).
const MAX_PLAYBACK_BUFFER_SAMPLES: usize = OPUS_STEREO_SAMPLES * 10;
/// Smooth linear crossfade/ramp duration (~4 ms at 48 kHz) across silence, recovery, and overflow trims.
const CLICK_RAMP_FRAMES: usize = 192;
/// Out-of-order future packets tolerated before flushing missing sequence gaps.
const REORDER_MAX_FUTURE_PACKETS: usize = 2;
/// Maximum queued packets held in a participant's RTP reorder map (~320 ms).
const REORDER_MAX_QUEUE_LEN: usize = 16;
/// Wall-clock deadline (ms) to wait for an out-of-order RTP packet before declaring it lost.
const REORDER_WAIT_TIMEOUT_MS: u64 = 24;
/// Maximum consecutive 20 ms frames synthesized via FEC/PLC per gap (60 ms) to avoid robotic echo.
const MAX_PLC_FRAMES: usize = 3;
/// Signed sequence distance threshold (~1 s) where expected sequence resynchronizes instead of PLCing.
const SEQ_RESYNC_GAP: i16 = 50;
/// Wall-clock silence gap (ms) after which DTX talkspurt resumption resets sequence tracking cleanly.
const TALKSPURT_GAP_MS: u64 = 350;
/// High base offset for unwrapped 64-bit RTP sequence numbers so backward wrap deltas never underflow.
const SEQ_UNWRAP_BASE: u64 = 1u64 << 32;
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

/// Encoded packet waiting inside the per-SSRC RTP sequence reorder buffer.
struct PendingPacket {
    data: Vec<u8>,
    received_at: Instant,
}

/// Per-participant Opus decoder and wrap-aware RTP sequence reorder queue.
///
/// Kept isolated from [`SpeakerStream`] so the WASAPI audio thread never contends on
/// sequence ordering, heap allocations, or Opus decoding.
struct SpeakerDecoderState {
    decoder: OpusDecoder,
    expected_ext: Option<u64>,
    pending: BTreeMap<u64, PendingPacket>,
    last_packet_at: Instant,
}

impl SpeakerDecoderState {
    /// Initializes a 48 kHz stereo Opus decoder and empty reorder queue for a participant SSRC.
    fn new() -> Self {
        Self {
            decoder: OpusDecoder::new(SampleRate::Hz48000, Channels::Stereo)
                .expect("Failed to initialize OpusDecoder"),
            expected_ext: None,
            pending: BTreeMap::new(),
            last_packet_at: Instant::now(),
        }
    }

    /// Re-anchors the unwrapped monotonic sequence counter to `seq` (clearing any stale queued packets).
    fn resync_to(&mut self, seq: u16) {
        self.pending.clear();
        self.expected_ext = Some(SEQ_UNWRAP_BASE + u64::from(seq));
    }
}

/// Maps a 16-bit RTP sequence number onto a monotonic 64-bit timeline relative to `expected_ext`.
///
/// Uses RFC 1982 signed half-space differences (`wrapping_sub(...) as i16`) so wrap-around across
/// `65535 -> 0` sorts strictly in chronological order.
fn unwrap_rtp_seq(seq: u16, expected_ext: u64) -> (u64, i16) {
    let expected_u16 = (expected_ext & 0xFFFF) as u16;
    let delta = seq.wrapping_sub(expected_u16) as i16;
    let ext = if delta >= 0 {
        expected_ext + (delta as u64)
    } else {
        expected_ext.saturating_sub(u64::from(delta.unsigned_abs()))
    };
    (ext, delta)
}

/// Appends sanitized stereo PCM frames (`NaN`/`Inf` replaced with silence) into `dst`.
fn append_sanitized_pcm(dst: &mut Vec<f32>, src: &[f32]) {
    dst.extend(src.iter().map(|&s| if s.is_finite() { s } else { 0.0 }));
}

/// Drains ready in-order, FEC-reconstructed, and PLC-concealed PCM samples from `state` into `out_pcm`.
///
/// Forces gap concealment once `REORDER_WAIT_TIMEOUT_MS` elapses or the future queue reaches
/// `REORDER_MAX_FUTURE_PACKETS`, preventing indefinite stalls on packet loss.
fn drain_speaker_decoder(
    state: &mut SpeakerDecoderState,
    now: Instant,
    force_conceal_gaps: bool,
    out_pcm: &mut Vec<f32>,
) {
    let mut pcm = [0.0f32; OPUS_MAX_STEREO_SAMPLES];
    let mut plc_pcm = [0.0f32; OPUS_STEREO_SAMPLES];

    while let Some(&first_ext) = state.pending.keys().next() {
        let expected_ext = state.expected_ext.unwrap_or(first_ext);

        if first_ext <= expected_ext {
            if let Some(pkt) = state.pending.remove(&first_ext) {
                if let Ok(n) = state
                    .decoder
                    .decode(&pkt.data, OPUS_MAX_FRAME_SAMPLES, &mut pcm)
                {
                    append_sanitized_pcm(out_pcm, &pcm[..n * 2]);
                }
                state.expected_ext = Some(first_ext + 1);
            }
            continue;
        }

        let gap = (first_ext - expected_ext) as usize;
        let oldest_wait_elapsed = state.pending.get(&first_ext).is_some_and(|p| {
            now.duration_since(p.received_at) >= Duration::from_millis(REORDER_WAIT_TIMEOUT_MS)
        });

        let should_flush = force_conceal_gaps
            || gap > REORDER_MAX_FUTURE_PACKETS
            || state.pending.len() >= REORDER_MAX_FUTURE_PACKETS
            || oldest_wait_elapsed;

        if !should_flush {
            break;
        }

        // Conceal up to MAX_PLC_FRAMES lost packets cleanly; use in-band FEC on the final frame before first_ext.
        let conceal_frames = gap.min(MAX_PLC_FRAMES);
        let next_packet_ref = state.pending.get(&first_ext).map(|p| p.data.as_slice());
        for idx in 0..conceal_frames {
            let is_adjacent_to_next = idx + 1 == conceal_frames && conceal_frames == gap;
            let recovered = if is_adjacent_to_next
                && let Some(next_pkt) = next_packet_ref
                && let Ok(n) = state
                    .decoder
                    .decode_fec(next_pkt, OPUS_FRAME_SAMPLES, &mut plc_pcm)
            {
                n
            } else {
                state
                    .decoder
                    .decode(&[], OPUS_FRAME_SAMPLES, &mut plc_pcm)
                    .unwrap_or(0)
            };
            if recovered > 0 {
                append_sanitized_pcm(out_pcm, &plc_pcm[..recovered * 2]);
            }
        }
        state.expected_ext = Some(first_ext);
    }
}

/// Per-participant decoded audio jitter buffer, fractional playback cursor, and click-ramp state.
struct SpeakerStream {
    buf: VecDeque<f32>,
    pos: f64,
    last_l: f32,
    last_r: f32,
    primed: bool,
    wait_frames: usize,
    empty_frames: usize,
    ramp_pos: usize,
    ramp_len: usize,
    ramp_from_l: f32,
    ramp_from_r: f32,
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
            wait_frames: 0,
            empty_frames: 0,
            ramp_pos: 0,
            ramp_len: 0,
            ramp_from_l: 0.0,
            ramp_from_r: 0.0,
            last_active: Instant::now(),
        }
    }

    /// Starts a ~4 ms linear transition from the previous output sample to preserve waveform continuity.
    fn arm_ramp(&mut self) {
        self.ramp_from_l = self.last_l;
        self.ramp_from_r = self.last_r;
        self.ramp_pos = 0;
        self.ramp_len = CLICK_RAMP_FRAMES;
    }

    /// Clears buffered samples and resets playout state without freeing the ring allocation.
    fn reset_playout(&mut self) {
        self.buf.clear();
        self.pos = 0.0;
        self.last_l = 0.0;
        self.last_r = 0.0;
        self.primed = false;
        self.wait_frames = 0;
        self.empty_frames = 0;
        self.ramp_pos = 0;
        self.ramp_len = 0;
        self.ramp_from_l = 0.0;
        self.ramp_from_r = 0.0;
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
    decoders: Mutex<HashMap<u32, SpeakerDecoderState>>,
    pending_reorder_hint: AtomicBool,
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
                pending_reorder_hint: AtomicBool::new(false),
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

    /// Decodes an incoming Opus packet for `ssrc` without sequence FEC/reorder tracking.
    #[allow(dead_code)]
    pub fn push_incoming_opus(&self, ssrc: u32, opus_packet: &[u8]) {
        self.push_incoming_opus_seq(ssrc, None, opus_packet);
    }

    /// Returns `true` when at least one SSRC reorder queue holds deferred future packets.
    pub fn has_pending_reorder(&self) -> bool {
        self.pending_reorder_hint.load(Ordering::Relaxed)
    }

    /// Queues or decodes an incoming Opus packet for `ssrc` with wrap-aware RTP reordering,
    /// in-band FEC / Opus PLC concealment, and bounded lock contention against WASAPI playout.
    ///
    /// Invalid/corrupted Opus payloads and stale out-of-window packets are ignored safely without
    /// modifying playout buffers.
    pub fn push_incoming_opus_seq(&self, ssrc: u32, rtp_seq: Option<u16>, opus_packet: &[u8]) {
        if opus_packet.is_empty() {
            return;
        }
        if self.deafened.load(Ordering::Relaxed) {
            self.pending_reorder_hint.store(false, Ordering::Relaxed);
            return;
        }

        let now = Instant::now();
        let mut decoded_pcm = Vec::new();
        let any_pending = {
            let Ok(mut map) = self.decoders.lock() else {
                return;
            };
            // Prune long-idle remote speaker decoders outside the realtime audio thread.
            if map.len() > 4 {
                map.retain(|&id, st| {
                    id == ssrc
                        || now.duration_since(st.last_packet_at).as_secs()
                            < SPEAKER_IDLE_TIMEOUT_SECS * 6
                });
            }
            let state = map.entry(ssrc).or_insert_with(SpeakerDecoderState::new);

            match rtp_seq {
                Some(seq) => {
                    if state.expected_ext.is_none() {
                        state.resync_to(seq);
                    }
                    let expected_ext = state
                        .expected_ext
                        .unwrap_or(SEQ_UNWRAP_BASE + u64::from(seq));
                    let (mut ext_seq, delta) = unwrap_rtp_seq(seq, expected_ext);

                    let talkspurt_resumed = now.duration_since(state.last_packet_at)
                        >= Duration::from_millis(TALKSPURT_GAP_MS)
                        && delta != 0;
                    if delta.abs() > SEQ_RESYNC_GAP || talkspurt_resumed {
                        // Drain any pre-gap queued packets only before re-anchoring a resumed talkspurt.
                        if talkspurt_resumed && !state.pending.is_empty() {
                            drain_speaker_decoder(state, now, true, &mut decoded_pcm);
                        }
                        state.resync_to(seq);
                        ext_seq = SEQ_UNWRAP_BASE + u64::from(seq);
                    }
                    state.last_packet_at = now;

                    let current_expected = state.expected_ext.unwrap_or(ext_seq);
                    if ext_seq < current_expected {
                        // Duplicate or stale packet that arrived after PLC already moved past its slot.
                        let still_pending = map.values().any(|st| !st.pending.is_empty());
                        self.pending_reorder_hint
                            .store(still_pending, Ordering::Relaxed);
                        return;
                    }

                    // Keep queue size bounded even under severe UDP burst flooding.
                    if state.pending.len() >= REORDER_MAX_QUEUE_LEN
                        && !state.pending.contains_key(&ext_seq)
                    {
                        drain_speaker_decoder(state, now, true, &mut decoded_pcm);
                    }
                    state
                        .pending
                        .entry(ext_seq)
                        .or_insert_with(|| PendingPacket {
                            data: opus_packet.to_vec(),
                            received_at: now,
                        });

                    drain_speaker_decoder(state, now, false, &mut decoded_pcm);
                }
                None => {
                    state.last_packet_at = now;
                    state.pending.clear();
                    state.expected_ext = None;
                    let mut pcm = [0.0f32; OPUS_MAX_STEREO_SAMPLES];
                    if let Ok(n) = state
                        .decoder
                        .decode(opus_packet, OPUS_MAX_FRAME_SAMPLES, &mut pcm)
                    {
                        append_sanitized_pcm(&mut decoded_pcm, &pcm[..n * 2]);
                    }
                }
            }

            map.values().any(|st| !st.pending.is_empty())
        };
        self.pending_reorder_hint
            .store(any_pending, Ordering::Relaxed);

        if !decoded_pcm.is_empty() {
            self.push_decoded_pcm(ssrc, &decoded_pcm, now);
        }
    }

    /// Flushes deferred out-of-order packets once their jitter wait deadline expires.
    ///
    /// Returns `true` if any participant still holds newer packets waiting inside the reorder window.
    pub fn flush_expired_reorder_packets(&self) -> bool {
        if self.deafened.load(Ordering::Relaxed) {
            self.pending_reorder_hint.store(false, Ordering::Relaxed);
            return false;
        }

        let now = Instant::now();
        let mut flushed: Vec<(u32, Vec<f32>)> = Vec::new();
        let any_pending = {
            let Ok(mut map) = self.decoders.lock() else {
                return false;
            };
            for (&ssrc, state) in map.iter_mut() {
                if state.pending.is_empty() {
                    continue;
                }
                let oldest_expired = state.pending.values().next().is_some_and(|p| {
                    now.duration_since(p.received_at)
                        >= Duration::from_millis(REORDER_WAIT_TIMEOUT_MS)
                });
                if !oldest_expired {
                    continue;
                }
                let mut pcm = Vec::new();
                drain_speaker_decoder(state, now, true, &mut pcm);
                if !pcm.is_empty() {
                    flushed.push((ssrc, pcm));
                }
            }
            map.values().any(|st| !st.pending.is_empty())
        };
        self.pending_reorder_hint
            .store(any_pending, Ordering::Relaxed);

        for (ssrc, pcm) in flushed {
            self.push_decoded_pcm(ssrc, &pcm, now);
        }
        any_pending
    }

    /// Appends pre-decoded stereo 48 kHz PCM into `ssrc`'s bounded jitter queue under minimal lock duration.
    fn push_decoded_pcm(&self, ssrc: u32, pcm: &[f32], now: Instant) {
        if pcm.is_empty() || self.deafened.load(Ordering::Relaxed) {
            return;
        }
        // Keep only the trailing window if a burst exceeded the buffer cap so extend never reallocates.
        let keep_start = pcm.len().saturating_sub(MAX_PLAYBACK_BUFFER_SAMPLES) & !1;
        let slice = &pcm[keep_start..];
        let new_stream_fallback = {
            let Ok(streams) = self.playback_streams.lock() else {
                return;
            };
            if !streams.contains_key(&ssrc) {
                Some(SpeakerStream::new())
            } else {
                None
            }
        };

        let Ok(mut streams) = self.playback_streams.lock() else {
            return;
        };
        // Prune idle remote speakers here so the realtime WASAPI callback never frees HashMap memory.
        streams.retain(|&id, st| {
            id == ssrc || now.duration_since(st.last_active).as_secs() < SPEAKER_IDLE_TIMEOUT_SECS
        });
        let stream = streams
            .entry(ssrc)
            .or_insert_with(|| new_stream_fallback.unwrap_or_else(SpeakerStream::new));

        if stream.buf.len() + slice.len() > MAX_PLAYBACK_BUFFER_SAMPLES {
            // Trim back to target cushion (~120 ms) rather than hovering at ceiling, and arm anti-click ramp.
            let target_kept = OVERFLOW_TRIM_TARGET_SAMPLES.saturating_sub(slice.len());
            let excess = stream.buf.len().saturating_sub(target_kept);
            // Keep stereo L/R pair alignment by draining an even sample count.
            let even_drain = ((excess + 1) & !1).min(stream.buf.len() & !1);
            if even_drain > 0 {
                stream.buf.drain(..even_drain);
                let dropped_frames = (even_drain / 2) as f64;
                stream.pos = (stream.pos - dropped_frames).max(0.0);
                if stream.primed {
                    stream.arm_ramp();
                }
            }
        }
        stream.buf.extend(slice);
        stream.last_active = now;
    }

    /// Removes a participant's decoder and playback buffer immediately on disconnect (`Op 13`).
    pub fn remove_ssrc(&self, ssrc: u32) {
        if let Ok(mut map) = self.decoders.lock() {
            map.remove(&ssrc);
            let any_pending = map.values().any(|st| !st.pending.is_empty());
            self.pending_reorder_hint
                .store(any_pending, Ordering::Relaxed);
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
        if let Ok(mut streams) = playback_streams.try_lock() {
            for st in streams.values_mut() {
                st.reset_playout();
            }
        }
        return;
    }

    // Bounded non-blocking acquisition so the WASAPI audio thread never stalls on OS mutex waits.
    let mut streams_guard = None;
    for _ in 0..64 {
        if let Ok(guard) = playback_streams.try_lock() {
            streams_guard = Some(guard);
            break;
        }
        std::hint::spin_loop();
    }
    let Some(mut streams) = streams_guard else {
        out.fill(0.0);
        return;
    };

    let frames = out.len() / out_channels.max(1);
    let callback_src_frames = ((frames as f64) * ratio).round().max(1.0) as usize;
    let out_gain = controls.output_gain();

    // Prime only once enough 48 kHz cushion (~60 ms) is buffered, and arm a fade-in ramp from silence.
    for st in streams.values_mut() {
        if !st.primed && !st.buf.is_empty() {
            st.wait_frames = st.wait_frames.saturating_add(callback_src_frames);
            if st.buf.len() >= JITTER_PREBUFFER_SAMPLES
                || st.wait_frames >= JITTER_PREBUFFER_MAX_WAIT_FRAMES
            {
                st.primed = true;
                st.wait_frames = 0;
                st.empty_frames = 0;
                st.arm_ramp();
            }
        }
    }

    for f in 0..frames {
        let mut mix_l = 0.0f32;
        let mut mix_r = 0.0f32;

        for st in streams.values_mut() {
            if !st.primed {
                continue;
            }
            let avail = st.buf.len() / 2;
            let idx0 = st.pos.floor() as usize;

            if idx0 >= avail {
                // Clamp cursor so post-loop batch drain consumes cleanly down to empty.
                st.pos = avail as f64;
                if st.empty_frames == 0 {
                    st.ramp_from_l = st.last_l;
                    st.ramp_from_r = st.last_r;
                }
                let remain =
                    (1.0 - ((st.empty_frames + 1) as f32 / CLICK_RAMP_FRAMES as f32)).max(0.0);
                let fade_l = st.ramp_from_l * remain;
                let fade_r = st.ramp_from_r * remain;
                st.last_l = fade_l;
                st.last_r = fade_r;
                mix_l += fade_l;
                mix_r += fade_r;
                st.empty_frames = st.empty_frames.saturating_add(1);
                if st.empty_frames >= CLICK_RAMP_FRAMES {
                    // Re-arm jitter prebuffering once fade-out completes (~4 ms) instead of 20-50 Hz buzz cycling.
                    st.primed = false;
                    st.wait_frames = 0;
                    st.last_l = 0.0;
                    st.last_r = 0.0;
                    st.ramp_len = 0;
                    st.ramp_pos = 0;
                }
                continue;
            }

            if st.empty_frames > 0 {
                // Packet arrived mid-fadeout: ramp from the decaying tail to preserve waveform continuity.
                st.empty_frames = 0;
                st.arm_ramp();
            }

            let frac = (st.pos - (idx0 as f64)).clamp(0.0, 1.0) as f32;
            let l0 = st.buf[idx0 * 2];
            let r0 = st.buf[idx0 * 2 + 1];
            let (mut l, mut r) = if idx0 + 1 < avail {
                let l1 = st.buf[(idx0 + 1) * 2];
                let r1 = st.buf[(idx0 + 1) * 2 + 1];
                (l0 + (l1 - l0) * frac, r0 + (r1 - r0) * frac)
            } else {
                (l0, r0)
            };

            if st.ramp_len > 0 && st.ramp_pos < st.ramp_len {
                let alpha = (st.ramp_pos + 1) as f32 / (st.ramp_len as f32);
                l = st.ramp_from_l + (l - st.ramp_from_l) * alpha;
                r = st.ramp_from_r + (r - st.ramp_from_r) * alpha;
                st.ramp_pos += 1;
                if st.ramp_pos >= st.ramp_len {
                    st.ramp_len = 0;
                    st.ramp_pos = 0;
                }
            }

            st.last_l = l;
            st.last_r = r;
            mix_l += l;
            mix_r += r;
            st.pos += ratio;
        }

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

    // Drain consumed source frames once per callback instead of mutating VecDeque on every sample.
    for st in streams.values_mut() {
        let avail = st.buf.len() / 2;
        let consumed = (st.pos.floor() as usize).min(avail);
        if consumed > 0 {
            st.buf.drain(..consumed * 2);
            st.pos = (st.pos - consumed as f64).max(0.0);
        }
        if !st.primed && st.buf.is_empty() {
            st.pos = 0.0;
        }
    }
}
