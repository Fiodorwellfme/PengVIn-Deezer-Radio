// SPDX-License-Identifier: GPL-3.0-or-later
//! The game binds the private station image from its display record.
use crate::{
    Services,
    backend::{Info, POWERED, SELECTED, WHEEL, deezer_radio_artwork, now},
};
use std::{
    cell::RefCell,
    ffi::c_void,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};
const SCREEN: u32 = 0x2c790e9c;
const TEXT: usize = 0x61a2c90;
const NAMES: [u32; 3] = [0xf73ec61a, 0x9809dd82, 0x9cd9cb41];
const LOGO: &[u8] = include_bytes!("../logo.png");
const SIZE: usize = 256 * 256 * 4;
struct Registry {
    context: usize,
    slots: usize,
    count: usize,
    fields: [Option<usize>; 3],
    power: Option<usize>,
}
thread_local! { static REGISTRY:RefCell<Option<Registry>>=const {RefCell::new(None)}; }
fn widget(s: &Services, r: &Registry, index: usize, class: usize, name: u32) -> Option<usize> {
    if index >= r.count {
        return None;
    }
    let w = s.ptr(r.slots + index * 8)?;
    (s.ptr(w)? == s.host.base + class
        && s.u32(w + 0x80)? == SCREEN
        && s.u32(w + 0x130)? == index as u32
        && s.u32(w + 0x134)? == name)
        .then_some(w)
}
// The action row, unlike the text and icon names, is unique to power.
// Revalidate all three widgets because the carousel recycles its slots.
pub const POWER_TEXT: u32 = 0x20ff0bc7;
fn power_row(s: &Services, r: &Registry, i: usize) -> Option<usize> {
    let row = widget(s, r, i.checked_sub(2)?, 0x631ad00, 0x7757a19b)?;
    let icon = widget(s, r, i - 1, 0x619d8f0, 0xd63ef57a)?;
    let text = widget(s, r, i, TEXT, POWER_TEXT)?;
    (s.ptr(icon + 0x70)? == row && s.ptr(text + 0x70)? == row).then_some(icon)
}
pub fn power(s: &Services, context: usize) -> Option<(usize, u32)> {
    REGISTRY.with(|cache| {
        let cache = cache.borrow();
        let r = cache.as_ref().filter(|r| r.context == context)?;
        let i = r.power?;
        let icon = power_row(s, r, i)?;
        Some((i, s.u32(icon + 0x204)?))
    })
}
pub fn fields(
    s: &Services,
    context: usize,
    slots: usize,
    count: usize,
) -> Option<[Option<usize>; 3]> {
    // Ignore other screens before scanning. The active radio registry grows as
    // the vehicle carousel is created (over 2,200 entries on this title build).
    if s.u32(s.ptr(slots)? + 0x80)? != SCREEN {
        return None;
    }
    REGISTRY.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(r) = cache.as_ref()
            && (r.context, r.slots, r.count) == (context, slots, count)
            && NAMES.iter().enumerate().all(|(i, n)| {
                r.fields[i].is_some_and(|index| widget(s, r, index, TEXT, *n).is_some())
            })
        {
            return Some(r.fields);
        }
        let mut r = Registry {
            context,
            slots,
            count,
            fields: [None; 3],
            power: None,
        };
        for i in 0..count {
            let Some(w) = s.ptr(slots + i * 8) else {
                continue;
            };
            if s.u32(w + 0x80) != Some(SCREEN) || s.u32(w + 0x130) != Some(i as u32) {
                continue;
            }
            let class = s.ptr(w)?;
            let name = s.u32(w + 0x134)?;
            if class == s.host.base + TEXT {
                if name == POWER_TEXT && power_row(s, &r, i).is_some() {
                    r.power = Some(i);
                }
                if let Some(f) = NAMES.iter().position(|n| *n == name)
                    && r.fields[f].replace(i).is_some()
                {
                    return None;
                }
            }
        }
        r.fields[0]?;
        let fields = r.fields;
        *cache = Some(r);
        Some(fields)
    })
}
fn visible(s: &Services, mut w: usize, root: usize) -> bool {
    // The native UI forwards +0x155 to its render object's visibility setter
    // (0x591980 / 0x5915b0). Layout and app activation alone do not imply
    // visibility: the radio carousel remains allocated behind the weapon menu.
    for _ in 0..64 {
        if s.u8(w + 0x155) != Some(1) {
            return false;
        }
        if w == root {
            return true;
        }
        let Some(parent) = s.ptr(w + 0x70) else {
            return false;
        };
        w = parent;
    }
    false
}
// The radio UI can remain allocated behind other menus. Only its live,
// visible station caption grants control, never a passing carousel tile.
static LAST_FOCUS: AtomicU64 = AtomicU64::new(0);
pub fn focus(s: &Services, context: usize, label: usize, ours: bool) {
    let at = if ours && visible(s, label, context + 0x18) {
        now()
    } else {
        0
    };
    LAST_FOCUS.store(at, Ordering::Release);
}
pub fn controls_active() -> bool {
    let at = LAST_FOCUS.load(Ordering::Acquire);
    at != 0 && now().saturating_sub(at) <= 200_000_000
}
pub(crate) fn decode(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let src = reader.decode().ok()?;
    Some(
        src.resize_exact(256, 256, image::imageops::FilterType::Triangle)
            .into_rgba8()
            .into_raw(),
    )
}

