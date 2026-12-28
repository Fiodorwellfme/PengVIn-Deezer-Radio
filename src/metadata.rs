// SPDX-License-Identifier: GPL-3.0-or-later
// Layout-refresh contracts from MetadataPreview.h / MetadataUiPass.h.
use crate::{
    LIFETIME, SERVICES, Services,
    backend::{Info, radio_on},
    title::HOOK_GATE,
};
use pengvin_mod::{Install, Regs};
use std::{
    cell::Cell,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
const MEDIA: u32 = 0xf73ec61a;
const SONG: u32 = 0x9809dd82;
const ARTIST: u32 = 0x9cd9cb41;
const TEXT: u32 = 0xb5a7cd47;
const RAW: u32 = 0x6844ca32;
// Style applied to the native track widget in the same UI update as
// the localized OFF text and the power action. The receiver can change
// a script tick earlier, before either label changes.
const TRACK_OFF: u32 = 0x8e2b8a34;
const TRACK_ON: u32 = 0x8a804fc8;
#[derive(Default)]
struct Ui {
    powered: bool,
    info: Info,
}
static UI: Mutex<Ui> = Mutex::new(Ui {
    powered: false,
    info: Info {
        size: 0,
        abi: 0,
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
    },
});
thread_local! { static SETTING:Cell<bool>=const {Cell::new(false)}; }
struct WrittenText {
    context: usize,
    slots: usize,
    index: usize,
    widget: usize,
    original: Vec<u8>,
    value: Vec<u8>,
}
// A different layout worker may handle detuning. Release this lock before
// any calls into the title.
static WRITTEN: Mutex<[Option<WrittenText>; 3]> = Mutex::new([None, None, None]);
static HINT_WIDGET: AtomicUsize = AtomicUsize::new(0);
pub fn publish(info: Option<Info>, flags: u32) {
    let mut ui = UI.lock().unwrap_or_else(|e| e.into_inner());
    // A missed script sample says nothing about the live receiver.
    if flags & crate::backend::VALID != 0 {
        ui.powered = radio_on(flags);
    }
    if let Some(info) = info {
        ui.info = info;
    }
}
pub fn validate(s: &Services) -> bool {
    [
        (
            0x530d5e0,
            &[0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0x8b][..],
        ),
        (
            0x530d3f2,
            &[0x48, 0x89, 0xf1, 0xe8, 0xe6, 0x01, 0x00, 0x00][..],
        ),
        (
            0x530d61d,
            &[
                0x48, 0x8b, 0x86, 0xe8, 0x12, 0x00, 0x00, 0x48, 0x8b, 0x0c, 0xf8,
            ][..],
        ),
        (
            0x22b8850,
            &[
                0x56, 0x48, 0x83, 0xec, 0x30, 0x8b, 0x02, 0x3d, 0x31, 0xca, 0x44, 0x68,
            ][..],
        ),
        (
            0xb84d20,
            &[
                0x56, 0x48, 0x83, 0xec, 0x20, 0x48, 0x89, 0xce, 0xe8, 0x23, 0x03, 0, 0,
            ][..],
        ),
    ]
    .iter()
    .all(|(r, b)| s.matches(*r, b))
        && s.ptr(s.host.base + 0x61a2c90 + 0x168) == Some(s.host.base + 0x22b8850)
}
pub fn stage(s: &Services, install: &mut Install) -> bool {
    // Seven bytes are whole, position-independent instructions: push rsi/rdi/rbx; sub rsp,32.
    unsafe {
        install.entry(
            s.host.base + 0x530d5e0,
            &[0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20],
            layout,
            Some(&HOOK_GATE),
        ) && install.call(
            s.host.base + 0x22b8784,
            s.host.base + 0xb85160,
            before_empty_caption,
            Some(&HOOK_GATE),
            true,
        ) && install.call(
            s.host.base + 0x22b8770,
            s.host.base + 0xb84d20,
            before_formatted_text,
            Some(&HOOK_GATE),
            true,
        )
    }
}
// Both formatter branches discard the setter result. In a skippable hook
// zero means run the native call, including on teardown or a failed read.
fn skip_write(check: impl FnOnce(&Services) -> bool + std::panic::UnwindSafe) -> u64 {
    let preserve = std::panic::catch_unwind(|| {
        let Ok(_lifetime) = LIFETIME.try_read() else {
            return false;
        };
        SERVICES.get().is_some_and(check)
    });
    u64::from(preserve.unwrap_or(false))
}
// A power change formats an empty station name before the next layout.
// A real incoming station uses the nonempty branch and always wins.
unsafe extern "win64" fn before_empty_caption(regs: *mut Regs) {
    let regs = unsafe { &mut *regs };
    let widget = regs.rcx as usize;
    regs.rax = skip_write(|s| owns_caption(s, widget));
}
// The native formatter publishes the new power action after applying the
// track style but can draw it before the layout pass. Complete the matching
// track and hold action here so the first powered frame is already usable.
unsafe extern "win64" fn before_formatted_text(regs: *mut Regs) {
    let regs = unsafe { &mut *regs };
    let widget = regs.rcx as usize;
    let incoming = regs.rdx as usize;
    regs.rax = if HINT_WIDGET.load(Ordering::Acquire) == widget && widget != 0 {
        skip_write(|s| format_action(s, widget, incoming).is_some())
    } else {
        0
    };
}
fn format_action(s: &Services, widget: usize, incoming: usize) -> Option<()> {
    let (context, label) = caption_owner(s, None)?;
    let (slots, count) = registry(s, context)?;
    let fields = crate::wheel::fields(s, context, slots, count)?;
    let (index, _) = crate::wheel::power(s, context)?;
    let song = fields[1]?;
    let row = live(s, context, song, SONG)?;
    if live(s, context, index, crate::wheel::POWER_TEXT)? != widget
        || s.u32(row + 0x12c)? != TRACK_ON
    {
        return None;
    }
    let info = UI.lock().unwrap_or_else(|e| e.into_inner()).info.clone();
    if s.u64(row + 0x190)? == 0 {
        bind_track(s, context, label, song, &info)?;
    }
    let hint = favorite_hint(&info)?;
    let value = power_value(s, incoming, Some(hint))?;
    if text(s, widget)? != value {
        // Use the original copying setter. The caller still sends its
        // normal dirty notification and the temporary buffer stays local.
        s.call(0xb84d20, &[widget as u64, value.as_ptr() as u64])?;
    }
    Some(())
}
fn owns_caption(s: &Services, widget: usize) -> bool {
    caption_owner(s, Some(widget)).is_some()
}
fn caption_owner(s: &Services, expected: Option<usize>) -> Option<(usize, usize)> {
    let (context, slots, index, widget) = {
        let written = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
        let entry = written[0].as_ref()?;
        (entry.context, entry.slots, entry.index, entry.widget)
    };
    (expected.is_none_or(|w| w == widget)
        && registry(s, context)?.0 == slots
        && live(s, context, index, MEDIA)? == widget
        && text(s, widget)? == crate::service::utf8())
    .then_some((context, index))
}
fn text(s: &Services, widget: usize) -> Option<Vec<u8>> {
    let p = s.u64(widget + 0x190)? as usize;
    if p == 0 {
        return Some(vec![0]);
    }
    read_string(s, p)
}
fn read_string(s: &Services, p: usize) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    for i in 0..512 {
        let b = s.u8(p + i)?;
        out.push(b);
        if b == 0 {
            return Some(out);
        }
    }
    None
}
fn name(s: &Services, widget: usize) -> Option<u32> {
    if s.ptr(widget)? != s.host.base + 0x61a2c90 || s.u32(widget + 0x80)? != 0x2c790e9c {
        return None;
    }
    s.u32(widget + 0x134)
}
fn ours(text: &[u8]) -> bool {
    crate::service::is_station_name(text)
}
fn registry(s: &Services, context: usize) -> Option<(usize, usize)> {
    let count = s.u32(context + 0x12e4)? as usize;
    if count == 0 || count > 4096 {
        return None;
    }
    Some((s.ptr(context + 0x12e8)?, count))
}
fn live(s: &Services, context: usize, index: usize, expected: u32) -> Option<usize> {
    let (slots, count) = registry(s, context)?;
    if index >= count {
        return None;
    }
    let widget = s.ptr(slots + index * 8)?;
    (name(s, widget)? == expected && s.u32(widget + 0x130)? as usize == index).then_some(widget)
}
fn bounded(value: &[u8]) -> Vec<u8> {
    let end = value.iter().position(|b| *b == 0).unwrap_or(value.len());
    let mut end = end.min(191);
    while end > 0 && end < value.len() && value[end] & 0xc0 == 0x80 {
        end -= 1
    }
    let mut v = value[..end].to_vec();
    v.push(0);
    v
}
// The native caption can advance before the list starts moving. A real
// station name always wins, even if the last Deezer cell is still centred.
fn writable(label: &[u8]) -> bool {
    matches!(label, b"\0" | b" \0" | b"OFF\0") || ours(label)
}
fn bind(
    s: &Services,
    context: usize,
    label: usize,
    index: usize,
    expected: u32,
    value: &[u8],
) -> Option<()> {
    let widget = live(s, context, index, expected)?;
    let original = text(s, widget)?;
    if original.as_slice() == value {
        return Some(());
    }
    // Selecting TEXT can synchronously clear the previous RAW value. Finish
    // the write in this layout pass, but refuse a newly populated native field.
    s.call(0x22b8850, &[widget as u64, &TEXT as *const _ as u64])?;
    if live(s, context, index, expected)? != widget
        || !writable(&text(s, live(s, context, label, MEDIA)?)?)
    {
        return None;
    }
    let current = text(s, widget)?;
    if current != original && current != [0] {
        return None;
    }
    s.call(0xb84d20, &[widget as u64, value.as_ptr() as u64])?;
    if live(s, context, index, expected)? != widget {
        return None;
    }
    if let Some(field) = [MEDIA, SONG, ARTIST].iter().position(|n| *n == expected) {
        let (slots, _) = registry(s, context)?;
        {
            let mut written = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
            let original = match written[field].take() {
                Some(previous)
                    if previous.context == context
                        && previous.slots == slots
                        && previous.index == index
                        && previous.widget == widget
                        && previous.value == original =>
                {
                    previous.original
                }
                _ => original,
            };
            written[field] = Some(WrittenText {
                context,
                slots,
                index,
                widget,
                original,
                value: value.to_vec(),
            });
        }
    }
    s.call(0x22b8850, &[widget as u64, &RAW as *const _ as u64])?;
    Some(())
}
fn clear_written(s: &Services, context: usize) {
    let written = std::mem::take(&mut *WRITTEN.lock().unwrap_or_else(|e| e.into_inner()));
    for (entry, expected) in written.into_iter().zip([MEDIA, SONG, ARTIST]) {
        let Some(entry) = entry else { continue };
        // The title can leave track fields untouched while its radio is off.
        // Remove only our last value in the same live field, never newer native
        // metadata or a replacement widget. Restore the native station label
        // (usually "OFF") and discard the player's track data.
        if entry.context != context
            || registry(s, context).map(|r| r.0) != Some(entry.slots)
            || live(s, context, entry.index, expected) != Some(entry.widget)
            || text(s, entry.widget).as_deref() != Some(entry.value.as_slice())
        {
            continue;
        }
        let value = if expected == MEDIA {
            entry.original.as_slice()
        } else {
            b" \0"
        };
        if s.call(0xb84d20, &[entry.widget as u64, value.as_ptr() as u64])
            .is_some()
            && live(s, context, entry.index, expected) == Some(entry.widget)
        {
            let _ = s.call(0x22b8850, &[entry.widget as u64, &RAW as *const _ as u64]);
        }
    }
}
// Keep the title's own live glyph and localized tap label. The title
// draws both actions in its power row and handles device changes itself.
const ADD: &[u8] = b"   /   (Hold) Add to favorites";
const REMOVE: &[u8] = b"   /   (Hold) Remove from favorites";
const TOGGLE: &[u8] = b"   /   (Hold) Toggle favorite";
fn power_label(current: &[u8], hint: Option<&[u8]>) -> Option<Vec<u8>> {
    // A different layout pass can receive the previous pass's decorated
    // label. Derive the base from the live row, independent of thread/slot.
    let current = current.strip_suffix(&[0])?;
    let mut original = current;
    while let Some(label) = original
        .strip_suffix(ADD)
        .or_else(|| original.strip_suffix(REMOVE))
        .or_else(|| original.strip_suffix(TOGGLE))
    {
        original = label;
    }
    let suffix = hint.unwrap_or_default();
    if original.is_empty()
        || original.len() + suffix.len() >= 512
        || (current.len() == original.len() + suffix.len() && current.ends_with(suffix))
    {
        return None;
    }
    let mut value = Vec::with_capacity(original.len() + suffix.len() + 1);
    value.extend_from_slice(original);
    value.extend_from_slice(suffix);
    value.push(0);
    Some(value)
}
fn power_value(s: &Services, at: usize, hint: Option<&[u8]>) -> Option<Vec<u8>> {
    let mut label = [0; 128];
    // Read a short label in one host call, falling back at a page boundary.
    if s.bytes(at, &mut label).is_some()
        && let Some(n) = label.iter().position(|&b| b == 0)
    {
        power_label(&label[..=n], hint)
    } else {
        power_label(&read_string(s, at)?, hint)
    }
}
fn power_hint(s: &Services, context: usize, preview: bool, hint: Option<&[u8]>) -> Option<()> {
    let (index, picture) = crate::wheel::power(s, context)?;
    let widget = live(s, context, index, crate::wheel::POWER_TEXT)?;
    crate::input::power_picture(picture);
    HINT_WIDGET.store(if preview { widget } else { 0 }, Ordering::Release);
    let value = power_value(s, s.ptr(widget + 0x190)?, hint)?;
    s.call(0x22b8850, &[widget as u64, &TEXT as *const _ as u64])?;
    if live(s, context, index, crate::wheel::POWER_TEXT)? != widget {
        return None;
    }
    s.call(0xb84d20, &[widget as u64, value.as_ptr() as u64])?;
    if live(s, context, index, crate::wheel::POWER_TEXT)? != widget {
        return None;
    }
    s.call(0x22b8850, &[widget as u64, &RAW as *const _ as u64])?;
    Some(())
}
fn refresh(s: &Services, context: usize) -> Option<()> {
    let (slots, count) = registry(s, context)?;
    let Some(fields) = crate::wheel::fields(s, context, slots, count) else {
        return Some(());
    };
    let song = fields[1]?;
    let powered = match s.u32(live(s, context, song, SONG)? + 0x12c)? {
        TRACK_OFF => false,
        TRACK_ON => true,
        _ => UI.lock().unwrap_or_else(|e| e.into_inner()).powered,
    };
    crate::wheel::set_wheel_power(powered);
    // One geometry sample per layout pass for art, actions and caption.
    let centred = crate::wheel::update(s, context);
    let label = fields[0]?;
    let preview = match centred {
        Some(false) => false,
        Some(true) => writable(&text(s, live(s, context, label, MEDIA)?)?),
        None => ours(&text(s, live(s, context, label, MEDIA)?)?),
    };
    if !preview {
        let _ = power_hint(s, context, false, None);
        clear_written(s, context);
        return Some(());
    }
    let info = powered.then(|| UI.lock().unwrap_or_else(|e| e.into_inner()).info.clone());
    let hint = info.as_ref().and_then(favorite_hint);
    let _ = power_hint(s, context, true, hint);
    bind(s, context, label, label, MEDIA, crate::service::utf8())?;
    // The native TEXT update already cleared RAW and bound localized OFF.
    // Writing any track here would replace that binding on every toggle.
    let Some(info) = info else { return Some(()) };
    bind_track(s, context, label, song, &info)?;
    if let Some(artist) = fields[2] {
        bind(s, context, label, artist, ARTIST, b" \0")?;
    }
    Some(())
}
// Both callers have already validated the powered Deezer row. The
// asynchronous player lookup decides the verb, never the row's visibility.
fn favorite_hint(info: &Info) -> Option<&'static [u8]> {
    if info.track_serial == 0 {
        return None;
    }
    Some(match crate::favourite::saved(info.track_serial) {
        Some(true) => REMOVE,
        Some(false) => ADD,
        None => TOGGLE,
    })
}
fn bind_track(s: &Services, context: usize, label: usize, song: usize, info: &Info) -> Option<()> {
    let mut title = bounded(&info.title);
    let artist = bounded(&info.artist);
    // The silent station template collapses the separate artist row.
    if artist[0] != 0 {
        title.pop();
        if !title.is_empty() {
            title.extend_from_slice(b" - ");
        }
        title.extend_from_slice(&artist);
        title = bounded(&title);
    }
    let title = if title == [0] { b" \0".to_vec() } else { title };
    bind(s, context, label, song, SONG, &title)
}
unsafe extern "win64" fn layout(regs: *mut Regs) {
    let _ = std::panic::catch_unwind(|| {
        let Ok(_lifetime) = LIFETIME.try_read() else {
            return;
        };
        if HOOK_GATE.load(std::sync::atomic::Ordering::Acquire) == 0
            || SETTING.with(|v| v.replace(true))
        {
            return;
        }
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                SETTING.with(|v| v.set(false));
            }
        }
        let _reset = Reset;
        if let Some(s) = SERVICES.get() {
            let _ = refresh(s, unsafe { (*regs).rcx as usize });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{put, registry_services};
    use std::{cell::RefCell, ffi::CStr};

    thread_local! { static WRITES: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) }; }
    fn raw(widget: usize, value: &[u8]) {
        put(widget + 0x190, &((widget + 0x300) as u64).to_le_bytes());
        put(widget + 0x300, value);
    }
    unsafe extern "C" fn call(
        at: usize,
        args: *const u64,
        len: usize,
        out: *mut u64,
        _: *mut u32,
    ) -> bool {
        let args = unsafe { std::slice::from_raw_parts(args, len) };
        unsafe { *out = 0 };
        match at - 0x140000000 {
            0xb84d20 => {
                let value = unsafe { CStr::from_ptr(args[1] as *const _) }.to_bytes_with_nul();
                raw(args[0] as usize, value);
                WRITES.with(|w| w.borrow_mut().push(args[0] as usize));
            }
            0x22b8850 => match unsafe { *(args[1] as *const u32) } {
                TEXT => raw(args[0] as usize, b"\0"),
                RAW => {}
                _ => panic!("unexpected text property"),
            },
            _ => panic!("unexpected title call {at:x}"),
        }
        true
    }
    #[test]
    fn a_new_track_replaces_the_old_action_without_clearing_the_hold_prompt() {
        let base = b"Turn Off\0";
        let info = Info {
            track_serial: 25,
            ..Info::default()
        };
        assert_eq!(favorite_hint(&Info::default()), None);
        assert_eq!(favorite_hint(&info), Some(TOGGLE));
        let add = power_label(base, Some(ADD)).unwrap();
        let pending = power_label(&add, favorite_hint(&info)).unwrap();
        assert_eq!(pending, b"Turn Off   /   (Hold) Toggle favorite\0");
        assert_eq!(power_label(&pending, favorite_hint(&info)), None);
        let confirmed = power_label(&pending, Some(REMOVE)).unwrap();
        assert_eq!(confirmed, b"Turn Off   /   (Hold) Remove from favorites\0");
        assert_eq!(power_label(&pending, None).unwrap(), base);
        assert_eq!(power_label(&confirmed, None).unwrap(), base);
    }

    #[test]
    fn first_detune_clears_station_text_without_overwriting_native_or_recycled_fields() {
        let base = b"Turn Off\0";
        let add = power_label(base, Some(ADD)).unwrap();
        assert_eq!(power_label(&add, Some(ADD)), None);
        let remove = power_label(&add, Some(REMOVE)).unwrap();
        assert_eq!(power_label(&remove, None).unwrap(), base);
        assert_eq!(power_label(b"Turn On\0", None), None);
        let _service = crate::service::TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        let mut s = registry_services();
        s.memory.call_win64 = call;
        let context = 0xa00000000;
        let hint = context + 0x8000;
        let incoming = context + 0x9000;
        put(hint, &[0; 0x400]);
        put(hint, &((s.host.base + 0x61a2c90) as u64).to_le_bytes());
        put(hint + 0x80, &0x2c790e9cu32.to_le_bytes());
        put(hint + 0x134, &crate::wheel::POWER_TEXT.to_le_bytes());
        put(incoming, base);
        assert_eq!(power_value(&s, incoming, Some(ADD)), Some(add));
        assert_eq!(power_value(&s, incoming, Some(REMOVE)), Some(remove));
        assert_eq!(format_action(&s, hint, incoming), None);
        let slots = context + 0x10000;
        put(context + 0x12e4, &11u32.to_le_bytes());
        put(context + 0x12e8, &(slots as u64).to_le_bytes());
        let fields: [usize; 3] = std::array::from_fn(|i| context + 0x20000 + i * 0x1000);
        for (i, (&widget, name)) in fields.iter().zip([MEDIA, SONG, ARTIST]).enumerate() {
            put(widget, &[0; 0x400]);
            put(widget, &((s.host.base + 0x61a2c90) as u64).to_le_bytes());
            put(widget + 0x80, &0x2c790e9cu32.to_le_bytes());
            put(widget + 0x130, &(i as u32).to_le_bytes());
            put(widget + 0x134, &name.to_le_bytes());
            put(slots + i * 8, &(widget as u64).to_le_bytes());
        }
        let row = context + 0x6000;
        let icon = context + 0x7000;
        for (i, (w, class, name)) in [
            (row, 0x631ad00, 0x7757a19bu32),
            (icon, 0x619d8f0, 0xd63ef57a),
            (hint, 0x61a2c90, crate::wheel::POWER_TEXT),
        ]
        .into_iter()
        .enumerate()
        {
            put(w, &[0; 0x400]);
            put(w, &((s.host.base + class) as u64).to_le_bytes());
            put(w + 0x70, &(row as u64).to_le_bytes());
            put(w + 0x80, &0x2c790e9cu32.to_le_bytes());
            put(w + 0x130, &((i + 8) as u32).to_le_bytes());
            put(w + 0x134, &name.to_le_bytes());
            put(slots + (i + 8) * 8, &(w as u64).to_le_bytes());
        }
        raw(hint, b"Turn On\0");
        let nodes: [usize; 5] = std::array::from_fn(|i| context + 0x30000 + i * 0x1000);
        for (i, (&widget, (class, name))) in nodes
            .iter()
            .zip([
                (0x631b060usize, 0x01d5b133u32),
                (0x6311690, 0x36f95c45),
                (0x6310470, 1),
                (0x6310470, 0x9b7884f6),
                (0x619dba0, 0xfdfa48e7),
            ])
            .enumerate()
        {
            put(widget, &[0; 0x220]);
            put(widget, &((s.host.base + class) as u64).to_le_bytes());
            put(widget + 0x80, &0x2c790e9cu32.to_le_bytes());
            put(widget + 0x130, &((i + 3) as u32).to_le_bytes());
            put(widget + 0x134, &name.to_le_bytes());
            put(slots + (i + 3) * 8, &(widget as u64).to_le_bytes());
        }
        let [list, viewport, cell, content, image] = nodes;
        for (child, parent) in [
            (image, content),
            (content, cell),
            (cell, list),
            (list, viewport),
        ] {
            put(child + 0x70, &(parent as u64).to_le_bytes());
        }
        put(list + 0x1c4, &25u32.to_le_bytes());
        for (widget, rect) in [
            (context + 0x18, [3840f32, 2160., 0., 0.]),
            (viewport, [1224., 232., 1308., 64.]),
            (list, [6184., 232., 1060., 64.]),
            (content, [216., 216., 2060., 72.]),
        ] {
            put(
                widget + 0x118,
                &rect
                    .into_iter()
                    .flat_map(f32::to_le_bytes)
                    .collect::<Vec<_>>(),
            );
        }
        let select = |ours| {
            put(
                list + 0x120,
                &(if ours { 1060f32 } else { 812f32 }).to_le_bytes(),
            )
        };
        let [label, song, artist] = fields;
        let mut info = Info::default();
        info.title[..6].copy_from_slice(b"Track\0");
        info.artist[..7].copy_from_slice(b"Artist\0");
        let on = crate::backend::VALID
            | crate::backend::SELECTED
            | crate::backend::POWERED
            | crate::backend::INTERIOR;
        let off = (on & !crate::backend::POWERED) | crate::backend::RECEIVER_OFF;
        let native_power = |powered| {
            let style = if powered { TRACK_ON } else { TRACK_OFF };
            put(song + 0x12c, &style.to_le_bytes());
            if !powered {
                raw(song, b"\0");
                put(song + 0x198, &0x2ba428deu32.to_le_bytes());
            }
        };
        native_power(false);
        publish(Some(info.clone()), off);
        raw(label, b"OFF\0");
        raw(song, b"\0");
        raw(artist, b"\0");
        refresh(&s, context).unwrap();
        assert_eq!(crate::wheel::update(&s, context), Some(true));
        assert_eq!(text(&s, label).unwrap(), b"Deezer Radio\0");
        assert_eq!(text(&s, song).unwrap(), b"\0");
        assert_eq!(text(&s, artist).unwrap(), b"\0");
        assert!(owns_caption(&s, label));
        assert!(!owns_caption(&s, song));
        put(slots, &(song as u64).to_le_bytes());
        assert!(!owns_caption(&s, label));
        put(slots, &(label as u64).to_le_bytes());
        publish(Some(info.clone()), on);
        refresh(&s, context).unwrap();
        assert_eq!(text(&s, song).unwrap(), b"\0");
        assert_eq!(format_action(&s, hint, incoming), None);
        native_power(true);
        put(song + 0x190, &0u64.to_le_bytes());
        // Before the next layout, even with no favorite result yet.
        let _ = format_action(&s, hint, incoming);
        assert_eq!(text(&s, song).unwrap(), b"Track - Artist\0");
        refresh(&s, context).unwrap();
        assert_eq!(text(&s, song).unwrap(), b"Track - Artist\0");
        for flags in [0, on & !crate::backend::POWERED] {
            publish(None, flags);
            refresh(&s, context).unwrap();
            assert_eq!(text(&s, song).unwrap(), b"Track - Artist\0");
        }
        // The script and layout can observe a toggle in different frames.
        WRITES.with(|w| w.borrow_mut().clear());
        publish(None, off);
        refresh(&s, context).unwrap();
        assert_eq!(text(&s, label).unwrap(), b"Deezer Radio\0");
        assert_eq!(text(&s, song).unwrap(), b"Track - Artist\0");
        native_power(false);
        refresh(&s, context).unwrap();
        assert_eq!(text(&s, song).unwrap(), b"\0");
        assert_eq!(s.u32(song + 0x198), Some(0x2ba428de));
        WRITES.with(|w| assert!(w.borrow().is_empty()));
        publish(None, on);
        native_power(true);
        refresh(&s, context).unwrap();
        assert_eq!(text(&s, song).unwrap(), b"Track - Artist\0");
        publish(None, off);
        native_power(false);
        refresh(&s, context).unwrap();
        // While powered off the native model stays "OFF" across the switch,
        // so it does not rewrite any of the shared text fields itself.
        select(false);
        refresh(&s, context).unwrap();
        assert_eq!(text(&s, song).unwrap(), b"\0");
        assert_eq!(text(&s, label).unwrap(), b"OFF\0");
        assert!(!owns_caption(&s, label));
        WRITES.with(|w| w.borrow_mut().clear());
        refresh(&s, context).unwrap();
        WRITES.with(|w| assert!(w.borrow().is_empty(), "cleanup runs only once"));

        // A new title published while Deezer Radio remains selected must also clear.
        select(true);
        refresh(&s, context).unwrap();
        info.title[..6].copy_from_slice(b"Other\0");
        publish(Some(info), on);
        native_power(true);
        refresh(&s, context).unwrap();
        assert_eq!(text(&s, song).unwrap(), b"Other - Artist\0");
        // A native station label can arrive before the tile finishes moving.
        // The latest native value, not the first visit's "OFF", must survive.
        raw(label, b"Worldwide FM\0");
        assert!(!owns_caption(&s, label));
        refresh(&s, context).unwrap();
        assert_eq!(
            text(&s, label).unwrap(),
            b"Worldwide FM\0",
            "never replace the incoming caption"
        );
        select(false);
        raw(artist, b"Native artist\0");
        refresh(&s, context).unwrap();
        assert!(
            text(&s, song)
                .unwrap()
                .iter()
                .all(|c| *c == 0 || *c == b' ')
        );
        assert_eq!(text(&s, artist).unwrap(), b"Native artist\0");
        assert_eq!(text(&s, label).unwrap(), b"Worldwide FM\0");

        select(true);
        raw(label, b"Deezer Radio\0");
        refresh(&s, context).unwrap();
        select(false);
        raw(label, b"WKTT\0");
        raw(song, b"Native track\0");
        refresh(&s, context).unwrap();
        assert_eq!(text(&s, song).unwrap(), b"Native track\0");

        select(true);
        raw(label, b"Deezer Radio\0");
        refresh(&s, context).unwrap();
        let recycled = song + 0x5000;
        let mut bytes = [0; 0x400];
        s.bytes(song, &mut bytes).unwrap();
        put(recycled, &bytes);
        raw(recycled, b"Other - Artist\0");
        put(slots + 8, &(recycled as u64).to_le_bytes());
        select(false);
        raw(label, b"WKTT\0");
        refresh(&s, context).unwrap();
        assert_eq!(
            text(&s, recycled).unwrap(),
            b"Other - Artist\0",
            "recycled field is not ours even with identical text"
        );
    }

    #[test]
    fn only_station_labels_receive_track_metadata() {
        assert!(super::ours(b"Deezer Radio\0"));
        for text in [
            b"WKTT\0".as_slice(),
            b"NSLV\0",
            b"Deezer Radio",
            b"Another station\0",
        ] {
            assert!(!super::ours(text));
        }
    }
}
