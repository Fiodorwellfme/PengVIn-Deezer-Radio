// SPDX-License-Identifier: GPL-3.0-or-later
//! PipeWire feeds either the native vehicle mixer or the phone stream.
//! Neither audio thread waits on the other or calls into desktop services.
use crate::Services;
use crate::{
    backend::{PAUSED, POWERED, SELECTED, VALID},
    native::host,
};
use std::{
    ffi::c_void,
    sync::{
        Mutex, OnceLock,
        atomic::{
            AtomicU8, AtomicU64, AtomicUsize,
            Ordering::{AcqRel, Acquire, Relaxed, Release},
        },
    },
};

// +2 dB at the station input, calibrated against nine built-in music stations.
// Fold 10^(2/20) into the S16 conversion. Keep peaks in float through RadioDSP.
const INPUT_GAIN: f32 = 1.258_925_4;
const PCM_SCALE: f32 = INPUT_GAIN / 32768.0;
const FRAMES: usize = 256;
const CAPACITY: usize = 16384; // two maximum capture callbacks
const STRIDE: usize = FRAMES * size_of::<f32>();
const DSP_TABLE: usize = 0xaa341b8;
const MIXER: usize = 0xa924088;
const POOL: usize = 0xa923120;
static STATION: AtomicU64 = AtomicU64::new(0);
static PCM: Feed = Feed::new();
static PORTABLE: OnceLock<Mutex<Option<Portable>>> = OnceLock::new();

// This stream goes straight to the host's clamped output, bypassing RadioDSP.
// Preserve unity headroom even with the Deezer desktop volume at maximum.
static PHONE_PERCENT: AtomicU8 = AtomicU8::new(100);
pub fn phone_volume(delta: i8) -> u8 {
    let volume = PHONE_PERCENT
        .load(Relaxed)
        .saturating_add_signed(delta * 10)
        .min(100);
    PHONE_PERCENT.store(volume, Relaxed);
    volume
}

struct Portable {
    gain: f32,
    primed: bool,
    services: ::native::Host,
    handle: u32,
    samples: Box<[f32; CAPACITY]>,
}
impl Drop for Portable {
    fn drop(&mut self) {
        let audio = self.services.audio();
        audio.stream_flush(self.handle);
        audio.stream_close(self.handle);
    }
}

/// Enable a direct stereo host stream for phone playback away from a powered
/// Deezer vehicle receiver. Called by the serialized runtime worker, never by
/// PipeWire's process callback. Repeated state publications are idempotent.
#[unsafe(no_mangle)]
pub extern "C" fn deezer_portable(enabled: bool) -> bool {
    let Some(services) = host().and_then(|a| unsafe { ::native::Host::from_raw(a) }) else {
        return false;
    };
    let portable = PORTABLE.get_or_init(|| Mutex::new(None));
    let Ok(mut guard) = portable.lock() else {
        return false;
    };
    if enabled {
        if guard.is_some() {
            return true;
        }
        let audio = services.audio();
        let Some(handle) = audio.stream_open(48000, 2, 1.0) else {
            return false;
        };
        if !audio.stream_set_paused(handle, true) {
            audio.stream_close(handle);
            return false;
        }
        *guard = Some(Portable {
            gain: f32::from(PHONE_PERCENT.load(Relaxed)) / 100.,
            primed: false,
            services,
            handle,
            samples: Box::new([0.0; CAPACITY]),
        });
        true
    } else {
        if let Some(stream) = guard.take() {
            drop(stream);
        }
        true
    }
}

