use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream, StreamConfig};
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

/// Holds the active Windows WASAPI microphone and speaker streams.
///
/// Dropping `AudioEngine` stops and releases both hardware audio devices cleanly.
pub struct AudioEngine {
    _input_stream: Option<Stream>,
    _output_stream: Option<Stream>,
    playback_buf: Arc<Mutex<VecDeque<f32>>>,
    decoders: Mutex<HashMap<u32, OpusDecoder>>,
    deafened: Arc<AtomicBool>,
}

impl AudioEngine {
    /// Initializes default WASAPI microphone capture and speaker playback.
    ///
    /// Returns `(AudioEngine, mic_opus_rx)` where `mic_opus_rx` yields 20 ms Opus-encoded
    /// packets ready for DAVE + RTP encryption. If either mic or speaker is missing,
    /// continues gracefully with the available device instead of crashing.
    pub fn start(
        muted: Arc<AtomicBool>,
        deafened: Arc<AtomicBool>,
    ) -> Result<(Self, mpsc::Receiver<Vec<u8>>), String> {
        let host = cpal::default_host();
        let (mic_tx, mic_rx) = mpsc::channel::<Vec<u8>>(32);
        let playback_buf: Arc<Mutex<VecDeque<f32>>> =
            Arc::new(Mutex::new(VecDeque::with_capacity(MAX_PLAYBACK_BUFFER_SAMPLES)));

        let input_stream = build_input_stream(&host, mic_tx, Arc::clone(&muted)).ok();
        let output_stream =
            build_output_stream(&host, Arc::clone(&playback_buf), Arc::clone(&deafened)).ok();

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
                _input_stream: input_stream,
                _output_stream: output_stream,
                playback_buf,
                decoders: Mutex::new(HashMap::new()),
                deafened,
            },
            mic_rx,
        ))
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

/// Opens the default WASAPI microphone, resamples to 48 kHz stereo, and encodes 20 ms Opus frames.
fn build_input_stream(
    host: &cpal::Host,
    mic_tx: mpsc::Sender<Vec<u8>>,
    muted: Arc<AtomicBool>,
) -> Result<Stream, String> {
    let device = host
        .default_input_device()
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
    }));

    let err_fn = |err| tracing::warn!(error = %err, "WASAPI input stream error");

    match sample_format {
        SampleFormat::F32 => {
            let st = Arc::clone(&state);
            device
                .build_input_stream(
                    config,
                    move |data: &[f32], _| {
                        process_mic_samples(data, in_channels, in_rate, &muted, &st, &mic_tx);
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| e.to_string())
        }
        SampleFormat::I16 => {
            let st = Arc::clone(&state);
            device
                .build_input_stream(
                    config,
                    move |data: &[i16], _| {
                        let f32_data: Vec<f32> =
                            data.iter().map(|&s| f32::from(s) / 32768.0).collect();
                        process_mic_samples(&f32_data, in_channels, in_rate, &muted, &st, &mic_tx);
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| e.to_string())
        }
        SampleFormat::U16 => {
            let st = Arc::clone(&state);
            device
                .build_input_stream(
                    config,
                    move |data: &[u16], _| {
                        let f32_data: Vec<f32> = data
                            .iter()
                            .map(|&s| (f32::from(s) - 32768.0) / 32768.0)
                            .collect();
                        process_mic_samples(&f32_data, in_channels, in_rate, &muted, &st, &mic_tx);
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
}

/// Converts captured microphone frames to 48 kHz stereo `f32`, encodes 20 ms Opus packets,
/// and forwards them non-blockingly to the UDP sender task.
fn process_mic_samples(
    samples: &[f32],
    in_channels: usize,
    in_rate: u32,
    muted: &AtomicBool,
    state: &Mutex<MicEncoderState>,
    mic_tx: &mpsc::Sender<Vec<u8>>,
) {
    if muted.load(Ordering::Relaxed) || samples.is_empty() {
        return;
    }

    let Ok(mut st) = state.lock() else {
        return;
    };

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

/// Opens the default WASAPI speaker stream and drains decoded 48 kHz stereo PCM frames.
fn build_output_stream(
    host: &cpal::Host,
    playback_buf: Arc<Mutex<VecDeque<f32>>>,
    deafened: Arc<AtomicBool>,
) -> Result<Stream, String> {
    let device = host
        .default_output_device()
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
