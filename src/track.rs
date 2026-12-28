// SPDX-License-Identifier: GPL-3.0-or-later
//! Supply the same two localization keys that the vehicle wheel requests
//! from a built-in station. The script owns visibility, OFF and refresh.
use crate::{
    SERVICES,
    station_label::{PLAIN_TEXT, Text},
    title::{HOOK_GATE, STATION_KEY},
};
use ::native::native_watch::{NativeWatchApi, NativeWatchDesc};
use std::{
    collections::BTreeMap,
    sync::{LazyLock, Mutex, atomic::Ordering},
};

const GET_STATION: u64 = 0x3834_62bd_52ad_0e50;
const SONG: u64 = 0x2698_153d_bc2b_0b9a;
const ARTIST: u64 = 0x4561_e0ba_4d1c_e9ca;
// Two private keys per field. A changed value must invalidate the script's
// cached text key, while a repeated MPRIS update must leave it untouched.
const KEYS: [[u32; 2]; 2] = [
    [u32::from_le_bytes(*b"DZS0"), u32::from_le_bytes(*b"DZS1")],
    [u32::from_le_bytes(*b"DZA0"), u32::from_le_bytes(*b"DZA1")],
];
#[derive(Default)]
struct Field {
    current: usize,
    labels: [usize; 2],
}
#[derive(Default)]
struct Track {
    fields: [Field; 2],
    // The title's getter at 0x3756770 borrows the UTF-8 pointer. There is
    // no release callback. Keep one stable object and string per distinct
    // value for this session, even if a renderer still holds an older one.
    strings: BTreeMap<Box<[u8]>, Box<Text>>,
}
static TRACK: LazyLock<Mutex<Track>> = LazyLock::new(Default::default);
impl Track {
    // Rotate only at the script's actual read. Multiple player updates
    // between reads cannot accidentally reuse the last displayed key.
    fn key(&mut self, index: usize, raw: &[u8], vtable: usize) -> u32 {
        let field = &mut self.fields[index];
        let bytes = std::ffi::CStr::from_bytes_until_nul(raw)
            .unwrap_or_default()
            .to_bytes_with_nul();
        let address = if bytes.len() == 1 {
            0
        } else if let Some(text) = self.strings.get(bytes) {
            std::ptr::from_ref(text.as_ref()) as usize
        } else {
            let value: Box<[u8]> = bytes.into();
            let text = Box::new(Text {
                vtable,
                text: value.as_ptr() as usize,
            });
            let address = std::ptr::from_ref(text.as_ref()) as usize;
            self.strings.insert(value, text);
            address
        };
        if field.labels[field.current] != address {
            field.current ^= 1;
            field.labels[field.current] = address;
        }
        if address == 0 {
            0
        } else {
            KEYS[index][field.current]
        }
    }
}
pub fn localized(key: u32) -> u64 {
    for (field, keys) in KEYS.iter().enumerate() {
        if let Some(index) = keys.iter().position(|&k| k == key) {
            return TRACK.lock().unwrap_or_else(|e| e.into_inner()).fields[field].labels[index]
                as u64;
        }
    }
    0
}
// The native arguments are the two cells of the entity handle. Ask the
// title about that exact receiver, even while the player is retuning.
unsafe extern "C" fn query(
    field: usize,
    _: u64,
    args: *const u64,
    argc: u32,
    result: *mut u64,
) -> bool {
    if HOOK_GATE.load(Ordering::Acquire) == 0 || argc != 2 || args.is_null() || result.is_null() {
        return false;
    }
    let Some(s) = SERVICES.get() else {
        return false;
    };
    // SAFETY: the watch lends the VM's argument and return cells for this call.
    let args = unsafe { std::slice::from_raw_parts(args, 2) };
    if !s
        .native(GET_STATION, args)
        .is_some_and(|v| v[0] as u32 == STATION_KEY)
    {
        return false;
    }
    let raw = crate::metadata::track_text(field);
    let key =
        TRACK
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .key(field, &raw, s.host.base + PLAIN_TEXT);
    unsafe { *result = key as u64 };
    true
}

pub struct Watches {
    api: NativeWatchApi,
    handles: [u64; 2],
}
impl Watches {
    pub fn install(api: NativeWatchApi) -> Option<Self> {
        let mut watches = Self {
            api,
            handles: [0; 2],
        };
        for (user, hash) in [SONG, ARTIST].into_iter().enumerate() {
            let desc = NativeWatchDesc {
                size: NativeWatchDesc::SIZE_V1_6,
                hash,
                pre: Some(query),
                post: None,
                user,
            };
            // SAFETY: the host copies the descriptor and owns the watch until removal.
            let handle = unsafe { (api.watch)(api.ctx, &desc) };
            if handle == 0 {
                return None;
            }
            watches.handles[user] = handle;
        }
        Some(watches)
    }
}
impl Drop for Watches {
    fn drop(&mut self) {
        for &handle in &self.handles {
            if handle != 0 {
                unsafe { (self.api.unwatch)(self.api.ctx, handle) };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_changed_field_rotates_its_localization_key() {
        let mut track = Track::default();
        assert_eq!(track.key(0, b"\0", 1), 0);
        let title = track.key(0, "Été\0".as_bytes(), 1);
        let artist = track.key(1, b"One\0", 1);
        assert_ne!(title, artist);
        assert_eq!(track.key(0, "Été\0".as_bytes(), 1), title);
        let old = track.fields[0].labels[track.fields[0].current];
        assert_ne!(track.key(0, b"Two\0", 1), title);
        assert_eq!(track.key(1, b"One\0", 1), artist);
        assert_eq!(track.key(0, "Été\0".as_bytes(), 1), title);
        assert_eq!(track.strings.len(), 3);
        assert_eq!(track.fields[0].labels[track.fields[0].current], old);
        assert_eq!(track.key(1, b"\0", 1), 0);
        assert_eq!(localized(STATION_KEY), 0);
        assert_eq!(localized(0x2ba428de), 0);
    }
    #[test]
    fn failed_second_watch_releases_the_first() {
        use std::sync::atomic::AtomicBool;
        static REMOVED: AtomicBool = AtomicBool::new(false);
        unsafe extern "C" fn watch(_: usize, desc: *const NativeWatchDesc) -> u64 {
            u64::from(unsafe { (*desc).hash } == SONG)
        }
        unsafe extern "C" fn unwatch(_: usize, handle: u64) -> bool {
            REMOVED.store(handle == 1, Ordering::Relaxed);
            true
        }
        assert!(
            Watches::install(NativeWatchApi {
                ctx: 0,
                watch,
                unwatch
            })
            .is_none()
        );
        assert!(REMOVED.load(Ordering::Relaxed));
    }
}