fn portable_write(data: &[u8]) -> usize {
    let Some(lock) = PORTABLE.get() else {
        return 0;
    };
    // Never block PipeWire's audio callback on stream open/close or another
    // host call. The owner thread may retry after this callback returns.
    let Ok(mut guard) = lock.try_lock() else {
        return 0;
    };
    let Some(stream) = guard.as_mut() else {
        return 0;
    };
    if data.len() / 2 > stream.samples.len() {
        return 0;
    }
    let samples = &mut stream.samples[..data.len() / 2];
    let target = f32::from(PHONE_PERCENT.load(Relaxed)) / 100.;
    phone_pcm(data, samples, stream.gain, target);
    stream.gain = target;
    let audio = stream.services.audio();
    let written = audio.stream_write(stream.handle, samples);
    if !stream.primed {
        // The host drains 10 ms periods on an independent clock. Queue a
        // period plus a capture quantum before starting, within its 200 ms ring.
        let quantum = data.len() / 4;
        let reserve = (480 + quantum).min(9600 - quantum);
        if audio.stream_queued(stream.handle) >= reserve {
            stream.primed = audio.stream_set_paused(stream.handle, false);
        }
    }
    written
}

// Ramp a level change over one capture block, identically in both channels.
fn phone_pcm(input: &[u8], output: &mut [f32], from: f32, to: f32) {
    debug_assert_eq!(input.len(), 2 * output.len());
    let frames = output.len() / 2;
    for (i, (pair, out)) in input
        .as_chunks::<4>()
        .0
        .iter()
        .zip(output.as_chunks_mut::<2>().0)
        .enumerate()
    {
        let scale = (from + (to - from) * ((i + 1) as f32 / frames as f32)) / 32768.;
        out[0] = f32::from(i16::from_ne_bytes([pair[0], pair[1]])) * scale;
        out[1] = f32::from(i16::from_ne_bytes([pair[2], pair[3]])) * scale;
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Output {
    context: *mut c_void,
    write: unsafe extern "C" fn(*mut c_void, *const i16, usize) -> usize,
    flush: unsafe extern "C" fn(*mut c_void),
    favourite: unsafe extern "C" fn(*const std::ffi::c_char, *const std::ffi::c_char, u64, u32),
}
pub fn output() -> Output {
    Output {
        context: std::ptr::null_mut(),
        write,
        flush,
        favourite: crate::favourite::request,
    }
}
unsafe extern "C" fn write(_: *mut c_void, data: *const i16, len: usize) -> usize {
    let epoch = PCM.epoch.load(Acquire);
    if data.is_null() || len > CAPACITY || !len.is_multiple_of(2) {
        return 0;
    }
    // A selected vehicle station is the only route into the native radio mixer.
    // A phone can use the host stream only while that station is inactive.
    // PipeWire offsets need not be aligned for i16.
    let samples = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), len * 2) };
    if STATION.load(Acquire) == 0 {
        return portable_write(samples);
    }
    PCM.push(samples, epoch) * 2
}
unsafe extern "C" fn flush(_: *mut c_void) {
    PCM.clear()
}

