// SPDX-License-Identifier: GPL-3.0-or-later
//! The single station label shown in the title's radio wheel.
static NAME: &[u8] = b"Deezer Radio\0";
static WIDE: [u16; 13] = {
    let mut text = [0; 13];
    let mut i = 0;
    while i < text.len() {
        text[i] = NAME[i] as u16;
        i += 1;
    }
    text
};
/// The station name, NUL-terminated UTF-8.
pub fn utf8() -> &'static [u8] {
    NAME
}
/// The station name, NUL-terminated UTF-16, for title text objects that hold UTF-16.
pub fn utf16_ptr() -> *const u16 {
    WIDE.as_ptr()
}
/// Whether a widget's NUL-terminated text is one of this station's names.
pub fn is_station_name(text: &[u8]) -> bool {
    text.strip_suffix(&[0])
        .is_some_and(|t| t.eq_ignore_ascii_case(b"Deezer Radio"))
}

#[cfg(test)]
pub(crate) static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn station_name_is_fixed_and_service_updates_do_not_change_it() {
        assert_eq!(utf8(), b"Deezer Radio\0");
        let utf16 = unsafe { std::slice::from_raw_parts(utf16_ptr(), 13) };
        assert_eq!(String::from_utf16(&utf16[..12]).unwrap(), "Deezer Radio");
        assert_eq!(utf16[12], 0);
        assert!(is_station_name(b"deezer radio\0"));
        assert!(!is_station_name(b"WKTT\0") && !is_station_name(b"Spotify\0"));
    }
}
