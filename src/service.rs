// SPDX-License-Identifier: GPL-3.0-or-later
//! The single station label shown in the title's radio wheel.
static NAME: &[u8] = b"Deezer Radio\0";
/// The station name, NUL-terminated UTF-8.
pub fn utf8() -> &'static [u8] {
    NAME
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
        assert!(is_station_name(b"deezer radio\0"));
        assert!(!is_station_name(b"WKTT\0") && !is_station_name(b"Spotify\0"));
    }
}