struct Feed {
    // Epoch and stereo frame published together. A pause can invalidate even a
    // partially written callback without blocking either real-time thread.
    frames: [AtomicU64; CAPACITY],
    epoch: AtomicU64,
    head: AtomicUsize,
    tail: AtomicUsize,
    quantum: AtomicUsize,
    running: std::sync::atomic::AtomicBool,
}
impl Feed {
    const fn new() -> Self {
        Self {
            frames: [const { AtomicU64::new(0) }; CAPACITY],
            epoch: AtomicU64::new(0),
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            quantum: AtomicUsize::new(0),
            running: std::sync::atomic::AtomicBool::new(false),
        }
    }
    fn clear(&self) {
        self.epoch.fetch_add(1, AcqRel);
        self.tail.fetch_max(self.head.load(Acquire), AcqRel);
        self.running.store(false, Release);
    }
    fn push(&self, data: &[u8], epoch: u64) -> usize {
        let head = self.head.load(Relaxed);
        let n = data.len() / 4;
        if n == 0 || n > CAPACITY / 2 {
            return 0;
        }
        self.quantum.store(n, Relaxed);
        // Keep live data when the title has stalled. A racing consumer loses
        // its claim on the old block and discards its temporary copy.
        self.tail
            .fetch_max((head + n).saturating_sub(CAPACITY), AcqRel);
        for (i, &pair) in data.as_chunks::<4>().0.iter().enumerate() {
            let packed = u32::from_le_bytes(pair);
            self.frames[(head + i) % CAPACITY].store((epoch << 32) | u64::from(packed), Relaxed);
        }
        self.head.store(head + n, Release);
        n
    }
    fn pull(&self, out: &mut [[f32; FRAMES]; 2]) -> bool {
        let epoch = self.epoch.load(Acquire);
        let tail = self.tail.load(Acquire);
        let head = self.head.load(Acquire);
        let quantum = self.quantum.load(Relaxed).max(FRAMES);
        let ready = head.saturating_sub(tail);
        // Prime with one capture period in reserve for the independent clocks.
        if ready < FRAMES || (!self.running.load(Acquire) && ready < 2 * quantum) {
            self.running.store(false, Release);
            return false;
        }
        let start = tail.max(head.saturating_sub(3 * quantum));
        let end = start + FRAMES;
        let mut valid = true;
        for i in 0..FRAMES {
            let frame = self.frames[(start + i) % CAPACITY].load(Relaxed);
            valid &= (frame >> 32) == (epoch as u32 as u64);
            out[0][i] = frame as i16 as f32 * PCM_SCALE;
            out[1][i] = (frame >> 16) as i16 as f32 * PCM_SCALE;
        }
        if self
            .tail
            .compare_exchange(tail, end, AcqRel, Acquire)
            .is_err()
        {
            return false;
        }
        self.running.store(true, Release);
        valid && self.epoch.load(Acquire) == epoch
    }
}
pub fn select(station: usize, flags: u32) {
    let active = flags & (VALID | SELECTED | POWERED | PAUSED) == VALID | SELECTED | POWERED;
    let next = if active { station as u64 } else { 0 };
    if STATION.swap(next, AcqRel) != next {
        PCM.clear()
    }
}

pub fn stage(a: &native::HostApi) -> bool {
    // One direct call per mixer tick, after clearing all group planes and
    // applying command updates, before voices and effect chains are mixed.
    unsafe {
        (a.hooks.stage_call)(
            a.hooks.ctx,
            a.title_base + 0x6d8eef,
            a.title_base + 0x4da42e0,
            Some(mix),
            None,
            0,
            STATION.as_ptr().cast_const(),
            false,
        )
    }
}
unsafe extern "C" fn mix(_: usize, regs: *mut native::hooks::Regs) {
    let station = STATION.load(Acquire) as usize;
    if station == 0 {
        return;
    }
    let Some(s) = crate::SERVICES.get() else {
        return;
    };
    let mixer = unsafe { (*regs).rsi as usize };
    let mut planes = [[0f32; FRAMES]; 2];
    if PCM.pull(&mut planes) && STATION.load(Acquire) as usize == station {
        let _ = submit(s, mixer, station, &planes);
    }
}

