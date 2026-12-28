// SPDX-License-Identifier: GPL-3.0-or-later
// The title renders the station sprite. Geometry is only used to identify
// the correct radio cell and to synchronise the caption and input focus.
use crate::{
    Services,
    backend::{Info, WHEEL, deezer_radio_artwork, now},
};
use std::{
    cell::RefCell,
    ffi::c_void,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
};
const SCREEN: u32 = 0x2c790e9c;
const TEXT: usize = 0x61a2c90;
const IMAGE: usize = 0x619dba0;
const LIST: usize = 0x631b060;
const NAMES: [u32; 3] = [0xf73ec61a, 0x9809dd82, 0x9cd9cb41];
const LOGO: &[u8] = include_bytes!("../logo.png");
// This pinned build has no mod texture allocator. Borrow an unloaded 256²
// UI stream, never a station's own texture. Check the directory before use.
const COVER: u64 = 0x016c_f4d3_ba5f_708d;
const SIZE: usize = 256 * 256 * 4;
/// How many stations other mods added before ours: their wheel tiles are untextured like ours.
static STATION_ORDINAL: AtomicUsize = AtomicUsize::new(0);
pub fn set_station_ordinal(ordinal: usize) {
    STATION_ORDINAL.store(ordinal, Ordering::Release);
}
#[derive(Clone, Copy, Default)]
struct Rect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}
impl Rect {
    fn read(s: &Services, widget: usize) -> Option<Self> {
        let mut bytes = [0; 16];
        s.bytes(widget + 0x118, &mut bytes)?;
        let f: [f32; 4] = std::array::from_fn(|i| {
            f32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap())
        });
        f.iter()
            .all(|v| v.is_finite() && v.abs() < 100000.)
            .then_some(Self {
                x: f[2],
                y: f[3],
                w: f[0],
                h: f[1],
            })
    }
    fn normalized(self, root: Self) -> Option<Self> {
        (root.w > 0. && root.h > 0. && self.w > 0. && self.h > 0.).then_some(Self {
            x: self.x / root.w,
            y: self.y / root.h,
            w: self.w / root.w,
            h: self.h / root.h,
        })
    }
}
struct Registry {
    context: usize,
    slots: usize,
    count: usize,
    fields: [Option<usize>; 3],
    power: Option<usize>,
    list: usize,
    images: Vec<usize>,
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
            list: 0,
            images: Vec::new(),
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
            } else if class == s.host.base + LIST && name == 0x01d5b133 {
                r.list = i;
            } else if class == s.host.base + IMAGE && name == 0xfdfa48e7 {
                r.images.push(i);
            }
        }
        r.fields[0]?;
        let fields = r.fields;
        *cache = Some(r);
        Some(fields)
    })
}
#[derive(Clone, Copy, Default)]
struct Tile {
    rect: Rect,
    clip: Rect,
    pitch: f32,
    image: usize,
    resting_x: f32,
    selected: bool,
    visible: bool,
    at: u64,
}
#[derive(Default)]
struct Motion {
    last: Tile,
    pending: Option<f32>,
}
static MOTION: Mutex<Option<((usize, usize), Motion)>> = Mutex::new(None);
impl Motion {
    fn observe(&mut self, mut t: Tile) -> Tile {
        let last = self.last;
        let pending = self.pending.take();
        let continuous = t.visible && last.visible && t.at.saturating_sub(last.at) < 200_000_000;
        let offset = t.rect.x - t.resting_x;
        // The layout can commit a cell rotation before resetting the list
        // scroll. When both report the same step, count that step only once.
        if continuous
            && t.image == last.image
            && t.pitch >= t.rect.w
            && (offset.abs() - t.pitch).abs() < t.pitch * 0.001
            && (t.resting_x - last.resting_x - offset).abs() < t.pitch * 0.001
        {
            t.rect.x = t.resting_x;
        } else if continuous
            && (t.rect.x - last.rect.x).abs() > 0.8 * t.rect.w
            && !pending.is_some_and(|x| (x - t.rect.x).abs() < 0.5 * t.rect.w)
        {
            // A replacement cell can still need one layout to settle.
            self.pending = Some(t.rect.x);
            if !(t.rect.w..=1.5 * t.rect.w).contains(&t.pitch) {
                return last;
            }
            t.rect.x -= ((t.rect.x - last.rect.x) / t.pitch).round() * t.pitch;
        }
        t.selected = (t.rect.x + (t.rect.w - t.clip.w) * 0.5 - t.clip.x).abs() < t.rect.w / 108.;
        self.last = t;
        t
    }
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
/// The wheel tile of the station that was `ordinal`th among the stations mods added.
fn tile(s: &Services, r: &Registry, ordinal: usize) -> Option<Tile> {
    let list = widget(s, r, r.list, LIST, 0x01d5b133)?;
    // The unlocked stations plus two wraparound cells. That is 25 with only the stock stations and
    // ours, and more with unlocked hidden stations (Waink QR codes) or other mods' stations.
    let cells = s.u32(list + 0x1c4)?;
    if !(25..=(super::title::TABLE_CAPACITY as u32 + 2)).contains(&cells) {
        return None;
    }
    let viewport = s.ptr(list + 0x70)?;
    if s.ptr(viewport)? != s.host.base + 0x6311690 {
        return None;
    }
    let clip = Rect::read(s, viewport)?;
    let scroll = Rect::read(s, list)?;
    let root = Rect::read(s, r.context + 0x18)?;
    let mut empty = Vec::new();
    let mut bound = None;
    for index in &r.images {
        let w = widget(s, r, *index, IMAGE, 0xfdfa48e7)?;
        // During rotation another cell can be blank. Prefer our actual
        // requested or resident image over every transient empty cell.
        let active = s.u64(w + 0x178)?;
        if !matches!(active, 0 | COVER) {
            continue;
        }
        let requested = s.u64(w + 0x198)?;
        if !matches!(requested, 0 | COVER) {
            continue;
        }
        let content = s.ptr(w + 0x70)?;
        let cell = s.ptr(content + 0x70)?;
        if s.ptr(cell + 0x70) != Some(list) {
            continue;
        }
        let entry = (Rect::read(s, content)?, w);
        if (active == COVER || requested == COVER) && bound.replace(entry).is_some() {
            return None;
        }
        empty.push(entry);
    }
    // A wrapping neighbour briefly loses its texture. Sorting all empty
    // cells at that point can make that neighbour look like our station.
    // Prefer the previous image only within this registry and only while
    // it still passes all the live widget, binding and parent checks above.
    let retained = if empty.len() > 1 {
        let history = MOTION.lock().unwrap_or_else(|e| e.into_inner());
        history
            .as_ref()
            .filter(|(id, _)| *id == (r.context, r.slots))
            .and_then(|(_, motion)| empty.iter().find(|(_, w)| *w == motion.last.image).copied())
    } else {
        None
    };
    let (at, image) = bound.or(retained).or_else(|| {
        // Added stations initially appear in registration order.
        empty.sort_by(|a, b| a.0.x.total_cmp(&b.0.x));
        empty.get(ordinal).copied()
    })?;
    if empty
        .iter()
        .filter(|(other, ..)| (other.x - at.x).abs() < 0.5)
        .count()
        > 1
    {
        return None;
    }
    let mut rect = at;
    // Children retain their layout origin while the carousel scrolls its list.
    rect.x += scroll.x - clip.x;
    rect.y += scroll.y - clip.y;
    // The list includes one wrap cell before the five visible slots.
    let pitch = (scroll.w - clip.w) / (cells - 5) as f32;
    Some(Tile {
        rect: rect.normalized(root)?,
        clip: clip.normalized(root)?,
        pitch: pitch / root.w,
        resting_x: (at.x - pitch) / root.w,
        image,
        selected: (rect.x + rect.w * 0.5 - (clip.x + clip.w * 0.5)).abs() < 2.,
        visible: visible(s, image, r.context + 0x18),
        at: now(),
    })
}
static CENTRED: AtomicU64 = AtomicU64::new(0);
pub fn update(s: &Services, context: usize) -> Option<bool> {
    let sample = REGISTRY.with(|cache| {
        let cache = cache.borrow();
        let r = cache.as_ref().filter(|r| r.context == context)?;
        let raw = tile(s, r, STATION_ORDINAL.load(Ordering::Acquire))?;
        Some(((r.context, r.slots), raw))
    });
    // The title schedules successive layouts on different workers. Keep
    // motion history with the screen, independent of thread-local lookups.
    let tile = {
        let mut history = MOTION.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((id, raw)) = sample {
            let (last_id, motion) = history.get_or_insert_with(|| (id, Motion::default()));
            if *last_id != id {
                *last_id = id;
                *motion = Motion::default();
            }
            Some(motion.observe(raw))
        } else {
            *history = None;
            None
        }
    };
    CENTRED.store(
        tile.filter(|t| t.selected && t.visible).map_or(0, |t| t.at),
        Ordering::Release,
    );
    if let Some(t) = tile
        && t.visible
        && ACTIVE.load(Ordering::Acquire)
    {
        bind(s, t.image);
    }
    tile.map(|t| t.selected)
}
pub fn controls_active() -> bool {
    let at = CENTRED.load(Ordering::Acquire);
    at != 0 && now().saturating_sub(at) <= 200_000_000
}
fn decode(bytes: &[u8]) -> Option<Vec<u8>> {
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
    revision: u64,
    pixels: Vec<u8>,
    dirty: bool,
}
impl Art {
    fn replace(&mut self, pixels: Vec<u8>) {
        if pixels.len() == SIZE && pixels != self.pixels {
            self.pixels = pixels;
            self.dirty = true;
        }
    }
}
static ART: Mutex<Art> = Mutex::new(Art {
    revision: 0,
    pixels: Vec::new(),
    dirty: false,
});
static CONFLICT: AtomicBool = AtomicBool::new(false);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static BOUND: AtomicUsize = AtomicUsize::new(0);
static LEASED: AtomicBool = AtomicBool::new(false);

unsafe extern "C" fn patch(
    out: *mut u8,
    w: usize,
    h: usize,
    y: usize,
    u: usize,
    v: usize,
    id: u64,
    _: usize,
) {
    if out.is_null()
        || id != COVER
        || (w, h, y, u, v) != (256, 256, 0, 256, 256)
        || !LEASED.load(Ordering::Acquire)
    {
        return;
    }
    let art = ART.lock().unwrap_or_else(|e| e.into_inner());
    if art.pixels.len() == SIZE {
        // SAFETY: the BC7 callback grants exclusive access to w*h RGBA texels.
        unsafe { std::ptr::copy_nonoverlapping(art.pixels.as_ptr(), out, SIZE) };
    }
}
pub fn register_texture(host: &native::Host) {
    if let Some(logo) = decode(LOGO) {
        ART.lock().unwrap_or_else(|e| e.into_inner()).replace(logo);
    }
    let gpu = host.gpu_ext();
    gpu.tex_set_enabled(true);
    // SAFETY: the host owns dispatch through shutdown. No borrowed data.
    unsafe { gpu.tex_register_custom_bc7(COVER, 0., 1., patch, 0) }
}

// Read a bounded snapshot of the title's UI image table. An occupied bucket
// holds 16 control bytes and 16 (name, dictionary, reference count) rows.
// A second UI consumer must get the original texture, even while the wheel
// is open. Do not retain a table address between samples.
fn references(s: &Services) -> Option<u32> {
    let b = s.host.base;
    let count = s.u32(b + 0x98d4ad8)? as usize;
    if count == 0 {
        return Some(0);
    }
    if count > 4096 || !count.is_power_of_two() {
        return None;
    }
    let table = s.ptr(b + 0x98d4ae0)?;
    let mut block = [0u8; 0x110];
    for step in 0..count {
        let bucket = ((COVER as usize >> 7) + step) & (count - 1);
        s.bytes(table + bucket * block.len(), &mut block)?;
        for (i, &tag) in block[..16].iter().enumerate() {
            if tag != (COVER & 127) as u8 {
                continue;
            }
            let row = &block[16 + i * 16..];
            if u64::from_le_bytes(row[..8].try_into().ok()?) == COVER {
                return Some(u32::from_le_bytes(row[12..16].try_into().ok()?));
            }
        }
        if block[..16].contains(&128) {
            break;
        }
    }
    Some(0)
}

fn available(s: &Services) -> Option<bool> {
    let b = s.host.base;
    let file = s.ptr(b + 0x929cf20)?;
    let offset = 68 * 8;
    let info = s.ptr(file)? + offset;
    Some(
        s.u32(file + 0x20)? == 0x271d
            && s.u64(s.ptr(file + 0x10)? + offset)? == COVER
            && s.u64(info)? == 0x10
            && s.u64(b + 0x9c3e1d0 + 56 * 16 + 8)? == 0x6201000101000100
            && s.ptr(b + IMAGE + 0x168)? == b + 0x22ca4f0
            && s.matches(
                0x22ca4f0,
                &[0x56, 0x48, 0x83, 0xec, 0x30, 0x8b, 0x02, 0x48, 0x89, 0xce],
            ),
    )
}
fn bind(s: &Services, image: usize) {
    // Avoid re-entering the property setter while a load is pending. Never
    // change the active handle, reference counts or the native opacity.
    if !LEASED.load(Ordering::Acquire)
        || s.u64(image + 0x198) != Some(0)
        || s.u64(image + 0x178) != Some(0)
    {
        return;
    }
    BOUND.store(image, Ordering::Release);
    let prop = 0x4374abebu32;
    if s.write(image + 0x198, &COVER.to_le_bytes()).is_some()
        && s.call(0x22ca4f0, &[image as u64, &prop as *const u32 as u64])
            .is_none()
    {
        let _ = s.write(image + 0x198, &0u64.to_le_bytes());
        s.host.log("Deezer Radio: native image setter unavailable");
    }
}
pub fn publish(runtime: *mut c_void, info: Option<&Info>, flags: u32) {
    let open = flags & WHEEL != 0;
    ACTIVE.store(open, Ordering::Release);
    if CONFLICT.load(Ordering::Acquire) {
        return;
    }
    if LEASED.load(Ordering::Acquire)
        && let Some(s) = crate::SERVICES.get()
    {
        let refs = references(s);
        let owner = BOUND.load(Ordering::Acquire);
        // A single reference can also belong to a different screen if the
        // game has destroyed our widget since the last vehicle session.
        let ours = owner != 0
            && s.ptr(owner) == Some(s.host.base + IMAGE)
            && s.u32(owner + 0x80) == Some(SCREEN)
            && (s.u64(owner + 0x198) == Some(COVER) || s.u64(owner + 0x178) == Some(COVER));
        if refs != Some(0) && !(refs == Some(1) && ours) {
            LEASED.store(false, Ordering::Release);
            CONFLICT.store(true, Ordering::Release);
            // Restage from the host's unmodified source with our patch inactive.
            if let Some(h) =
                crate::native::host().and_then(|a| unsafe { native::Host::from_raw(a) })
            {
                h.gpu_ext().tex_bump_custom_bc7(COVER);
            }
            s.host.log("Deezer Radio: releasing shared image stream");
            return;
        }
    }
    let mut art = ART.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(i) = info
        && i.artwork_revision != art.revision
        && !runtime.is_null()
    {
        let revision = i.artwork_revision;
        let size = unsafe { deezer_radio_artwork(runtime, revision, std::ptr::null_mut(), 0) };
        if size == SIZE {
            let mut pixels = vec![0; SIZE];
            if unsafe { deezer_radio_artwork(runtime, revision, pixels.as_mut_ptr(), SIZE) } == SIZE
            {
                art.replace(pixels);
            }
        }
        art.revision = revision;
    }
    if !open || !art.dirty {
        return;
    }
    let Some(host) = crate::native::host().and_then(|a| unsafe { native::Host::from_raw(a) })
    else {
        return;
    };
    if !LEASED.load(Ordering::Acquire) {
        if !crate::SERVICES
            .get()
            .is_some_and(|s| available(s) == Some(true) && references(s) == Some(0))
        {
            return;
        }
        LEASED.store(true, Ordering::Release);
    }
    drop(art);
    if host.gpu_ext().tex_bump_custom_bc7(COVER) {
        ART.lock().unwrap_or_else(|e| e.into_inner()).dirty = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{put, registry_services};
    #[test]
    fn only_different_pixels_require_an_upload() {
        let logo = decode(LOGO).unwrap();
        let mut a = Art::default();
        a.replace(logo.clone());
        assert!(a.dirty);
        a.dirty = false;
        a.replace(logo.clone());
        a.replace(vec![]);
        assert!(!a.dirty);
        assert_eq!(a.pixels, logo);
        let mut changed = logo;
        changed[0] ^= 1;
        a.replace(changed);
        assert!(a.dirty);
        assert!(decode(b"bad jpeg").is_none());
    }
    #[test]
    fn refuses_occupied_or_unreadable_streams() {
        let s = registry_services();
        let base = s.host.base;
        let table = 0x900300000;
        number(base + 0x98d4ad8, 1);
        word(base + 0x98d4ae0, table);
        put(table, &[128; 0x110]);
        assert_eq!(references(&s), Some(0));
        put(table, &[(COVER & 127) as u8]);
        word(table + 16, COVER as usize);
        number(table + 28, 2);
        assert_eq!(references(&s), Some(2));
        number(base + 0x98d4ad8, 3);
        assert_eq!(references(&s), None);
    }
    fn word(at: usize, v: usize) {
        put(at, &(v as u64).to_le_bytes());
    }
    fn number(at: usize, v: u32) {
        put(at, &v.to_le_bytes());
    }
    fn rect(at: usize, x: f32, y: f32, w: f32, h: f32) {
        put(
            at + 0x118,
            &[w, h, x, y]
                .into_iter()
                .flat_map(f32::to_le_bytes)
                .collect::<Vec<_>>(),
        );
    }
    #[test]
    fn large_radio_registry_tracks_scrolling_and_refuses_ambiguous_or_recycled_tiles() {
        let _service = crate::service::TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let s = registry_services();
        let context = 0x900000000;
        let slots = context + 0x10000;
        let count = 2223;
        put(slots, &vec![0; count * 8]);
        let make = |index: usize, class: usize, name: u32| {
            let w = context + 0x20000 + index * 0x400;
            put(w, &[0; 0x220]);
            word(slots + index * 8, w);
            word(w, s.host.base + class);
            number(w + 0x80, SCREEN);
            number(w + 0x130, index as u32);
            number(w + 0x134, name);
            w
        };
        make(0, 0x619f590, 0xd07eca29);
        for (i, n) in NAMES.iter().enumerate() {
            make(2100 + i, TEXT, *n);
        }
        let list = make(2200, LIST, 0x01d5b133);
        let viewport = make(2201, 0x6311690, 0x36f95c45);
        let cell = make(2202, 0x6310470, 1);
        let content = make(2203, 0x6310470, 0x9b7884f6);
        let image = make(2204, IMAGE, 0xfdfa48e7);
        word(image + 0x70, content);
        word(content + 0x70, cell);
        word(cell + 0x70, list);
        word(list + 0x70, viewport);
        word(viewport + 0x70, context + 0x18);
        let ancestors = [image, content, cell, list, viewport, context + 0x18];
        for w in ancestors {
            put(w + 0x155, &[1]);
        }
        number(list + 0x1c4, 25);
        rect(context + 0x18, 0., 0., 3840., 2160.);
        rect(viewport, 1308., 64., 1224., 232.);
        rect(list, 1060., 64., 6184., 232.);
        rect(content, 2060., 72., 216., 216.);
        assert_eq!(
            fields(&s, context, slots, count),
            Some([Some(2100), Some(2101), Some(2102)])
        );
        assert_eq!(update(&s, context), Some(true));
        // Two hidden stations unlocked with Waink QR codes add two cells; other lists are refused.
        number(list + 0x1c4, 27);
        assert_eq!(update(&s, context), Some(true));
        number(list + 0x1c4, 24);
        assert_eq!(update(&s, context), None);
        number(list + 0x1c4, 25);
        REGISTRY.with(|r| {
            let r = r.borrow();
            let t = tile(&s, r.as_ref().unwrap(), 0).unwrap();
            assert!((t.rect.x * 1280. - 604.).abs() < 0.01);
            assert!((t.rect.y * 720. - 24.).abs() < 0.01);
            assert!(t.visible);
            // The final slide to centre briefly reports the slot to its left.
            for sign in [-1., 1.] {
                let mut m = Motion::default();
                let mut moving = t;
                moving.rect.x += sign * 0.0135;
                moving.selected = false;
                m.observe(moving);
                let mut jump = t;
                jump.rect.x -= sign * t.pitch;
                jump.selected = false;
                jump.at += 72_000_000;
                let landed = m.observe(jump);
                assert!(landed.selected);
                assert!((landed.rect.x - t.rect.x).abs() < 1e-5);
                assert!(!m.observe(jump).selected, "confirmed relocation");
                let mut hidden = t;
                hidden.visible = false;
                assert!(!m.observe(hidden).visible);
                assert!(m.observe(t).selected);

                // Moving to a neighbour can produce a false centre,
                // followed by a second, different recycled slot.
                moving.rect.x = t.rect.x + sign * t.pitch * 0.5;
                m.observe(moving);
                moving.rect.x = t.rect.x + sign * (t.pitch - 0.012);
                m.observe(moving);
                let adjacent = m.observe(t);
                assert!(!adjacent.selected);
                jump.rect.x = t.rect.x - sign * 3. * t.pitch;
                let second = m.observe(jump);
                assert!((second.rect.x - adjacent.rect.x).abs() < 1e-5);
            }
            // Tab can hide a carousel ancestor while retaining its geometry,
            // station selection and active radio app. Never paint through it.
            for w in ancestors {
                put(w + 0x155, &[0]);
                let hidden = tile(&s, r.as_ref().unwrap(), 0).unwrap();
                assert!(hidden.selected);
                assert!(!hidden.visible, "hidden ancestor {w:x}");
                put(w + 0x155, &[1]);
            }
            assert!(tile(&s, r.as_ref().unwrap(), 0).unwrap().visible);
            // Unreadable parents and malformed cycles fail closed.
            word(viewport + 0x70, context + 0x800000);
            assert!(!tile(&s, r.as_ref().unwrap(), 0).unwrap().visible);
            word(viewport + 0x70, list);
            assert!(!tile(&s, r.as_ref().unwrap(), 0).unwrap().visible);
            word(viewport + 0x70, context + 0x18);
        });
        rect(list, 812., 64., 6184., 232.);
        update(&s, context); // Confirm an instantaneous move without intermediate frames.
        assert_eq!(update(&s, context), Some(false));
        word(image + 0x178, 42);
        assert_eq!(update(&s, context), None); // stock artwork
        word(image + 0x178, 0);
        let duplicate = make(2205, IMAGE, 0xfdfa48e7);
        word(duplicate + 0x70, content);
        REGISTRY.with(|r| *r.borrow_mut() = None);
        assert!(fields(&s, context, slots, count).is_some());
        assert_eq!(update(&s, context), None);
        // At ~46 fps the last step can start 0.35 slots from its
        // destination. The unbound wrap image moves ahead of the actual
        // station for two layouts, then acquires its own texture.
        let wrap = make(2207, 0x6310470, 0x9b7884f6);
        word(duplicate + 0x70, wrap);
        word(wrap + 0x70, cell);
        put(wrap + 0x155, &[1]);
        put(duplicate + 0x155, &[1]);
        for sign in [1., -1.] {
            *MOTION.lock().unwrap() = None;
            let outer = 2060. - sign * 496.;
            let inner = outer + sign * 248.;
            let expected = inner - 248.;
            let check = |x: f32, scroll: f32, expected: f32| {
                rect(content, x, 72., 216., 216.);
                rect(list, scroll, 64., 6184., 232.);
                assert_eq!(update(&s, context), Some(false));
                let history = MOTION.lock().unwrap();
                let t = history.as_ref().unwrap().1.last;
                assert_eq!(t.image, image);
                assert!((t.rect.x * 3840. - expected).abs() < 0.01);
            };
            word(duplicate + 0x178, 42);
            check(outer, 1060., outer - 248.);
            check(outer, 1060. + sign * 161.2, expected - sign * 86.8);
            word(duplicate + 0x178, 0);
            rect(wrap, if sign > 0. { 1316. } else { 7268. }, 72., 216., 216.);
            check(inner, 1060. + sign * 248., expected);
            check(inner, 1060., expected);
            word(duplicate + 0x178, 42);
            check(inner, 1060., expected);
        }
        // The native key remains authoritative even when a recycled cell
        // earlier in the list has no texture and no motion history.
        word(duplicate + 0x178, 0);
        rect(wrap, 1316., 72., 216., 216.);
        *MOTION.lock().unwrap() = None;
        word(image + 0x198, COVER as usize);
        REGISTRY.with(|r| {
            let r = r.borrow();
            let r = r.as_ref().unwrap();
            assert_eq!(tile(&s, r, 0).unwrap().image, image);
            word(image + 0x178, COVER as usize);
            assert_eq!(tile(&s, r, 0).unwrap().image, image);
            word(duplicate + 0x198, COVER as usize);
            assert!(tile(&s, r, 0).is_none());
        });
        number(image + 0x130, 77);
        assert_eq!(update(&s, context), None);
        number(image + 0x130, 2204);
        make(2206, TEXT, NAMES[0]);
        REGISTRY.with(|r| *r.borrow_mut() = None);
        assert_eq!(fields(&s, context, slots, count), None);
    }
}
