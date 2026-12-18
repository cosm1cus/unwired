//! Opus (embedded libopus): the controller's speaker/headphones and its mic.

use audiopus_sys as ffi;
use std::ffi::CStr;

const APP_RESTRICTED_LOWDELAY: i32 = 2051; // CELT only, minimum latency
const SET_BITRATE: i32 = 4002;
const SET_VBR: i32 = 4006;
const SET_COMPLEXITY: i32 = 4010;
const SET_EXPERT_FRAME_DURATION: i32 = 4040;
const FRAMESIZE_10_MS: i32 = 5003;

pub fn version() -> String {
    unsafe { CStr::from_ptr(ffi::opus_get_version_string()).to_string_lossy().into_owned() }
}

/// 48 kHz stereo, 10 ms frames (480 samples), CBR of exactly `frame_bytes` bytes.
pub struct Encoder {
    st: *mut ffi::OpusEncoder,
    frame_bytes: usize,
}
unsafe impl Send for Encoder {}

impl Encoder {
    pub fn new(frame_bytes: usize) -> Option<Encoder> {
        let mut err = 0;
        let st = unsafe { ffi::opus_encoder_create(48000, 2, APP_RESTRICTED_LOWDELAY, &mut err) };
        if err != 0 || st.is_null() {
            return None;
        }
        unsafe {
            ffi::opus_encoder_ctl(st, SET_EXPERT_FRAME_DURATION, FRAMESIZE_10_MS);
            ffi::opus_encoder_ctl(st, SET_BITRATE, (frame_bytes * 8 * 100) as i32);
            ffi::opus_encoder_ctl(st, SET_VBR, 0i32);
            ffi::opus_encoder_ctl(st, SET_COMPLEXITY, 0i32);
        }
        Some(Encoder { st, frame_bytes })
    }

    /// 480 stereo samples (960 i16) -> a frame of exactly `frame_bytes` bytes.
    pub fn encode(&mut self, pcm: &[i16]) -> Option<Vec<u8>> {
        let mut out = vec![0u8; self.frame_bytes];
        let n = unsafe {
            ffi::opus_encode(self.st, pcm.as_ptr(), 480, out.as_mut_ptr(), self.frame_bytes as i32)
        };
        if n < 0 {
            return None;
        }
        Some(out) // the tail stays zero, as in the Python version
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe { ffi::opus_encoder_destroy(self.st) }
    }
}

/// Mono 48 kHz (DualSense mic: 71-byte packets, 10 ms).
pub struct Decoder {
    st: *mut ffi::OpusDecoder,
}
unsafe impl Send for Decoder {}

impl Decoder {
    pub fn new() -> Option<Decoder> {
        let mut err = 0;
        let st = unsafe { ffi::opus_decoder_create(48000, 1, &mut err) };
        if err != 0 || st.is_null() {
            return None;
        }
        Some(Decoder { st })
    }

    pub fn decode(&mut self, pkt: &[u8]) -> Option<Vec<i16>> {
        let mut pcm = vec![0i16; 960];
        let n = unsafe { ffi::opus_decode(self.st, pkt.as_ptr(), pkt.len() as i32, pcm.as_mut_ptr(), 960, 0) };
        if n < 0 {
            return None;
        }
        pcm.truncate(n as usize);
        Some(pcm)
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe { ffi::opus_decoder_destroy(self.st) }
    }
}
