use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use windows::Win32::Media::Audio::{
    waveInAddBuffer, waveInClose, waveInOpen, waveInPrepareHeader, waveInReset, waveInStart,
    waveInStop, waveInUnprepareHeader, CALLBACK_NULL, HWAVEIN, WAVEFORMATEX, WAVEHDR,
    WAVE_FORMAT_PCM, WAVE_MAPPER, WHDR_DONE,
};

pub const SAMPLE_RATE: u32 = 16_000;
const CHANNELS: u16 = 1;
const BITS_PER_SAMPLE: u16 = 16;
const BLOCK_ALIGN: u16 = CHANNELS * (BITS_PER_SAMPLE / 8);
const CHUNK_MS: usize = 50;
const CHUNK_SAMPLES: usize = (SAMPLE_RATE as usize * CHUNK_MS) / 1000;
const CHUNK_BYTES: usize = CHUNK_SAMPLES * (BITS_PER_SAMPLE as usize / 8);
const NUM_BUFFERS: usize = 4;

/// Stats returned alongside a recorded utterance.
#[derive(Debug, Clone)]
pub struct RecordingResult {
    pub wav_bytes: Vec<u8>,
    pub duration_ms: u64,
    pub peak_rms: f32,
    pub detected_speech: bool,
}

/// Captures 16 kHz mono 16-bit PCM audio from the default Windows microphone
/// with cooperative double-`Esc` abort and energy-based silence detection (VAD).
pub fn record_utterance(
    max_duration: Duration,
    silence_timeout: Duration,
    abort: Arc<AtomicBool>,
    show_meter: bool,
) -> Result<RecordingResult> {
    let format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: CHANNELS,
        nSamplesPerSec: SAMPLE_RATE,
        nAvgBytesPerSec: SAMPLE_RATE * BLOCK_ALIGN as u32,
        nBlockAlign: BLOCK_ALIGN,
        wBitsPerSample: BITS_PER_SAMPLE,
        cbSize: 0,
    };

    let mut hwi = HWAVEIN::default();
    let res = unsafe { waveInOpen(Some(&mut hwi), WAVE_MAPPER, &format, 0, 0, CALLBACK_NULL) };
    if res != 0 {
        bail!("waveInOpen failed with MMRESULT={} (check default microphone)", res);
    }

    let mut buffers: Vec<Box<[u8; CHUNK_BYTES]>> = (0..NUM_BUFFERS)
        .map(|_| Box::new([0u8; CHUNK_BYTES]))
        .collect();
    let mut headers: Vec<WAVEHDR> = buffers
        .iter_mut()
        .map(|buf| WAVEHDR {
            lpData: windows::core::PSTR(buf.as_mut_ptr()),
            dwBufferLength: CHUNK_BYTES as u32,
            ..Default::default()
        })
        .collect();

    unsafe {
        for hdr in &mut headers {
            let r = waveInPrepareHeader(hwi, hdr, std::mem::size_of::<WAVEHDR>() as u32);
            if r != 0 {
                let _ = waveInClose(hwi);
                bail!("waveInPrepareHeader failed ({})", r);
            }
            let r = waveInAddBuffer(hwi, hdr, std::mem::size_of::<WAVEHDR>() as u32);
            if r != 0 {
                let _ = waveInClose(hwi);
                bail!("waveInAddBuffer failed ({})", r);
            }
        }
        let r = waveInStart(hwi);
        if r != 0 {
            let _ = waveInClose(hwi);
            bail!("waveInStart failed ({})", r);
        }
    }

    let mut pcm_data: Vec<u8> = Vec::with_capacity(SAMPLE_RATE as usize * 2 * 5);
    let start = Instant::now();
    let mut last_speech = start;
    let mut detected_speech = false;
    let mut peak_rms = 0.0_f32;
    let speech_threshold = 0.025_f32;
    let mut next_idx = 0usize;

    while start.elapsed() < max_duration {
        if abort.load(Ordering::SeqCst) {
            break;
        }

        let hdr = &mut headers[next_idx];
        if (hdr.dwFlags & WHDR_DONE) != 0 {
            let recorded = hdr.dwBytesRecorded as usize;
            if recorded > 0 {
                let slice = &buffers[next_idx][..recorded];
                let rms = calc_rms(slice);
                if rms > peak_rms {
                    peak_rms = rms;
                }
                if rms >= speech_threshold {
                    detected_speech = true;
                    last_speech = Instant::now();
                }
                if show_meter {
                    let bars = ((rms * 140.0).round() as usize).min(24);
                    eprint!("\r[Mic] {:<24} rms={:.3}", "#".repeat(bars), rms);
                }
                pcm_data.extend_from_slice(slice);
            }

            hdr.dwFlags &= !WHDR_DONE;
            hdr.dwBytesRecorded = 0;
            unsafe {
                let _ = waveInAddBuffer(hwi, hdr, std::mem::size_of::<WAVEHDR>() as u32);
            }
            next_idx = (next_idx + 1) % NUM_BUFFERS;

            if detected_speech && last_speech.elapsed() >= silence_timeout {
                break;
            }
        } else {
            thread::sleep(Duration::from_millis(8));
        }
    }

    if show_meter {
        eprintln!();
    }

    unsafe {
        let _ = waveInStop(hwi);
        let _ = waveInReset(hwi);
        for hdr in &mut headers {
            let _ = waveInUnprepareHeader(hwi, hdr, std::mem::size_of::<WAVEHDR>() as u32);
        }
        let _ = waveInClose(hwi);
    }

    let duration_ms = (pcm_data.len() as u64 * 1000) / (SAMPLE_RATE as u64 * BLOCK_ALIGN as u64);
    let wav_bytes = wrap_pcm_wav(&pcm_data);

    // Silence unused import warning safety on c_void if needed
    let _: Option<*const c_void> = None;

    Ok(RecordingResult {
        wav_bytes,
        duration_ms,
        peak_rms,
        detected_speech,
    })
}

fn calc_rms(pcm16: &[u8]) -> f32 {
    let mut sum = 0.0_f64;
    let mut count = 0usize;
    for chunk in pcm16.chunks_exact(2) {
        let sample = i16::from_le_bytes([chunk[0], chunk[1]]) as f64 / 32768.0;
        sum += sample * sample;
        count += 1;
    }
    if count == 0 {
        0.0
    } else {
        (sum / count as f64).sqrt() as f32
    }
}

/// Wraps raw 16 kHz mono 16-bit PCM bytes into a standard RIFF/WAVE file buffer.
fn wrap_pcm_wav(pcm: &[u8]) -> Vec<u8> {
    let data_len = pcm.len() as u32;
    let byte_rate = SAMPLE_RATE * BLOCK_ALIGN as u32;
    let mut out = Vec::with_capacity(44 + pcm.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    out.extend_from_slice(&CHANNELS.to_le_bytes());
    out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&BLOCK_ALIGN.to_le_bytes());
    out.extend_from_slice(&BITS_PER_SAMPLE.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(pcm);
    out
}
