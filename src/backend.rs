// SPDX-License-Identifier: GPL-3.0-or-later
use std::ffi::{c_char, c_void};
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct State {
    pub size: u32,
    pub abi: u32,
    pub flags: u32,
    pub reserved: u32,
    pub timestamp_ns: u64,
}
pub const VALID: u32 = 1;
pub const SELECTED: u32 = 2;
pub const POWERED: u32 = 4;
pub const PAUSED: u32 = 8;
pub const INTERIOR: u32 = 16;
pub const FOCUSED: u32 = 512;
pub const WHEEL: u32 = 1024;
// The whole vehicle receiver, including neighbouring stations.
pub const RECEIVER_OFF: u32 = 2048;
pub const PHONE: u32 = 4096;
pub const PORTABLE: u32 = 8192;
pub const PLAYLIST: u32 = 16384;
// UI power follows the selected game receiver, not the player's transport status.
pub fn radio_on(flags: u32) -> bool {
    // Retuning briefly suspends audio even though the receiver stays on.
    flags & RECEIVER_OFF == 0 && flags & (INTERIOR | POWERED) != 0
}
impl State {
    pub fn new() -> Self {
        Self {
            size: size_of::<Self>() as u32,
            abi: 4,
            timestamp_ns: now(),
            ..Self::default()
        }
    }
}
#[repr(C)]
#[derive(Clone)]
pub struct Info {
    pub size: u32,
    pub abi: u32,
    pub title: [u8; 512],
    pub artist: [u8; 512],
    pub status: [u8; 256],
    pub captured: u64,
    pub rendered: u64,
    pub underruns: u64,
    pub overruns: u64,
    pub routed: u32,
    pub playing: u32,
    pub artwork_revision: u64,
    pub track_serial: u64,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub sampled_ns: u64,
}
impl Default for Info {
    fn default() -> Self {
        Self {
            size: size_of::<Self>() as u32,
            abi: 4,
            title: [0; 512],
            artist: [0; 512],
            status: [0; 256],
            captured: 0,
            rendered: 0,
            underruns: 0,
            overruns: 0,
            routed: 0,
            playing: 0,
            artwork_revision: 0,
            track_serial: 0,
            position_ms: 0,
            duration_ms: 0,
            sampled_ns: 0,
        }
    }
}
unsafe extern "C" {
    pub fn deezer_radio_create(
        data: *const c_char,
        output: *const crate::audio::Output,
        error: *mut c_char,
        size: u32,
    ) -> *mut c_void;
    pub fn deezer_radio_publish(runtime: *mut c_void, state: *const State) -> i32;
    pub fn deezer_radio_command(runtime: *mut c_void, command: u32, serial: u64) -> i32;
    pub fn deezer_radio_info(runtime: *mut c_void, info: *mut Info) -> i32;
    pub fn deezer_radio_artwork(
        runtime: *mut c_void,
        revision: u64,
        bytes: *mut u8,
        capacity: usize,
    ) -> usize;
    pub fn deezer_radio_destroy(runtime: *mut c_void);

    pub fn deezer_radio_now() -> u64;
    pub fn deezer_radio_set_fetch(fetch: Option<crate::download::FetchFn>);
}
pub fn now() -> u64 {
    unsafe { deezer_radio_now() }
}
