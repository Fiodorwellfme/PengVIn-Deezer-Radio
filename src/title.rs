// SPDX-License-Identifier: GPL-3.0-or-later
// Title 1.0.2.1 contracts ported from RadioTrial.cpp, VehiclePosition.h and PauseSignal.h.
use crate::{Services, backend::*};
use pengvin_mod::Install;
use std::sync::atomic::{AtomicU64, Ordering};
pub static HOOK_GATE: AtomicU64 = AtomicU64::new(0);
pub const WKTT_KEY: u32 = 0x8aa15692;
pub const STATION_KEY: u32 = 0x525a4544; // "DEZR": private label and station identity
/// Stations in the title's registry before any are added, and how many of them start unlocked.
/// Scanning a Waink QR code unlocks one of the hidden stations, so a save can have more than 22
/// unlocked, and other radio mods may already have added stations.
const STOCK_COUNT: usize = 141;
const STOCK_UNLOCKED: usize = 22;
/// manager+0x40..manager+0x840 holds at most 256 station pointers.
pub(crate) const TABLE_CAPACITY: usize = 256;
const MANAGER: usize = 0xab5cdf8;
const NAMES: [&str; 12] = [
    "AUDIO::GET_NUM_UNLOCKED_RADIO_STATIONS",
    "AUDIO::GET_PLAYER_RADIO_STATION_INDEX",
    "AUDIO::GET_RADIO_STATION_NAME",
    "AUDIO::IS_RADIO_RETUNING",
    "PLAYER::PLAYER_PED_ID",
    "PED::IS_PED_SITTING_IN_ANY_VEHICLE",
    "PED::GET_VEHICLE_PED_IS_USING",
    "ENTITY::DOES_ENTITY_EXIST",
    "ENTITY::GET_ENTITY_COORDS",
    "AUDIO::DOES_PLAYER_VEH_HAVE_RADIO",
    "PED::IS_PED_ON_FOOT",
    "AUDIO::_IS_ANY_SPEECH_OR_CONVERSATION_PLAYING",
];
pub struct Title {
    natives: [u64; 12],
    cinematic: u64,
    /// VEHICLE::GET_IS_VEHICLE_ENGINE_RUNNING, or 0: then leaving a car always stops the station.
    engine: u64,
    exit: crate::exit::Exit,
    vehicle: crate::receiver::Vehicle,
    pub station: usize,
    original: Vec<u8>,
    published: Vec<u8>,
    pub manager: usize,
    /// Registry counts right after our station was added.
    total: u32,
    unlocked: u32,
    /// When the station is refused: what the registry held, for the log.
    pub report: Option<String>,
    /// Whether the log has said a later unlock left our station out of the wheel.
    hidden_logged: bool,
}
impl Services {
    pub fn bytes(&self, address: usize, out: &mut [u8]) -> Option<()> {
        self.host.read(address, out).then_some(())
    }
    pub fn u8(&self, a: usize) -> Option<u8> {
        let mut b = [0; 1];
        self.bytes(a, &mut b)?;
        Some(b[0])
    }
    pub fn u16(&self, a: usize) -> Option<u16> {
        let mut b = [0; 2];
        self.bytes(a, &mut b)?;
        Some(u16::from_le_bytes(b))
    }
    pub fn u32(&self, a: usize) -> Option<u32> {
        let mut b = [0; 4];
        self.bytes(a, &mut b)?;
        Some(u32::from_le_bytes(b))
    }
    pub fn u64(&self, a: usize) -> Option<u64> {
        let mut b = [0; 8];
        self.bytes(a, &mut b)?;
        Some(u64::from_le_bytes(b))
    }
    pub fn ptr(&self, a: usize) -> Option<usize> {
        self.u64(a).map(|v| v as usize).filter(|v| *v != 0)
    }
    pub fn matches(&self, rva: usize, expected: &[u8]) -> bool {
        if rva
            .checked_add(expected.len())
            .is_none_or(|end| end > self.host.image_size as usize)
        {
            return false;
        }
        let mut actual = vec![0; expected.len()];
        self.host.read(self.host.base + rva, &mut actual) && actual == expected
    }
    pub fn call(&self, rva: usize, args: &[u64]) -> Option<u64> {
        let mut result = 0;
        let mut signal = 0;
        unsafe {
            (self.memory.call_win64)(
                self.host.base + rva,
                args.as_ptr(),
                args.len(),
                &mut result,
                &mut signal,
            )
        }
        .then_some(result)
    }
    pub fn write(&self, address: usize, bytes: &[u8]) -> Option<()> {
        unsafe { (self.memory.write)(address, bytes.as_ptr(), bytes.len()) }.then_some(())
    }
    pub fn native(&self, hash: u64, args: &[u64]) -> Option<[u64; 4]> {
        let mut result = [0; 4];
        unsafe { (self.invoke)(hash, args.as_ptr(), args.len(), result.as_mut_ptr()) }
            .then_some(result)
    }
    fn lock(&self) -> Option<RadioLock<'_>> {
        self.call(0x4b40, &[(self.host.base + 0xaad44e0) as u64])?;
        Some(RadioLock(self))
    }
    // Stock radio calls 0x53a58c0 with category 1 (0x317c8e and 0x50e59b8).
    // Its settings callback at 0x57f9a20 publishes the 0..10 radio and master
    // sliders here. Mirror the native category * 0.01 * master calculation;
    // these cached values already reflect applied game settings.
    pub fn radio_volume(&self) -> Option<f32> {
        let radio = self.u32(self.host.base + 0x9f15e98)?;
        let master = self.u32(self.host.base + 0x9f15eac)?;
        if radio > 10 || master > 10 {
            return None;
        }
        Some((radio as f32 * 0.01) * master as f32)
    }
    /// Vehicle radio loudness mapped to the radio-volume wheel's dB convention.
    /// An unset 0 is neutral (Medium); Low is -5 dB and Loud is +2.5 dB.
    pub fn vehicle_radio_gain(&self, vehicle: [u64; 2]) -> Option<f32> {
        let value = f32::from_bits(self.native(0x93d7_d93c_9651_8e53, &vehicle)?[0] as u32);
        Self::receiver_gain(value)
    }

    pub(crate) fn receiver_gain(value: f32) -> Option<f32> {
        if !value.is_finite() || !(0.0..=1.0).contains(&value) {
            return None;
        }
        if value == 0.0 {
            return Some(1.0);
        }
        let db = 10.0 * (value.clamp(0.25, 1.0) - 0.75);
        Some(10.0f32.powf(db / 20.0))
    }
    // Guarded reads only: also used by the pause monitor when script ticks stop.
    pub fn paused(&self) -> Option<bool> {
        let manager = self.ptr(self.host.base + 0x999abd8)?;
        let table = self.ptr(manager + 0x20)?;
        let count = self.u16(manager + 0x28)? as usize;
        if count == 0 || count > 1024 {
            return None;
        }
        let mut paused = false;
        for key in [0x8646b488, 0x01c46ad2] {
            let (mut first, mut end) = (0, count);
            while first < end {
                let mid = first + (end - first) / 2;
                if self.u32(table + mid * 16)? < key {
                    first = mid + 1
                } else {
                    end = mid
                }
            }
            if first == count || self.u32(table + first * 16)? != key {
                continue;
            }
            let app = self.ptr(table + first * 16 + 8)?;
            let vtable = self.ptr(app)?;
            if self.ptr(vtable + 0x28)? != self.host.base + 0x4df8430 {
                return None;
            }
            paused |= self.u8(app + 0x3a)? >= 2;
        }
        if self.ptr(manager + 0x20)? != table || self.u16(manager + 0x28)? as usize != count {
            return None;
        }
        Some(paused)
    }
}
struct RadioLock<'a>(&'a Services);
impl Drop for RadioLock<'_> {
    fn drop(&mut self) {
        if self
            .0
            .call(0x4d9dab0, &[(self.0.host.base + 0xaad44e0) as u64])
            .is_none()
        {
            self.0.host.log("Deezer Radio: title lock release failed");
        }
    }
}
// Every private function and field contract is checked before staging changes.
pub const SIGNATURES: &[(usize, &[u8])] = &[
    // Native radio category, applied slider storage and scaling.
    (
        0x53a58c0,
        &[
            0x89, 0xc8, 0x48, 0x8d, 0x15, 0xcb, 0x05, 0xb7, 0x04, 0x8b, 0x04, 0x82, 0xc4, 0xe1,
            0xfa, 0x2a, 0xc0, 0xc5, 0xfa, 0x59, 0x05, 0x07, 0x61, 0xdb, 0x00, 0x8b, 0x05, 0xcd,
            0x05, 0xb7, 0x04, 0xc4, 0xe1, 0xf2, 0x2a, 0xc8, 0xc5, 0xfa, 0x59, 0xc1, 0xc3,
        ],
    ),
    (0x615b9e0, &[0x0b, 0xd7, 0x23, 0x3c]),
    (
        0x57f9a25,
        &[
            0x8b, 0x42, 0x34, 0x48, 0x89, 0xd6, 0x89, 0x05, 0x63, 0xc4, 0x71, 0x04, 0xc4, 0xe3,
            0x79, 0x04, 0x42, 0x38, 0x27, 0xc5, 0xf8, 0x11, 0x05, 0x58, 0xc4, 0x71, 0x04, 0x8b,
            0x42, 0x30, 0x89, 0x05, 0x63, 0xc4, 0x71, 0x04,
        ],
    ),
    (
        0x317c8e,
        &[0xb9, 0x01, 0x00, 0x00, 0x00, 0xe8, 0x28, 0xdc, 0x08, 0x05],
    ),
    (
        0x4c08390,
        &[
            0x48, 0x8b, 0x05, 0x61, 0x4a, 0xf5, 0x05, 0x8b, 0x80, 0x64, 0x09, 0, 0, 0xc3,
        ],
    ),
    (
        0x5335960,
        &[
            0x39, 0x91, 0x40, 0x08, 0, 0, 0x76, 0x08, 0x89, 0xd0, 0x48, 0x8b, 0x44, 0xc1, 0x40,
            0xc3, 0x31, 0xc0, 0xc3,
        ],
    ),
    (
        0x4f97130,
        &[0xba, 0x10, 0, 0, 0, 0xe9, 0x36, 0x50, 0xe0, 0xff],
    ),
    (
        0x1984410,
        &[
            0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x38, 0xc5, 0xf8, 0x29, 0x74, 0x24,
            0x20, 0x48, 0x89, 0xd7, 0x48, 0x89, 0xce, 0xe8,
        ],
    ),
    (
        0x242ecb0,
        &[
            0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xec, 0x80, 0,
            0, 0, 0xc5, 0xf9, 0x7f, 0x7c, 0x24, 0x70, 0xc5,
        ],
    ),
    (
        0x19843c9,
        &[
            0x48, 0x63, 0x87, 0x40, 0x08, 0, 0, 0x8d, 0x48, 0x01, 0x89, 0x8f, 0x40, 0x08, 0, 0,
            0x4c, 0x89, 0x64, 0xc7, 0x40,
        ],
    ),
    (
        0x4b40,
        &[
            0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x28, 0x8b, 0x69,
            0x1c, 0x48,
        ],
    ),
    (
        0x4d9dab0,
        &[
            0x48, 0x8b, 0x01, 0xff, 0x49, 0x10, 0x75, 0x2a, 0x49, 0xb8, 0, 0, 0, 0, 0xff, 0xff,
        ],
    ),
    (
        0x350170,
        &[0x56, 0x48, 0x83, 0xec, 0x20, 0xe8, 0x56, 0x71, 0x0e, 0x00],
    ),
    (
        0x1be5130,
        &[
            0x0f, 0xb6, 0x41, 0x30, 0x49, 0x89, 0xc8, 0x83, 0xf8, 0x02, 0x75, 0x08,
        ],
    ),
    (0x4c083d2, &[0x8a, 0x80, 0xd7, 0x03, 0, 0]),
    (
        0x4c087fe,
        &[0x48, 0x8b, 0x80, 0xc0, 0x01, 0, 0, 0x48, 0x85, 0xc0],
    ),
    (
        0x55580,
        &[0xe8, 0x6b, 0xe0, 0x0c, 0x05, 0x84, 0xc0, 0x74, 0x38],
    ),
    (
        0x51235f0,
        &[
            0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x48, 0x85, 0xc9, 0x74, 0x3f,
        ],
    ),
    (
        0x5123651,
        &[
            0x8b, 0x80, 0x00, 0x02, 0x00, 0x00, 0x85, 0xc0, 0x0f, 0x45, 0xf8,
        ],
    ),
    (
        0x520bd90,
        &[
            0xc5, 0xf9, 0x6f, 0x15, 0xd8, 0x11, 0xe2, 0x04, 0xc5, 0xfc, 0x10, 0x05, 0xb0, 0x11,
            0xe2, 0x04, 0xc5, 0xfc, 0x10, 0x1d, 0x98, 0x11, 0xe2, 0x04,
        ],
    ),
    (
        0x6e640,
        &[0x56, 0x66, 0x85, 0xd2, 0x74, 0x57, 0x0f, 0xb7, 0xd2],
    ),
    (0x4ec8b50, &[0x48, 0x8b, 0x05, 0x81, 0x20, 0xad, 0x04, 0xc3]),
    (0x4df8430, &[0x48, 0x8d, 0x41, 0x18, 0xc3]),
    (
        0x119a790,
        &[
            0x0f, 0xb7, 0x50, 0x28, 0x48, 0x8b, 0x48, 0x20, 0x41, 0xb8, 0x88, 0xb4, 0x46, 0x86,
        ],
    ),
    (
        0x119a7b6,
        &[
            0x0f, 0xb7, 0x50, 0x28, 0x48, 0x8b, 0x48, 0x20, 0x41, 0xb8, 0xd2, 0x6a, 0xc4, 0x01,
        ],
    ),
    (
        0x12ac20,
        &[
            0x48, 0x8b, 0x05, 0xb1, 0xff, 0x86, 0x09, 0x0f, 0xb7, 0x50, 0x28, 0x41, 0xb8, 0x9c,
            0x0e, 0x79, 0x2c, 0x48, 0x8b, 0x48, 0x20, 0xe9, 0x76, 0xdb, 0xfb, 0xff,
        ],
    ),
    (
        0xe87b0,
        &[0x56, 0x66, 0x85, 0xd2, 0x74, 0x57, 0x0f, 0xb7, 0xd2],
    ),
    (0x5229600, &[0x80, 0xf9, 0x02, 0x0f, 0x94, 0xc0, 0xc3]),
];
/// The station table with `station` inserted at `slot`, the stations from there on moved up one.
fn insert_station(original: &[u8], slot: usize, total: usize, station: usize) -> Vec<u8> {
    let mut published = original.to_vec();
    published.copy_within(slot * 8..total * 8, (slot + 1) * 8);
    published[slot * 8..(slot + 1) * 8].copy_from_slice(&(station as u64).to_le_bytes());
    published
}
impl Title {
    pub fn validate(s: &Services) -> Option<Self> {
        if s.host.base == 0
            || s.host.timestamp != 1794606036
            || s.host.image_size != 0x0b06d000
            || SIGNATURES.iter().any(|(r, b)| !s.matches(*r, b))
            || !crate::metadata::validate(s)
            || !crate::station_label::validate(s)
        {
            return None;
        }
        let mut natives = [0; 12];
        for (slot, name) in natives.iter_mut().zip(NAMES) {
            *slot = unsafe { (s.resolve)(name.as_ptr(), name.len()) };
            if *slot == 0 || !s.natives.exists(*slot) {
                s.host.log(&format!("Deezer Radio: missing native {name}"));
                return None;
            }
        }
        let name = "CAMERA::IS_CINEMATIC_CAM_RENDERING";
        let cinematic = unsafe { (s.resolve)(name.as_ptr(), name.len()) };
        if cinematic == 0 || !s.natives.exists(cinematic) {
            return None;
        }
        if !s.natives.exists(0x93d7_d93c_9651_8e53) {
            s.host
                .log("Deezer Radio: missing vehicle radio loudness native");
            return None;
        }
        let name = "VEHICLE::GET_IS_VEHICLE_ENGINE_RUNNING";
        let mut engine = unsafe { (s.resolve)(name.as_ptr(), name.len()) };
        if engine != 0 && !s.natives.exists(engine) {
            engine = 0;
        }
        if engine == 0 {
            s.host.log(
                "Deezer Radio: VEHICLE::GET_IS_VEHICLE_ENGINE_RUNNING is unavailable; \
                        the station stops whenever you leave a car",
            );
        }
        Some(Self {
            natives,
            cinematic,
            engine,
            exit: crate::exit::Exit::default(),
            vehicle: crate::receiver::Vehicle::default(),
            station: 0,
            original: Vec::new(),
            published: Vec::new(),
            manager: 0,
            total: 0,
            unlocked: 0,
            report: None,
            hidden_logged: false,
        })
    }
    pub fn stage(&self, s: &Services, install: &mut Install) -> bool {
        crate::metadata::stage(s, install) && crate::station_label::stage(s, install)
    }
    fn n(&self, s: &Services, i: usize, args: &[u64]) -> Option<[u64; 4]> {
        s.native(self.natives[i], args)
    }
    pub fn register(&mut self, s: &Services) -> Result<bool, &'static str> {
        let Some(manager) = s.ptr(s.host.base + MANAGER) else {
            return Ok(false);
        };
        if self.station != 0 {
            // The title may unlock a hidden station after ours was added (a Waink QR code scanned
            // in this session, or a save applied late), and another radio mod may add its own.
            // Either can move our pointer; only its disappearance is an error.
            return if manager == self.manager && self.find(s, manager) {
                if !self.hidden_logged && self.hidden(s, manager) {
                    // Untested in game so far: say so plainly if a later unlock hides ours.
                    self.hidden_logged = true;
                    s.host.log(
                        "Deezer Radio: a station unlocked after ours (a Waink QR code?) left \
                         ours outside the unlocked stations, so the radio wheel may not show it. \
                         Restarting the game adds it again. The stations now:",
                    );
                    let total = s.u32(manager + 0x840).unwrap_or(0) as usize;
                    let unlocked = s.u32(manager + 0x964).unwrap_or(0) as usize;
                    for line in
                        station_report(s, manager, total.min(TABLE_CAPACITY), unlocked).lines()
                    {
                        s.host.log(&format!("Deezer Radio: {line}"));
                    }
                }
                Ok(true)
            } else {
                Err("radio registry changed")
            };
        }
        let total = s.u32(manager + 0x840).ok_or("unreadable station count")? as usize;
        let unlocked = s.u32(manager + 0x964).ok_or("unreadable unlocked count")? as usize;
        let added = 1;
        if total < STOCK_COUNT
            || unlocked < STOCK_UNLOCKED
            || unlocked > total
            || total + added > TABLE_CAPACITY
        {
            self.report = Some(station_report(s, manager, total, unlocked));
            return Err("unsupported registry counts");
        }
        // Wait until the title's own count agrees with its registry.
        if self.n(s, 0, &[]).map(|v| v[0]) != Some(unlocked as u64) {
            return Ok(false);
        }
        // Existing broadcast indices stay unchanged. Wait only for a hidden
        // receiver, whose index will shift, rather than requiring radio OFF.
        let index = self.n(s, 1, &[]).ok_or("radio index unavailable")?[0];
        if index >= unlocked as u64 && index != 255 {
            return Ok(false);
        }
        let _lock = s.lock().ok_or("radio lock unavailable")?;
        if s.ptr(s.host.base + MANAGER) != Some(manager)
            || s.u32(manager + 0x840) != Some(total as u32)
            || s.u32(manager + 0x964) != Some(unlocked as u32)
        {
            return Err("radio registry changed");
        }
        let bytes = (total + added) * 8;
        let mut descriptor = None;
        let mut original = vec![0; bytes];
        s.bytes(manager + 0x40, &mut original)
            .ok_or("unreadable station table")?;
        let mut order = 0u32;
        // The title keeps its unlocked stations sorted by order, so a hidden station unlocked with
        // a Waink QR code can sort ahead of WKTT (order 22000): WKTT is identified by its key, not
        // its place, and must be unlocked with at least the 20 stock stations before it.
        let mut wktt = Vec::new();
        for i in 0..total {
            let station = s.ptr(manager + 0x40 + i * 8).ok_or("unreadable station")?;
            let data = s.ptr(station + 0x360).ok_or("unreadable descriptor")?;
            let key = s.u32(data + 8).ok_or("unreadable station key")?;
            let flags = s.u32(data + 1).ok_or("unreadable flags")?;
            // Each refusal names its cause, so a player's log says what to do about it, and leaves
            // a report of every station for anything the message alone can't explain.
            let wktt_wrong =
                key == WKTT_KEY && (i < 20 || i >= unlocked || s.u32(data + 12) != Some(22000));
            if key == WKTT_KEY {
                wktt.push(i);
            }
            if key == STATION_KEY
                || s.u8(data) != Some(0x10)
                || wktt_wrong
                || (i < unlocked && flags & 0x3c != 0)
            {
                self.report = Some(station_report(s, manager, total, unlocked));
            }
            if key == STATION_KEY {
                return Err("Deezer Radio is already registered");
            }
            if s.u8(data) != Some(0x10) {
                return Err(
                    "unsupported registry identity: a station has an unknown descriptor type \
                            (another mod may have replaced a station, or this game version differs)",
                );
            }
            if wktt_wrong {
                return Err(
                    "unsupported registry identity: WKTT is not among the unlocked stations after the \
                            stock ones, ordered 22000 (another mod may have reordered stations, or this game \
                            version differs)",
                );
            }
            if i < unlocked && flags & 0x3c != 0 {
                return Err(
                    "unsupported registry identity: an unlocked station is marked locked \
                            (another mod may have changed the stations, or this game version differs)",
                );
            }
            if i < unlocked {
                order = order.max(s.u32(data + 12).ok_or("unreadable station order")?);
            }
            if key == 0xc774fde1 && flags & 0x3c == 0x10 && s.u32(data + 0x3c) == Some(0) {
                let mut d = Box::new([0; 80]);
                s.bytes(data, &mut *d).ok_or("unreadable template")?;
                d[1..5].copy_from_slice(&(flags & !0x3c).to_le_bytes());
                d[8..12].copy_from_slice(&STATION_KEY.to_le_bytes());
                descriptor = Some(d);
            }
        }
        if wktt.len() != 1 {
            self.report = Some(station_report(s, manager, total, unlocked));
            return Err(
                "unsupported registry identity: WKTT is missing or appears more than once \
                        (another mod may have changed the stations, or this game version differs)",
            );
        }
        let mut d = descriptor.ok_or("silent station template missing")?;
        // The station is the silent template ordered after every unlocked one.
        d[12..16].copy_from_slice(
            &order
                .checked_add(1000)
                .ok_or("station order overflow")?
                .to_le_bytes(),
        );
        let station = s
            .call(0x4f97130, &[0x660])
            .filter(|v| *v != 0)
            .ok_or("station allocation failed")? as usize;
        // The title constructor retains the descriptor even on a later fault. Pin it now.
        let d = Box::leak(d);
        s.call(0x1984410, &[station as u64, d.as_ptr() as u64])
            .ok_or("station construction fault")?;
        s.call(0x242ecb0, &[station as u64])
            .ok_or("station initialization fault")?;
        let mut current = vec![0; bytes];
        s.bytes(manager + 0x40, &mut current)
            .ok_or("unreadable station table")?;
        if current != original {
            return Err("station changed during construction");
        }
        // Our station goes right after the unlocked ones, whether those are the 22 stock
        // stations, unlocked hidden stations or other mods' stations.
        let published = insert_station(&original, unlocked, total, station);
        let (new_total, new_unlocked) = ((total + added) as u32, (unlocked + added) as u32);
        if s.write(manager + 0x40, &published).is_none()
            || s.write(manager + 0x840, &new_total.to_le_bytes()).is_none()
            || s.write(manager + 0x964, &new_unlocked.to_le_bytes())
                .is_none()
        {
            // Restore the full original table, including its unused tail slot.
            let _ = s.write(manager + 0x40, &original);
            let _ = s.write(manager + 0x840, &(total as u32).to_le_bytes());
            let _ = s.write(manager + 0x964, &(unlocked as u32).to_le_bytes());
            return Err("station publication failed; original registry restored");
        }
        self.published = published;
        self.station = station;
        self.original = original;
        self.manager = manager;
        self.total = new_total;
        self.unlocked = new_unlocked;
        // Other mods' stations are drawn as untextured wheel tiles too; ours follows theirs.
        crate::wheel::set_station_ordinal(total - STOCK_COUNT);
        HOOK_GATE.store(1, Ordering::Release);
        s.host.log(&format!(
            "Deezer Radio: radio station added after {unlocked} unlocked stations; all {total} existing stations retained"
        ));
        Ok(true)
    }
    /// Whether one of our stations sits past the unlocked ones, where the wheel doesn't list it.
    pub(crate) fn hidden(&self, s: &Services, manager: usize) -> bool {
        let (Some(total), Some(unlocked)) = (s.u32(manager + 0x840), s.u32(manager + 0x964)) else {
            return false;
        };
        let total = (total as usize).min(TABLE_CAPACITY);
        [self.station]
            .iter()
            .filter(|p| **p != 0)
            .any(|p| (unlocked as usize..total).any(|i| s.ptr(manager + 0x40 + i * 8) == Some(*p)))
    }
    /// Whether our station is still among the registry's stations.
    fn find(&self, s: &Services, manager: usize) -> bool {
        let Some(total) = s.u32(manager + 0x840).map(|n| n as usize) else {
            return false;
        };
        total <= TABLE_CAPACITY
            && s.u32(manager + 0x964).is_some_and(|n| n as usize <= total)
            && [self.station]
                .iter()
                .filter(|p| **p != 0)
                .all(|p| (0..total).any(|i| s.ptr(manager + 0x40 + i * 8) == Some(*p)))
    }
    pub fn restore(&self, s: &Services) {
        if self.station == 0 {
            return;
        }
        if let Some(_lock) = s.lock()
            && s.ptr(s.host.base + MANAGER) == Some(self.manager)
            && s.u32(self.manager + 0x840) == Some(self.total)
            && s.u32(self.manager + 0x964) == Some(self.unlocked)
        {
            // Only undo our own change: if the title or another mod has changed the registry
            // since, leave it as it is.
            let mut current = vec![0; self.published.len()];
            if s.bytes(self.manager + 0x40, &mut current).is_some() && current == self.published {
                let _ = s.write(self.manager + 0x40, &self.original);
                let added = 1;
                let _ = s.write(self.manager + 0x840, &(self.total - added).to_le_bytes());
                let _ = s.write(self.manager + 0x964, &(self.unlocked - added).to_le_bytes());
            }
        }
        // The title may retain station/descriptor references; title allocations remain title-owned.
    }
    /// The car you left: whether it is still there with its engine running and its radio on ours.
    fn left_signals(&self, s: &Services, vehicle: [u64; 2]) -> Option<crate::exit::Signals> {
        let mut signals = crate::exit::Signals {
            exists: self.n(s, 7, &vehicle)?[0] & 255 != 0,
            ..Default::default()
        };
        if !signals.exists {
            return Some(signals);
        }
        signals.engine = s.native(self.engine, &vehicle)?[0] & 255 != 0;
        let _lock = s.lock()?;
        let entity = s.call(0x350170, &[vehicle.as_ptr() as u64])?;
        let receiver = if entity != 0 {
            s.call(0x1be5130, &[entity])? as usize
        } else {
            0
        };
        if receiver != 0 {
            let tuned = s.ptr(receiver + 0x1c0);
            signals.ours = tuned == Some(self.station);
            signals.enabled = s.u8(receiver + 0x3d7) == Some(1);
        }
        Some(signals)
    }
    fn coords(&self, s: &Services, entity: [u64; 2]) -> Option<Vec3> {
        let v = self.n(s, 8, &[entity[0], entity[1], 1])?;
        // Native Vector is packed f32 x,y,z,padding in the 4-cell result buffer.
        Some(Vec3 {
            x: f32::from_bits(v[0] as u32),
            y: f32::from_bits((v[0] >> 32) as u32),
            z: f32::from_bits(v[1] as u32),
        })
    }
    pub fn sample(&mut self, s: &Services) -> Option<State> {
        let mut out = State::new();
        let paused = s.paused()?;
        out.radio_volume = s.radio_volume()?;
        out.flags =
            VALID | if paused { PAUSED } else { 0 } | if s.input.in_view() { FOCUSED } else { 0 };
        let p = self.n(s, 4, &[])?;
        let ped = [p[0], p[1]];
        if ped == [0; 2] {
            return None;
        }
        let seated = self.n(s, 5, &ped)?[0] & 255 != 0;
        let index = self.n(s, 1, &[])?[0] as u32;
        let key = if index < TABLE_CAPACITY as u32 {
            Some(self.n(s, 2, &[index as u64])?[0] as u32)
        } else {
            None
        };
        let selected = key == Some(STATION_KEY);
        let retuning = self.n(s, 3, &[])?[0] & 255 != 0;
        if selected {
            out.flags |= SELECTED;
        }
        let mut vehicle_ours = false;
        let mut vehicle_powered = false;
        let mut seated_vehicle = None;
        // Query only the current occupied vehicle. Retaining its handle on foot
        // kept its receiver audible after exit even when the tuner was idle.
        if seated {
            let v = self.n(s, 6, &[ped[0], ped[1], 0])?;
            let vehicle = [v[0], v[1]];
            if vehicle != [0; 2] && self.n(s, 7, &vehicle)?[0] & 255 != 0 {
                seated_vehicle = Some(vehicle);

                let _lock = s.lock()?;
                let entity = s.call(0x350170, &[vehicle.as_ptr() as u64])?;
                let receiver = if entity != 0 {
                    s.call(0x1be5130, &[entity])? as usize
                } else {
                    0
                };
                if receiver != 0 {
                    let tuned = s.ptr(receiver + 0x1c0);
                    vehicle_ours = tuned == Some(self.station);
                    let enabled = s.u8(receiver + 0x3d7);
                    if enabled == Some(0) {
                        out.flags |= crate::backend::RECEIVER_OFF;
                    }
                    vehicle_powered = vehicle_ours
                        && selected
                        && !retuning
                        && enabled == Some(1)
                        && s.call(0x51235f0, &[entity])? & 255 != 0;
                }
            }
        }
        self.vehicle
            .apply(&mut out, seated, vehicle_ours, vehicle_powered);
        // A car left with its engine running (double-tap exit) keeps playing our station, as the
        // title's own stations do: the car is the source, heard from outside.
        let mut car = None;
        if seated {
            self.exit.seated(seated_vehicle, vehicle_powered);
        } else if let Some(vehicle) = self.exit.candidate().filter(|_| self.engine != 0) {
            let signals = self.left_signals(s, vehicle);
            let on_foot = self.n(s, 10, &ped)?[0] & 255 != 0;
            let step = self.exit.left(signals, on_foot);
            if let Some(line) = step.log {
                s.host.log(&format!("Deezer Radio: {line}"));
            }
            if step.play {
                car = self.coords(s, vehicle);
                out.receiver_volume = s.vehicle_radio_gain(vehicle)?;
            }
        }
        if s.call(0x12ac20, &[])? & 255 != 0 {
            out.flags |= WHEEL
        }
        // A running car remains the source after exit; on foot its receiver is heard through
        // the exterior spatial path.
        if let Some(position) = car {
            out.listener = self.coords(s, ped)?;
            #[repr(C, align(16))]
            struct Camera([f32; 16]);
            let mut camera = Camera([0.; 16]);
            {
                let _lock = s.lock()?;
                s.call(0x520bd90, &[camera.0.as_mut_ptr() as u64])?;
            }
            out.camera = Vec3 {
                x: camera.0[12],
                y: camera.0[13],
                z: camera.0[14],
            };
            out.camera_right = Vec3 {
                x: camera.0[0],
                y: camera.0[1],
                z: camera.0[2],
            };

            out.flags = (out.flags | SELECTED | POWERED) & !INTERIOR;
            out.source = position;
        }
        if seated && vehicle_powered {
            out.receiver_volume = s.vehicle_radio_gain(seated_vehicle?)?;
        }
        if out.flags & POWERED != 0 {
            if self.n(s, 11, &[])?[0] & 255 != 0 {
                out.flags |= DIALOGUE;
            }
            if s.native(self.cinematic, &[])?[0] & 255 != 0 {
                out.flags |= CINEMATIC;
            }
        }
        Some(out)
    }
}

