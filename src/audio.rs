use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK,
    IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX,
    WAVEFORMATEXTENSIBLE, eConsole, eRender,
};
use windows::Win32::Media::KernelStreaming::{
    KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE,
};
use windows::Win32::Media::Multimedia::{
    KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};

use crate::state::ShareStore;

const WAVE_FORMAT_PCM_TAG: u16 = 1;
const MAX_AUDIO_RING: usize = 36;

struct AudioHubState {
    seq: u64,
    sample_rate: u32,
    channels: u16,
    active: bool,
    chunks: VecDeque<(u64, Arc<Vec<u8>>)>,
}

pub struct AudioHub {
    state: Mutex<AudioHubState>,
    cv: Condvar,
}

impl AudioHub {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(AudioHubState {
                seq: 0,
                sample_rate: 48000,
                channels: 2,
                active: false,
                chunks: VecDeque::with_capacity(MAX_AUDIO_RING),
            }),
            cv: Condvar::new(),
        }
    }

    pub fn set_format(&self, sample_rate: u32, channels: u16) {
        if let Ok(mut g) = self.state.lock() {
            g.sample_rate = sample_rate.max(8000);
            g.channels = channels.clamp(1, 2);
            g.active = true;
            self.cv.notify_all();
        }
    }

    pub fn format(&self) -> (u32, u16, bool) {
        if let Ok(g) = self.state.lock() {
            (g.sample_rate, g.channels, g.active)
        } else {
            (48000, 2, false)
        }
    }

    pub fn current_seq(&self) -> u64 {
        self.state.lock().map(|g| g.seq).unwrap_or(0)
    }

    pub fn publish_pcm(&self, pcm_bytes: Vec<u8>) {
        if pcm_bytes.is_empty() {
            return;
        }
        if let Ok(mut g) = self.state.lock() {
            g.seq = g.seq.wrapping_add(1);
            g.active = true;
            let seq = g.seq;
            if g.chunks.len() >= MAX_AUDIO_RING {
                g.chunks.pop_front();
            }
            g.chunks.push_back((seq, Arc::new(pcm_bytes)));
            self.cv.notify_all();
        }
    }

    pub fn mark_stopped(&self) {
        if let Ok(mut g) = self.state.lock() {
            g.active = false;
            g.chunks.clear();
            g.seq = g.seq.wrapping_add(1);
            self.cv.notify_all();
        }
    }

    pub fn wait_next_chunk(&self, last_seq: u64, timeout: Duration) -> Option<(u64, Arc<Vec<u8>>)> {
        let Ok(mut g) = self.state.lock() else {
            return None;
        };
        if !g.active {
            return None;
        }
        if let Some(found) = find_next_chunk(&g.chunks, last_seq) {
            return Some(found);
        }
        let Ok((next, _)) = self.cv.wait_timeout(g, timeout) else {
            return None;
        };
        g = next;
        if !g.active {
            return None;
        }
        find_next_chunk(&g.chunks, last_seq)
    }
}

fn find_next_chunk(
    chunks: &VecDeque<(u64, Arc<Vec<u8>>)>,
    last_seq: u64,
) -> Option<(u64, Arc<Vec<u8>>)> {
    for (seq, data) in chunks {
        if *seq > last_seq {
            return Some((*seq, Arc::clone(data)));
        }
    }
    None
}

pub fn build_streaming_wav_header(sample_rate: u32, channels: u16) -> [u8; 44] {
    let bits_per_sample: u16 = 16;
    let block_align: u16 = channels * (bits_per_sample / 8);
    let byte_rate: u32 = sample_rate * (block_align as u32);
    let mut hdr = [0u8; 44];
    hdr[0..4].copy_from_slice(b"RIFF");
    hdr[4..8].copy_from_slice(&0x7FFF_FFFFu32.to_le_bytes());
    hdr[8..12].copy_from_slice(b"WAVE");
    hdr[12..16].copy_from_slice(b"fmt ");
    hdr[16..20].copy_from_slice(&16u32.to_le_bytes());
    hdr[20..22].copy_from_slice(&1u16.to_le_bytes());
    hdr[22..24].copy_from_slice(&channels.to_le_bytes());
    hdr[24..28].copy_from_slice(&sample_rate.to_le_bytes());
    hdr[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    hdr[32..34].copy_from_slice(&block_align.to_le_bytes());
    hdr[34..36].copy_from_slice(&bits_per_sample.to_le_bytes());
    hdr[36..40].copy_from_slice(b"data");
    hdr[40..44].copy_from_slice(&0x7FFF_F000u32.to_le_bytes());
    hdr
}

#[derive(Clone, Copy)]
enum SampleFmt {
    Float32,
    Int16,
}

pub fn spawn_audio_loop(store: Arc<Mutex<ShareStore>>, audio_hub: Arc<AudioHub>) {
    thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);

        loop {
            let (exiting, want_audio) = match store.lock() {
                Ok(g) => (g.exiting, g.streaming && g.settings.share_audio),
                Err(_) => break,
            };
            if exiting {
                audio_hub.mark_stopped();
                break;
            }
            if !want_audio {
                audio_hub.mark_stopped();
                thread::sleep(Duration::from_millis(120));
                continue;
            }

            if run_wasapi_session(&store, &audio_hub).is_err() {
                audio_hub.mark_stopped();
                thread::sleep(Duration::from_millis(500));
            }
        }

        CoUninitialize();
    });
}