// Called only on the existing artwork worker, before its generation check.
#[unsafe(no_mangle)]
unsafe extern "C" fn deezer_decode_cover(
    data: *const u8,
    len: usize,
    out: *mut u8,
    n: usize,
) -> bool {
    if data.is_null() || out.is_null() || n != SIZE || len > 4 * 1024 * 1024 {
        return false;
    }
    std::panic::catch_unwind(|| {
        // SAFETY: Artwork::run owns both buffers exclusively for the call.
        let Some(pixels) = decode(unsafe { std::slice::from_raw_parts(data, len) }) else {
            return false;
        };
        unsafe { std::ptr::copy_nonoverlapping(pixels.as_ptr(), out, SIZE) };
        true
    })
    .unwrap_or(false)
}

#[derive(Default)]
struct Art {
    available: bool,
    revision: u64,
    logo: Vec<u8>,
    cover: Vec<u8>,
    powered: bool,
    dirty: bool,
}
impl Art {
    fn pixels(&self) -> &[u8] {
        if self.powered && !self.cover.is_empty() {
            &self.cover
        } else {
            &self.logo
        }
    }
    fn power(&mut self, powered: bool) {
        if self.powered != powered {
            self.powered = powered;
            self.dirty |= !self.cover.is_empty();
        }
    }
    fn replace(&mut self, pixels: Vec<u8>) {
        if pixels.len() == SIZE && pixels != self.cover {
            let use_logo = pixels == self.logo;
            self.dirty |= self.powered && !(use_logo && self.cover.is_empty());
            self.cover = if use_logo { Vec::new() } else { pixels };
        }
    }
}
static ART: Mutex<Art> = Mutex::new(Art {
    available: false,
    revision: 0,
    logo: Vec::new(),
    cover: Vec::new(),
    powered: false,
    dirty: false,
});

pub fn cached_cover(revision: u64) -> Option<std::sync::Arc<[u8]>> {
    let art = ART.lock().unwrap_or_else(|e| e.into_inner());
    (art.available && revision == art.revision && art.cover.len() == SIZE)
        .then(|| std::sync::Arc::from(art.cover.as_slice()))
}

pub fn prepare_logo() {
    if let Some(logo) = decode(LOGO) {
        let mut art = ART.lock().unwrap_or_else(|e| e.into_inner());
        art.logo = logo;
        art.dirty = true;
    }
}

