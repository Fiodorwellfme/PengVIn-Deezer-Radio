// SPDX-License-Identifier: GPL-3.0-or-later
//! Resolve the private radio ID before the wheel formats the station name.
use crate::{
    SERVICES, Services,
    title::{HOOK_GATE, STATION_KEY},
};
use pengvin_mod::{Install, Regs};
use std::sync::OnceLock;

// The audio registry and the station display table are separate. The script
// asks the latter for a 24-byte record before localizing its label. A miss
// returns the generic missing-label key, losing the station identity.
pub(crate) const DISPLAY: usize = 0x4c07e20;
pub(crate) const DISPLAY_CODE: &[u8] = &[
    0x48, 0x8b, 0x05, 0xd1, 0x4f, 0xf5, 0x05, // load radio manager
    0x49, 0x89, 0xd1, 0x0f, 0xb7, 0x50, 0x10, // output and entry count
    0x41, 0x89, 0xc8, 0x48, 0x8b, 0x48, 0x08, // ID and entries
    0xe9, 0x36, 0xab, 0x85, 0xfd, // native lookup at 0x2462970
];
#[repr(C)]
struct DisplayRow {
    station: u32,
    label: u32,
    artwork: u64,
    flags: u32,
    padding: u32,
}
#[repr(C)]
struct DisplayTable {
    reserved: u64,
    rows: &'static DisplayRow,
    count: u16,
}
const fn row(artwork: u64) -> DisplayRow {
    DisplayRow {
        station: STATION_KEY,
        label: STATION_KEY,
        artwork,
        flags: 0,
        padding: 0,
    }
}
const fn table(rows: &'static DisplayRow) -> DisplayTable {
    DisplayTable {
        reserved: 0,
        rows,
        count: 1,
    }
}
// A temporarily unavailable texture allocator must not suppress the station
// or its caption. Each native lookup sees a complete immutable record.
static PENDING: DisplayTable = table(&row(0));
static DEEZER: OnceLock<DisplayTable> = OnceLock::new();
pub fn image_key() -> Option<u64> {
    DEEZER.get().map(|t| t.rows.artwork)
}
pub fn register_image(key: u64) {
    static ROW: OnceLock<DisplayRow> = OnceLock::new();
    DEEZER.get_or_init(|| table(ROW.get_or_init(|| row(key))));
}
// At +7 the title has loaded the manager into RAX. The remaining code
// only reads the table at +8 and count at +16. Redirect just this one
// lookup to immutable storage without touching the shared registry.
unsafe extern "win64" fn display_table(regs: *mut pengvin_mod::Regs) {
    let regs = unsafe { &mut *regs };
    if regs.rcx as u32 == STATION_KEY {
        regs.rax = std::ptr::from_ref(DEEZER.get().unwrap_or(&PENDING)) as u64;
    }
}
// The localized plain-text object in this title has a vtable and a
// NUL-terminated UTF-8 string. Its getter copies the pointer into the
// native text value. Both the object and string must outlive the wheel.
pub(crate) const PLAIN_TEXT: usize = 0x6501a20;
pub(crate) const GET_TEXT: usize = 0x3756770;
pub(crate) const GET_TEXT_CODE: &[u8] = &[
    0x48, 0x8b, 0x41, 0x08, 0xc5, 0xf8, 0x57, 0xc0, 0x49, 0x89, 0x40, 0x18,
];
#[repr(C)]
pub(crate) struct Text {
    pub vtable: usize,
    pub text: usize,
}
static LABEL: OnceLock<Text> = OnceLock::new();
pub fn validate(s: &Services) -> bool {
    s.matches(DISPLAY, DISPLAY_CODE)
        && s.ptr(s.host.base + PLAIN_TEXT + 8) == Some(s.host.base + GET_TEXT)
        && s.matches(GET_TEXT, GET_TEXT_CODE)
}
pub fn stage(s: &Services, install: &mut Install) -> bool {
    // The host checks the call destination before installing either hook.
    unsafe {
        install.entry(
            s.host.base + DISPLAY + 7,
            &DISPLAY_CODE[7..14],
            display_table,
            Some(&HOOK_GATE),
        ) && install.call(
            s.host.base + 0x3758453,
            s.host.base + 0x4ffe10,
            localized_name,
            Some(&HOOK_GATE),
            true,
        )
    }
}
unsafe extern "win64" fn localized_name(regs: *mut Regs) {
    let regs = unsafe { &mut *regs };
    // Zero lets the game handle every other key with its own dictionary.
    regs.rax = if regs.rdx as u32 == STATION_KEY
        && let Some(s) = SERVICES.get()
    {
        let label = LABEL.get_or_init(|| Text {
            vtable: s.host.base + PLAIN_TEXT,
            text: crate::service::utf8().as_ptr() as usize,
        });
        std::ptr::from_ref(label) as u64
    } else {
        crate::track::localized(regs.rdx as u32)
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_our_lookup_uses_the_private_display_row() {
        assert_eq!(std::mem::size_of::<DisplayRow>(), 24);
        assert_eq!(std::mem::offset_of!(DisplayTable, rows), 8);
        assert_eq!(std::mem::offset_of!(DisplayTable, count), 16);
        assert_eq!(std::mem::offset_of!(Text, text), 8);
        let mut r: Regs = unsafe { std::mem::zeroed() };
        r.rax = 123;
        r.rdx = crate::title::WKTT_KEY as u64;
        r.rcx = r.rdx;
        unsafe { display_table(&mut r) };
        assert_eq!(r.rax, 123);
        unsafe { localized_name(&mut r) };
        assert_eq!(r.rax, 0);
        assert_eq!(PENDING.rows.label, STATION_KEY);
        assert_eq!(PENDING.rows.artwork, 0);
        let key = 0x5056545800000001;
        register_image(key);
        let table = DEEZER.get().unwrap();
        assert_eq!(table.rows.artwork, key);
        r.rcx = STATION_KEY as u64;
        unsafe { display_table(&mut r) };
        assert_eq!(r.rax, std::ptr::from_ref(table) as u64);
        assert_eq!(table.count, 1);
        assert_eq!(table.rows.station, STATION_KEY);
        assert_eq!(table.rows.label, STATION_KEY);
        assert_eq!(r.rdx, crate::title::WKTT_KEY as u64);
    }
}