// RadioDSP is the first of four per-station groups. The first pair feeds
// DjSc -> stereo and mono radio buses -> vehicle receivers. The remaining
// pairs belong to other inputs. Never cache a slot or a plane across ticks.
fn submit(s: &Services, mixer: usize, station: usize, planes: &[[f32; FRAMES]; 2]) -> Option<()> {
    let base = s.host.base;
    if s.ptr(base + MIXER)? != mixer {
        return None;
    }
    let slot = s.u32(station + 0x61c)? as usize;
    if slot >= 8 {
        return None;
    }
    let id = s.u16(base + DSP_TABLE + 2 * slot)? as usize;
    if id >= s.u32(mixer + 0x14)? as usize {
        return None;
    }
    let group = s.ptr(mixer + 0x18)?.checked_add(id * 0x820)?;
    if s.u32(group + 0x7d4)? as usize != id
        || s.u32(group + 0x7d0)? != 6
        || (s.u32(group + 0x7e4)? as i32) < 0
        || s.u32(group + 0x7dc)? != 0
        || s.u8(group + 0x802)? != 0
    {
        return None;
    }
    let pool = s.ptr(s.ptr(base + POOL)? + 0x28)?;
    let left = s.u16(group + 0x628)?;
    let right = s.u16(group + 0x62a)?;
    let addr = pool.checked_add(left as usize * STRIDE)?;
    if right == u16::MAX
        || left.checked_add(1)? != right
        || s.ptr(group + 0x670)? != addr
        || s.ptr(group + 0x678)? != addr.checked_add(STRIDE)?
        || s.u32(station + 0x61c)? as usize != slot
    {
        return None;
    }
    // Same per-frame input count as a title voice send at 0x4dcc9b1.
    // The title clears it after mixing. Its idle detector otherwise skips DSP.
    let bytes = unsafe { std::slice::from_raw_parts(planes.as_ptr().cast::<u8>(), 2 * STRIDE) };
    s.write(addr, bytes)?;
    s.write(group + 0x7dc, &1u32.to_le_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{put, registry_services};

    #[test]
    fn phone_is_unclipped_and_bit_exact_at_full_volume() {
        let input: Vec<_> = (i16::MIN..=i16::MAX).collect();
        let mut output = vec![0.; input.len()];
        let bytes: Vec<_> = input.iter().flat_map(|x| x.to_ne_bytes()).collect();
        phone_pcm(&bytes, &mut output, 1., 1.);
        for (src, out) in input.iter().zip(output) {
            assert!((-1.0..1.0).contains(&out));
            assert_eq!(out * 32768., f32::from(*src));
        }
    }
    #[test]
    fn phone_level_is_bounded_and_ramps_in_stereo() {
        assert_eq!(phone_volume(1), 100);
        for _ in 0..11 {
            phone_volume(-1);
        }
        assert_eq!(phone_volume(0), 0);
        for _ in 0..10 {
            phone_volume(1);
        }
        assert_eq!(phone_volume(0), 100);
        let mut out = [0.; 8];
        phone_pcm(
            [16384i16; 8].map(i16::to_ne_bytes).as_flattened(),
            &mut out,
            1.,
            0.,
        );
        assert_eq!(out, [0.375, 0.375, 0.25, 0.25, 0.125, 0.125, 0., 0.]);
    }

    #[test]
    fn station_input_adds_two_db_without_clipping_full_scale_samples() {
        let q = Feed::new();
        let mut out = [[0.; FRAMES]; 2];
        let signal = [0xff, 0x7f, 0x00, 0x80].repeat(FRAMES);
        q.push(&signal, 0);
        q.push(&signal, 0);
        assert!(q.pull(&mut out));
        for (channel, sample) in out.iter().zip([i16::MAX, i16::MIN]) {
            let input = f64::from(sample) / 32768.0;
            for &value in channel {
                let db = 20.0 * (f64::from(value) / input).log10();
                assert!((db - 2.0).abs() < 0.00001);
            }
        }
    }

    #[test]
    fn stereo_keeps_order_across_callbacks_and_flushes_on_pause() {
        let q = Feed::new();
        let mut out = [[0.; FRAMES]; 2];
        let signal = [0x00, 0x40, 0x00, 0x80].repeat(FRAMES);
        assert_eq!(q.push(&signal, q.epoch.load(Acquire)), FRAMES);
        assert!(!q.pull(&mut out));
        q.push(&[0; FRAMES * 4], q.epoch.load(Acquire));
        assert!(q.pull(&mut out));
        assert_eq!(out, [[0.5 * INPUT_GAIN; FRAMES], [-INPUT_GAIN; FRAMES]]);
        q.clear();
        assert!(!q.pull(&mut out));
        q.push(&[0; FRAMES * 4], q.epoch.load(Acquire));
        q.push(&signal, q.epoch.load(Acquire));
        assert!(q.pull(&mut out));
        assert_eq!(out, [[0.; FRAMES]; 2]);
        assert!(q.pull(&mut out));
        assert_eq!(out, [[0.5 * INPUT_GAIN; FRAMES], [-INPUT_GAIN; FRAMES]]);
        assert!(!q.pull(&mut out));
    }
    #[test]
    fn changing_station_power_or_pause_discards_queued_and_inflight_audio() {
        let on = VALID | SELECTED | POWERED;
        let signal = [123i16; 2 * FRAMES];
        let capture = || unsafe { write(std::ptr::null_mut(), signal.as_ptr(), signal.len()) };
        let mut out = [[0.; FRAMES]; 2];
        for flags in [on & !SELECTED, on & !POWERED, on | PAUSED, 0] {
            select(1, on);
            let epoch = PCM.epoch.load(Acquire);
            assert_eq!(capture(), signal.len());
            select(1, on);
            assert_eq!(capture(), signal.len());
            assert!(PCM.pull(&mut out));
            select(1, flags);
            assert_eq!(capture(), 0);
            assert!(!PCM.pull(&mut out));
            select(1, on);
            PCM.push(&[0xff; FRAMES * 4], epoch);
            capture();
            assert!(!PCM.pull(&mut out));
            capture();
            assert!(PCM.pull(&mut out));
            assert_eq!(out[0][0], 123. * PCM_SCALE);
            select(2, on);
            assert!(!PCM.pull(&mut out));
            select(0, 0);
        }
    }
    #[test]
    fn after_a_stall_the_consumer_rejoins_the_live_feed() {
        let q = Feed::new();
        let mut out = [[0.; FRAMES]; 2];
        for i in 0..100u8 {
            assert_eq!(q.push(&[0, i, 0, 0].repeat(FRAMES), 0), FRAMES);
        }
        assert!(q.pull(&mut out));
        assert_eq!(out[0][0], 97. / 128. * INPUT_GAIN);
        assert_eq!(out[1][0], 0.);
    }
    #[test]
    fn only_a_current_empty_native_radio_input_can_receive_stereo() {
        let s = registry_services();
        let base = s.host.base;
        let mixer = 0x10000usize;
        let station = 0x20000usize;
        let group = 0x30000usize;
        let pool = 0x40000usize;
        let samples = 0x50000usize;
        let planes = [[0.25; FRAMES], [-0.5; FRAMES]];
        let send = || submit(&s, mixer, station, &planes);
        put(base + MIXER, &mixer.to_le_bytes());
        put(mixer + 0x14, &100u32.to_le_bytes());
        put(mixer + 0x18, &(group - 10 * 0x820).to_le_bytes());
        put(base + DSP_TABLE + 6, &10u16.to_le_bytes());
        put(station + 0x61c, &3u32.to_le_bytes());
        put(group + 0x7d0, &6u32.to_le_bytes());
        put(group + 0x7d4, &10u32.to_le_bytes());
        put(group + 0x7dc, &0u32.to_le_bytes());
        put(group + 0x7e4, &1u32.to_le_bytes());
        put(group + 0x802, &[0]);
        put(base + POOL, &pool.to_le_bytes());
        put(pool + 0x28, &samples.to_le_bytes());
        put(group + 0x628, &0x00010000u32.to_le_bytes());
        put(group + 0x670, &samples.to_le_bytes());
        put(group + 0x678, &(samples + STRIDE).to_le_bytes());
        assert_eq!(send(), Some(()));
        assert_eq!(s.u32(samples), Some(0.25f32.to_bits()));
        assert_eq!(s.u32(samples + STRIDE), Some((-0.5f32).to_bits()));
        assert_eq!(s.u32(samples + 2 * STRIDE), None);
        assert_eq!(s.u32(group + 0x7dc), Some(1));
        assert_eq!(send(), None);
        put(group + 0x7dc, &0u32.to_le_bytes());
        put(samples, &0u32.to_le_bytes());
        for slot in [4, 8, u32::MAX] {
            put(station + 0x61c, &slot.to_le_bytes());
            assert_eq!(send(), None);
        }
        put(station + 0x61c, &3u32.to_le_bytes());
        put(group + 0x678, &samples.to_le_bytes());
        assert_eq!(send(), None);
        assert_eq!(s.u32(samples), Some(0));
        assert_eq!(s.u32(group + 0x7dc), Some(0));
    }
}
