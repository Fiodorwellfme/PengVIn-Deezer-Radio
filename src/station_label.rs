// SPDX-License-Identifier: GPL-3.0-or-later
// Use the title's localized text object contract, as in NativeMetadata.h. Only
// our private key is redirected; WKTT and every other label keep their objects.
use crate::{
    SERVICES, Services,
    title::{STATION_KEY, WKTT_KEY},
};
use pengvin_mod::{Install, hooks::RegsEx};
use std::{
    cell::RefCell,
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
};
const LOOKUP: usize = 0x4ffe10;
const SIGNATURE: &[u8] = &[
    0x56, 0x48, 0x83, 0xec, 0x20, 0x89, 0xc8, 0xf7, 0xd0, 0xa9, 0xff, 0xff, 0x3f, 0,
];
// Whether this nested lookup is for our station.
thread_local! { static REQUESTS: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) }; }
// The title's text object: its vtable and its text. The text follows the station's current
// name (crate::service), in the encoding of the title's own WKTT object.
#[repr(C)]
struct Text {
    vtable: usize,
    text: AtomicUsize,
}
struct Label {
    text: Text,
    utf16: bool,
}
static LABEL: OnceLock<Label> = OnceLock::new();
fn name(utf16: bool) -> usize {
    if utf16 {
        crate::service::utf16_ptr() as usize
    } else {
        crate::service::utf8().as_ptr() as usize
    }
}
pub fn validate(s: &Services) -> bool {
    s.matches(LOOKUP, SIGNATURE)
}
pub fn stage(s: &Services, install: &mut Install) -> bool {
    unsafe {
        install.entry_ex(
            s.host.base + LOOKUP,
            &SIGNATURE[..5],
            Some(before),
            Some(after),
            None,
        )
    }
}
unsafe extern "win64" fn before(regs: *mut RegsEx) {
    let regs = unsafe { &mut *regs };
    let which = u8::from(regs.rdx as u32 == STATION_KEY);
    REQUESTS.with(|requests| requests.borrow_mut().push(which));
    if which != 0 {
        regs.rdx = WKTT_KEY as u64;
    }
}
unsafe extern "win64" fn after(regs: *mut RegsEx) {
    let which = REQUESTS.with(|requests| requests.borrow_mut().pop().unwrap_or(0));
    if which == 0 {
        return;
    }
    let Some(s) = SERVICES.get() else {
        return;
    };
    let regs = unsafe { &mut *regs };
    if let Some(label) = label(s, regs.rax as usize) {
        regs.rax = label as *const Text as u64;
    }
}
fn label(s: &Services, object: usize) -> Option<&'static Text> {
    let label = match LABEL.get() {
        Some(label) => label,
        None => {
            let (vtable, utf16) = make_label(s, object)?;
            LABEL.get_or_init(|| Label {
                text: Text {
                    vtable,
                    text: AtomicUsize::new(name(utf16)),
                },
                utf16,
            })
        }
    };
    // Each lookup reads the current station name: the player may have changed.
    label.text.text.store(name(label.utf16), Ordering::Relaxed);
    Some(&label.text)
}
/// The title's text object vtable, and whether its text is UTF-16.
fn make_label(s: &Services, object: usize) -> Option<(usize, bool)> {
    let vtable = s.ptr(object)?;
    let end = s.host.base.checked_add(s.host.image_size as usize)?;
    if !(s.host.base..end.checked_sub(16)?).contains(&vtable) {
        return None;
    }
    let getter = s.ptr(vtable + 8)?;
    if !(s.host.base..end).contains(&getter) {
        return None;
    }
    let text = s.ptr(object + 8)?;
    // WKTT's localized values are known for this title build. Match the
    // complete value rather than guessing UTF-16 from the second byte (which
    // misidentifies Chinese UTF-16 as UTF-8).
    const NAMES: &[&str] = &[
        "WKTT",
        "NSLV",
        "WKTT (Sabemos la verdad)",
        "~fo|FontName=$font7~WKTT~fo~",
        "洞若观火",
        "真相大揭秘",
    ];
    let mut utf8 = Vec::new();
    for i in 0..128 {
        let b = s.u8(text + i)?;
        if b == 0 {
            break;
        }
        utf8.push(b);
    }
    let utf16 = if NAMES.iter().any(|name| name.as_bytes() == utf8) {
        false
    } else {
        let mut utf16 = Vec::new();
        for i in 0..128 {
            let word = s.u16(text + i * 2)?;
            if word == 0 {
                break;
            }
            utf16.push(word);
        }
        let decoded = String::from_utf16(&utf16).ok()?;
        if !NAMES.contains(&decoded.as_str()) {
            return None;
        }
        true
    };
    Some((vtable, utf16))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn station_text_preserves_the_titles_utf8_or_utf16_object_contract() {
        let s = crate::tests::registry_services();
        let object = s.host.base + 0x1000;
        let vtable = s.host.base + 0x2000;
        let source = s.host.base + 0x3000;
        crate::tests::put(object, &(vtable as u64).to_le_bytes());
        crate::tests::put(object + 8, &(source as u64).to_le_bytes());
        crate::tests::put(vtable + 8, &((s.host.base + 0x4000) as u64).to_le_bytes());
        for name in ["WKTT", "真相大揭秘"] {
            let bytes = format!("{name}\0").into_bytes();
            crate::tests::put(source, &bytes);
            assert_eq!(make_label(&s, object), Some((vtable, false)));
            let bytes: Vec<u8> = name
                .encode_utf16()
                .chain([0])
                .flat_map(u16::to_le_bytes)
                .collect();
            crate::tests::put(source, &bytes);
            assert_eq!(make_label(&s, object), Some((vtable, true)));
        }
        crate::tests::put(object, &0u64.to_le_bytes());
        assert!(make_label(&s, object).is_none());
    }
    #[test]
    fn stock_labels_are_never_rewritten_and_nested_requests_keep_their_identity() {
        let mut registers: RegsEx = unsafe { std::mem::zeroed() };
        registers.rdx = WKTT_KEY as u64;
        unsafe {
            before(&mut registers);
        }
        assert_eq!(registers.rdx, WKTT_KEY as u64);
        registers.rdx = STATION_KEY as u64;
        unsafe {
            before(&mut registers);
        }
        assert_eq!(registers.rdx, WKTT_KEY as u64);
        REQUESTS.with(|requests| assert_eq!(*requests.borrow(), vec![0, 1]));
        REQUESTS.with(|requests| {
            requests.borrow_mut().pop();
        });
        registers.rax = 1234;
        unsafe {
            after(&mut registers);
        }
        assert_eq!(registers.rax, 1234);
    }
}
