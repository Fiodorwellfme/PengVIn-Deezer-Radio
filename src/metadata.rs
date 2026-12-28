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
#[cfg(test)]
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
    hint: Option<&'static [u8]>,
}
impl Ui {
    // The last verb is only presentation. Never copy a saved result to a
    // new track or use this hint to decide what action to send to Deezer.
    fn update_hint(&mut self, serial: u64, confirmed: Option<bool>) {
        self.hint = match (serial, confirmed) {
            (0, _) => None,
            (_, Some(true)) => Some(REMOVE),
            (_, Some(false)) => Some(ADD),
            (_, None) => self.hint.or(Some(ADD)),
        };
    }
}
static UI: std::sync::LazyLock<Mutex<Ui>> = std::sync::LazyLock::new(Default::default);
pub fn track_text(field: usize) -> [u8; 512] {
    let ui = UI.lock().unwrap_or_else(|e| e.into_inner());
    if field == 0 {
        ui.info.title
    } else {
        ui.info.artist
    }
}
thread_local! { static SETTING:Cell<bool>=const {Cell::new(false)}; }
static HINT_CONTEXT: AtomicUsize = AtomicUsize::new(0);
static HINT_WIDGET: AtomicUsize = AtomicUsize::new(0);
pub fn publish(info: Option<Info>, flags: u32) {
    let mut ui = UI.lock().unwrap_or_else(|e| e.into_inner());
    // A missed script sample says nothing about the live receiver.
    if flags & crate::backend::VALID != 0 {
        ui.powered = radio_on(flags);
    }
    if let Some(info) = info {
        ui.update_hint(
            info.track_serial,
            crate::favourite::saved(info.track_serial),
        );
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
            s.host.base + 0x22b8770,
            s.host.base + 0xb84d20,
            before_formatted_text,
            Some(&HOOK_GATE),
            true,
        )
    }
}
// Zero runs the native formatter, including on teardown or a failed read.
fn skip_write(check: impl FnOnce(&Services) -> bool + std::panic::UnwindSafe) -> u64 {
    let preserve = std::panic::catch_unwind(|| {
        let Ok(_lifetime) = LIFETIME.try_read() else {
            return false;
        };
        SERVICES.get().is_some_and(check)
    });
    u64::from(preserve.unwrap_or(false))
}
// The native formatter publishes the new power action after applying the
// track style but can draw it before the layout pass. Include the hold action
// here so the first powered frame is already usable.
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
    let context = HINT_CONTEXT.load(Ordering::Acquire);
    if context == 0 {
        return None;
    }
    let (slots, count) = registry(s, context)?;
    let fields = crate::wheel::fields(s, context, slots, count)?;
    let label = fields[0]?;
    if !ours(&text(s, live(s, context, label, MEDIA)?)?) {
        return None;
    }
    let (index, _) = crate::wheel::power(s, context)?;
    let song = fields[1]?;
    let row = live(s, context, song, SONG)?;
    if live(s, context, index, crate::wheel::POWER_TEXT)? != widget
        || s.u32(row + 0x12c)? != TRACK_ON
    {
        return None;
    }
    let hint = UI.lock().unwrap_or_else(|e| e.into_inner()).hint?;
    let value = power_value(s, incoming, Some(hint))?;
    if text(s, widget)? != value {
        // Use the original copying setter. The caller still sends its
        // normal dirty notification and the temporary buffer stays local.
        s.call(0xb84d20, &[widget as u64, value.as_ptr() as u64])?;
    }
    Some(())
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
// Keep the title's own live glyph and localized tap label. The title
// draws both actions in its power row and handles device changes itself.
const ADD: &[u8] = b"   /   (Hold) Add to favorites";
const REMOVE: &[u8] = b"   /   (Hold) Remove from favorites";
fn power_label(current: &[u8], hint: Option<&[u8]>) -> Option<Vec<u8>> {
    // A different layout pass can receive the previous pass's decorated
    // label. Derive the base from the live row, independent of thread/slot.
    let current = current.strip_suffix(&[0])?;
    let mut original = current;
    while let Some(label) = original
        .strip_suffix(ADD)
        .or_else(|| original.strip_suffix(REMOVE))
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
    HINT_CONTEXT.store(if preview { context } else { 0 }, Ordering::Release);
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
    // The game publishes the station name before the carousel moves.
    // It owns MEDIA throughout, including while the radio is off.
    let label = live(s, context, fields[0]?, MEDIA)?;
    let preview = ours(&text(s, label)?);
    crate::wheel::focus(s, context, label, preview);
    if !preview {
        let _ = power_hint(s, context, false, None);
        return Some(());
    }
    let hint = if powered {
        UI.lock().unwrap_or_else(|e| e.into_inner()).hint
    } else {
        None
    };
    let _ = power_hint(s, context, true, hint);
    Some(())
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
    fn pending_tracks_keep_the_last_verb_without_rewriting_the_prompt() {
        let mut ui = Ui::default();
        let base = b"Turn Off\0";
        ui.update_hint(1, None);
        assert_eq!(ui.hint, Some(ADD));
        let add = power_label(base, ui.hint).unwrap();
        ui.update_hint(1, Some(false));
        ui.update_hint(2, None);
        assert_eq!(power_label(&add, ui.hint), None);
        ui.update_hint(2, Some(true));
        let remove = power_label(&add, ui.hint).unwrap();
        assert_eq!(remove, b"Turn Off   /   (Hold) Remove from favorites\0");
        for (serial, state) in [(3, None), (3, Some(true)), (4, None), (5, None)] {
            ui.update_hint(serial, state);
            assert_eq!(power_label(&remove, ui.hint), None);
        }
        ui.update_hint(5, Some(false));
        assert_eq!(power_label(&remove, ui.hint), Some(add));
        ui.update_hint(0, None);
        assert_eq!(ui.hint, None);
    }

    #[test]
    fn native_caption_drives_track_and_hint_without_writing_the_station_name() {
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
        let [label, song, artist] = fields;
        let info = Info {
            track_serial: 25,
            ..Info::default()
        };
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
        refresh(&s, context).unwrap();
        assert_eq!(text(&s, label).unwrap(), b"OFF\0");
        raw(label, b"\0");
        refresh(&s, context).unwrap();
        assert_eq!(text(&s, label).unwrap(), b"\0");
        raw(label, crate::service::utf8());
        raw(song, b"\0");
        raw(artist, b"\0");
        refresh(&s, context).unwrap();
        assert_eq!(text(&s, label).unwrap(), b"Deezer Radio\0");
        assert_eq!(text(&s, song).unwrap(), b"\0");
        assert_eq!(text(&s, artist).unwrap(), b"\0");
        WRITES.with(|w| assert!(!w.borrow().contains(&label)));
        publish(Some(info.clone()), on);
        refresh(&s, context).unwrap();
        assert_eq!(text(&s, song).unwrap(), b"\0");
        assert_eq!(format_action(&s, hint, incoming), None);
        native_power(true);
        put(song + 0x190, &0u64.to_le_bytes());
        // Only the hold action belongs to the mod. Song, artist and the
        // powered-off label stay under the script's control at all times.
        raw(song, b"Native track\0");
        raw(artist, b"Native artist\0");
        format_action(&s, hint, incoming).unwrap();
        assert_eq!(
            text(&s, hint).unwrap(),
            power_label(base, Some(ADD)).unwrap()
        );
        for flags in [on, 0, off, on] {
            publish(None, flags);
            refresh(&s, context).unwrap();
            assert_eq!(text(&s, song).unwrap(), b"Native track\0");
            assert_eq!(text(&s, artist).unwrap(), b"Native artist\0");
        }
        native_power(false);
        refresh(&s, context).unwrap();
        assert_eq!(s.u32(song + 0x198), Some(0x2ba428de));
        assert_eq!(text(&s, hint).unwrap(), base);
        raw(label, b"Worldwide FM\0");
        native_power(true);
        refresh(&s, context).unwrap();
        assert_eq!(text(&s, label).unwrap(), b"Worldwide FM\0");
        assert_eq!(text(&s, hint).unwrap(), base);
        WRITES.with(|w| assert!(w.borrow().iter().all(|&at| at == hint)));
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