unsafe fn run_wasapi_session(
    store: &Arc<Mutex<ShareStore>>,
    audio_hub: &Arc<AudioHub>,
) -> Result<(), ()> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|_| ())?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|_| ())?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None).map_err(|_| ())?;
        let mix_ptr: *mut WAVEFORMATEX = client.GetMixFormat().map_err(|_| ())?;
        if mix_ptr.is_null() {
            return Err(());
        }

        let sample_rate = (*mix_ptr).nSamplesPerSec;
        let in_channels = (*mix_ptr).nChannels.max(1) as usize;
        let bits = (*mix_ptr).wBitsPerSample;
        let tag = (*mix_ptr).wFormatTag;

        let sample_fmt = if tag as u32 == WAVE_FORMAT_IEEE_FLOAT && bits == 32 {
            SampleFmt::Float32
        } else if tag == WAVE_FORMAT_PCM_TAG && bits == 16 {
            SampleFmt::Int16
        } else if tag as u32 == WAVE_FORMAT_EXTENSIBLE {
            let ext = &*(mix_ptr as *const WAVEFORMATEXTENSIBLE);
            let sub = ext.SubFormat;
            if sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT && bits == 32 {
                SampleFmt::Float32
            } else if sub == KSDATAFORMAT_SUBTYPE_PCM && bits == 16 {
                SampleFmt::Int16
            } else {
                CoTaskMemFree(Some(mix_ptr as *const c_void));
                return Err(());
            }
        } else {
            CoTaskMemFree(Some(mix_ptr as *const c_void));
            return Err(());
        };

        let init_res = client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK,
            400_000,
            0,
            mix_ptr,
            None,
        );
        CoTaskMemFree(Some(mix_ptr as *const c_void));
        init_res.map_err(|_| ())?;

        let capture: IAudioCaptureClient = client.GetService().map_err(|_| ())?;
        client.Start().map_err(|_| ())?;

        let decim = if sample_rate > 48000 {
            (sample_rate / 48000).max(2) as usize
        } else {
            1usize
        };
        let out_rate = (sample_rate / (decim as u32)).max(8000);

        audio_hub.set_format(out_rate, 2);
        let silence_chunk_frames = (out_rate / 50).max(256) as usize;
        let silence_chunk = vec![0u8; silence_chunk_frames * 4];
        let mut last_emit = Instant::now();

        loop {
            let (exiting, active_audio, muted) = match store.lock() {
                Ok(g) => (
                    g.exiting,
                    g.streaming && g.settings.share_audio,
                    g.paused || g.blanked,
                ),
                Err(_) => break,
            };
            if exiting || !active_audio {
                let _ = client.Stop();
                audio_hub.mark_stopped();
                return Ok(());
            }

            let mut got_packet = false;
            loop {
                let Ok(packet_frames) = capture.GetNextPacketSize() else {
                    let _ = client.Stop();
                    return Err(());
                };
                if packet_frames == 0 {
                    break;
                }
                let mut data_ptr = std::ptr::null_mut();
                let mut num_frames = 0u32;
                let mut flags = 0u32;
                if capture
                    .GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None)
                    .is_err()
                {
                    let _ = client.Stop();
                    return Err(());
                }

                let frames = num_frames as usize;
                let out_frames = frames / decim;
                let pcm_out = if out_frames == 0 {
                    Vec::new()
                } else if muted
                    || (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0
                    || data_ptr.is_null()
                {
                    vec![0u8; out_frames * 4]
                } else {
                    convert_to_stereo_i16(data_ptr, frames, in_channels, decim, sample_fmt)
                };

                let _ = capture.ReleaseBuffer(num_frames);
                if !pcm_out.is_empty() {
                    audio_hub.publish_pcm(pcm_out);
                    last_emit = Instant::now();
                    got_packet = true;
                }
            }

            if !got_packet && last_emit.elapsed() >= Duration::from_millis(20) {
                audio_hub.publish_pcm(silence_chunk.clone());
                last_emit = Instant::now();
            }

            thread::sleep(Duration::from_millis(8));
        }

        let _ = client.Stop();
        Ok(())
    }
}