// Only the script thread can allocate a native texture. Publish the immutable
// display record before exposing the station to the script's first enumeration.
pub fn prepare_image(s: &Services) -> bool {
    if crate::station_label::image_key().is_some() {
        return true;
    }
    let Some(host) = crate::native::host().and_then(|a| unsafe { native::Host::from_raw(a) })
    else {
        return false;
    };
    let mut art = ART.lock().unwrap_or_else(|e| e.into_inner());
    let Some(key) = host.create_native_texture(256, 256, art.pixels()) else {
        return false;
    };
    crate::station_label::register_image(key);
    art.dirty = false;
    s.host.log(&format!(
        "Deezer Radio: registered private station image {key:#x}"
    ));
    true
}
// The wheel style and caption change together. Sample that state even
// when Deezer is a neighbour, then submit pixels from the normal mod tick
// after layout, never while the preceding frame is still being built.
static WHEEL_POWER: AtomicBool = AtomicBool::new(false);
pub fn set_wheel_power(powered: bool) {
    WHEEL_POWER.store(powered, Ordering::Release);
}
pub fn publish(runtime: *mut c_void, info: Option<&Info>, flags: u32) {
    let open = flags & WHEEL != 0;

    let mut art = ART.lock().unwrap_or_else(|e| e.into_inner());
    // When the wheel is closed its track widget can still carry the previous
    // station's style. Preload the selected receiver's actual power state.
    art.power(if !open && flags & SELECTED != 0 {
        flags & POWERED != 0
    } else {
        WHEEL_POWER.load(Ordering::Acquire)
    });
    if let Some(i) = info
        && i.artwork_revision != art.revision
        && !runtime.is_null()
    {
        let revision = i.artwork_revision;
        let size = unsafe { deezer_radio_artwork(runtime, revision, std::ptr::null_mut(), 0) };
        art.available = false;
        if size == SIZE {
            let mut pixels = vec![0; SIZE];
            if unsafe { deezer_radio_artwork(runtime, revision, pixels.as_mut_ptr(), SIZE) } == SIZE
            {
                art.available = true;
                art.replace(pixels);
            }
        }
        art.revision = revision;
    }
    if !art.dirty || runtime.is_null() || art.pixels().len() != SIZE {
        return;
    }
    let Some(host) = crate::native::host().and_then(|a| unsafe { native::Host::from_raw(a) })
    else {
        return;
    };
    if let Some(key) = crate::station_label::image_key()
        && host.update_native_texture(key, art.pixels())
    {
        art.dirty = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{put, registry_services};
    #[test]
    fn only_different_pixels_require_an_upload() {
        let logo = decode(LOGO).unwrap();
        let mut a = Art {
            logo: logo.clone(),
            ..Art::default()
        };
        a.power(true);
        a.replace(logo.clone());
        a.replace(vec![]);
        assert!(!a.dirty);
        assert_eq!(a.pixels(), logo);
        let mut changed = logo.clone();
        changed[0] ^= 1;
        a.replace(changed.clone());
        assert!(a.dirty);
        a.dirty = false;
        a.replace(changed.clone());
        a.power(true);
        assert!(!a.dirty);
        a.power(false);
        assert!(a.dirty);
        assert_eq!(a.pixels(), logo);
        a.dirty = false;
        changed[1] ^= 1;
        a.replace(changed.clone());
        a.power(false);
        assert!(!a.dirty);
        assert_eq!(a.pixels(), logo);
        a.power(true);
        assert!(a.dirty);
        assert_eq!(a.pixels(), changed);
        assert!(decode(b"bad jpeg").is_none());
    }
    #[test]
    fn only_a_visible_deezer_caption_takes_input() {
        let s = registry_services();
        let context = 0xa00000000;
        let label = context + 0x2000;
        let root = context + 0x18;
        put(label + 0x70, &(root as u64).to_le_bytes());
        put(label + 0x155, &[1]);
        put(root + 0x155, &[1]);
        focus(&s, context, label, true);
        assert!(controls_active());
        focus(&s, context, label, false);
        assert!(!controls_active());
        put(root + 0x155, &[0]);
        focus(&s, context, label, true);
        assert!(!controls_active());
    }
}