/// The registry as this mod sees it, one line per station, with what each check expects marked.
/// Logged when the station is refused, so a report from any game shows what differs.
pub(crate) fn station_report(
    s: &Services,
    manager: usize,
    total: usize,
    unlocked: usize,
) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Station registry at {manager:#x}: {total} stations, {unlocked} unlocked (this mod expects at least \
         {STOCK_COUNT} and {STOCK_UNLOCKED}; one WKTT {WKTT_KEY:#010x}, unlocked, 21st or later, ordered 22000; \
         this mod's identity {STATION_KEY:#010x} absent)."
    );
    let _ = writeln!(out, "  #    key         type  flags       order   problems");
    let (mut wktt, mut ours, mut bad) = (Vec::new(), Vec::new(), 0usize);
    for i in 0..total.min(TABLE_CAPACITY) {
        let Some(station) = s.ptr(manager + 0x40 + i * 8) else {
            let _ = writeln!(out, "  {i:<4} unreadable station pointer");
            bad += 1;
            continue;
        };
        let Some(data) = s.ptr(station + 0x360) else {
            let _ = writeln!(out, "  {i:<4} station {station:#x}: unreadable descriptor");
            bad += 1;
            continue;
        };
        let key = s.u32(data + 8);
        let kind = s.u8(data);
        let flags = s.u32(data + 1);
        let order = s.u32(data + 12);
        let mut problems = Vec::new();
        if kind != Some(0x10) {
            problems.push("type is not 0x10");
        }
        if key == Some(WKTT_KEY) {
            wktt.push(i);
            if i < 20 {
                problems.push("WKTT before the 21st");
            }
            if i >= unlocked {
                problems.push("WKTT locked");
            }
            if order != Some(22000) {
                problems.push("WKTT not ordered 22000");
            }
        }
        if key == Some(STATION_KEY) {
            ours.push(i);
            problems.push("this mod's identity");
        }
        if i < unlocked && flags.is_some_and(|f| f & 0x3c != 0) {
            problems.push("unlocked but marked locked");
        }
        if !problems.is_empty() {
            bad += 1;
        }
        let hex =
            |v: Option<u32>, width: usize| v.map_or("?".repeat(width), |v| format!("{v:0width$x}"));
        let _ = writeln!(
            out,
            "  {i:<4} 0x{}  0x{}  0x{}  {:<7} {}{}",
            hex(key, 8),
            kind.map_or("??".into(), |k| format!("{k:02x}")),
            hex(flags, 8),
            order.map_or("?".into(), |o| o.to_string()),
            if i < unlocked { "" } else { "(locked) " },
            problems.join(", ")
        );
    }
    if wktt.len() != 1 {
        bad += 1;
    }
    let _ = write!(
        out,
        "Summary: {bad} problem(s); WKTT at {wktt:?} (expected once); this mod's identity at {ours:?}."
    );
    out
}