unsafe fn convert_to_stereo_i16(
    data_ptr: *const u8,
    frames: usize,
    in_channels: usize,
    decim: usize,
    fmt: SampleFmt,
) -> Vec<u8> {
    let out_frames = frames / decim.max(1);
    let mut out = Vec::with_capacity(out_frames * 4);
    match fmt {
        SampleFmt::Float32 => {
            let floats = unsafe {
                std::slice::from_raw_parts(data_ptr as *const f32, frames * in_channels)
            };
            convert_f32_slice_to_stereo_i16(floats, in_channels, decim.max(1), &mut out);
        }
        SampleFmt::Int16 => {
            let ints = unsafe {
                std::slice::from_raw_parts(data_ptr as *const i16, frames * in_channels)
            };
            let step = decim.max(1);
            for block in ints.chunks_exact(in_channels * step) {
                let mut sum_l = 0i32;
                let mut sum_r = 0i32;
                for frame in block.chunks_exact(in_channels) {
                    sum_l += frame[0] as i32;
                    sum_r += if in_channels > 1 { frame[1] as i32 } else { frame[0] as i32 };
                }
                let l = (sum_l / step as i32).clamp(-32768, 32767) as i16;
                let r = (sum_r / step as i32).clamp(-32768, 32767) as i16;
                out.extend_from_slice(&l.to_le_bytes());
                out.extend_from_slice(&r.to_le_bytes());
            }
        }
    }
    out
}

fn convert_f32_slice_to_stereo_i16(
    floats: &[f32],
    in_channels: usize,
    decim: usize,
    out: &mut Vec<u8>,
) {
    let step = decim.max(1);
    let inv = 1.0 / (step as f32);
    for block in floats.chunks_exact(in_channels * step) {
        let mut sum_l = 0.0f32;
        let mut sum_r = 0.0f32;
        for frame in block.chunks_exact(in_channels) {
            sum_l += frame[0];
            sum_r += if in_channels > 1 { frame[1] } else { frame[0] };
        }
        let l = ((sum_l * inv).clamp(-1.0, 1.0) * 32767.0) as i16;
        let r = ((sum_r * inv).clamp(-1.0, 1.0) * 32767.0) as i16;
        out.extend_from_slice(&l.to_le_bytes());
        out.extend_from_slice(&r.to_le_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_float32_audio_to_stereo_i16_le() {
        let samples = [0.5f32, -0.5f32, 1.5f32, -1.5f32];
        let mut out = Vec::new();
        convert_f32_slice_to_stereo_i16(&samples, 2, 1, &mut out);
        assert_eq!(out.len(), 8);
        let l0 = i16::from_le_bytes([out[0], out[1]]);
        let r0 = i16::from_le_bytes([out[2], out[3]]);
        let l1 = i16::from_le_bytes([out[4], out[5]]);
        let r1 = i16::from_le_bytes([out[6], out[7]]);
        assert!(l0 > 16000 && r0 < -16000);
        assert_eq!(l1, 32767);
        assert_eq!(r1, -32767);

        let mut dec = Vec::new();
        convert_f32_slice_to_stereo_i16(&[0.5, -0.5, 0.5, -0.5], 2, 2, &mut dec);
        assert_eq!(dec.len(), 4);
    }

    #[test]
    fn builds_valid_streaming_wav_header() {
        let hdr = build_streaming_wav_header(48000, 2);
        assert_eq!(&hdr[0..4], b"RIFF");
        assert_eq!(&hdr[8..12], b"WAVE");
        assert_eq!(&hdr[36..40], b"data");
        assert_eq!(u32::from_le_bytes([hdr[24], hdr[25], hdr[26], hdr[27]]), 48000);
    }
}
