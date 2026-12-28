// SPDX-License-Identifier: GPL-3.0-or-later
use ::native::input::{PAD_A, PAD_B, PAD_X};

use std::sync::atomic::{AtomicU8, Ordering};
// Rico builds live keycaps in crates/rico/src/prompts.rs (KEY_CAPS).
// Read the actual radio power icon. Do not bind a second, independent key.
static POWER_KEY: AtomicU8 = AtomicU8::new(b'R');
fn key_for_picture(id: u32) -> Option<u8> {
    Some(match id {
        100..=108 => [0x20, 0x0d, 8, 0x1b, 9, 0xa0, 0xa2, 0xa4, 0x14][(id - 100) as usize],
        116..=119 => [0x26, 0x28, 0x25, 0x27][(id - 116) as usize],
        122..=147 => b'A' + (id - 122) as u8,
        148..=157 => b'0' + (id - 148) as u8,
        158..=169 => 0x70 + (id - 158) as u8,
        170..=175 => [0x24, 0x23, 0x2d, 0x2e, 0x21, 0x22][(id - 170) as usize],
        176..=186 => [
            0xdb, 0xdd, 0xbc, 0xbe, 0xbd, 0xbb, 0xba, 0xde, 0xbf, 0xdc, 0xc0,
        ][(id - 176) as usize],
        187..=196 => 0x60 + (id - 187) as u8,
        197..=201 => [0x6a, 0x6b, 0x6d, 0x6e, 0x6f][(id - 197) as usize],
        _ => return None,
    })
}
pub fn power_picture(id: u32) {
    if let Some(key) = key_for_picture(id) {
        POWER_KEY.store(key, Ordering::Relaxed);
    }
}
const KEYS: u32 = PAD_A | PAD_B | PAD_X;
const HOLD: u64 = 300_000_000;
const STALE: u64 = 250_000_000;

#[derive(Default)]
pub struct Input {
    previous: u32,
    keyboard: Option<u8>,
    injected: Option<(u8, u64)>,
    tap_until: u64,
    consumed: u32,
    active_at: Option<u64>,
    serial: u64,
    hold: Option<(u64, u64)>,
    pending: Option<(u32, u64, u64)>,
}

impl Input {
    pub fn disconnect_pad(&mut self) {
        if self.keyboard.is_none() && self.previous != 0 {
            self.hold = None;
            self.pending = None;
            self.tap_until = 0;
        }
        self.previous = 0;
        self.consumed = 0;
    }

    // Only the original press is offered to us, plus repeats and a paired
    // release. Inject a short tap through PengVIn after release, never a hold.
    pub fn key(&mut self, vk: u8, down: bool, repeat: bool, now: u64, focused: bool) -> bool {
        if let Some(key) = self.keyboard {
            if key != vk {
                return false;
            }
            if !down {
                self.keyboard = None;
                if self.ready(now, focused)
                    && self.finish_hold(now)
                    && crate::native::inject(vk, true)
                {
                    self.injected = Some((vk, now.saturating_add(65_000_000)));
                }
                self.hold = None;
            }
            return true;
        }
        if !down || repeat || vk != POWER_KEY.load(Ordering::Relaxed) || !self.ready(now, focused) {
            return false;
        }
        self.keyboard = Some(vk);
        self.hold = (self.previous == 0 && self.tap_until <= now && self.injected.is_none())
            .then_some((now, self.serial));
        self.pending = None;
        true
    }

    fn ready(&self, now: u64, focused: bool) -> bool {
        focused
            && self
                .active_at
                .is_some_and(|t| now.saturating_sub(t) <= STALE)
    }
    fn finish_hold(&mut self, now: u64) -> bool {
        let Some((start, track)) = self.hold.take() else {
            return false;
        };
        if now.saturating_sub(start) < HOLD {
            return true;
        }
        if track == self.serial && track != 0 {
            self.pending = Some((3, now, track))
        }
        false
    }
    fn release_injected(&mut self, now: u64) {
        if let Some((key, end)) = self.injected
            && now >= end
            && crate::native::inject(key, false)
        {
            self.injected = None;
        }
    }

    // Buttons already held when the wheel opens are never treated as fresh presses.
    // Once captured, swallow them through release even if B closes the wheel.
    pub fn pad(&mut self, buttons: u32, now: u64, focused: bool) -> u32 {
        let buttons = buttons & KEYS;
        let edge = buttons & !self.previous;
        self.previous = buttons;
        self.consumed &= buttons;
        if !self.ready(now, focused) {
            self.close();
            return self.consumed;
        }
        self.consumed |= edge;
        if self.keyboard.is_some() || self.injected.is_some() {
            if buttons != 0 {
                self.hold = None;
                self.pending = None;
            }
            return self.consumed;
        }
        // Span multiple input polls so the title sees one short press.
        if buttons != 0 {
            self.tap_until = 0;
        } else if self.finish_hold(now) {
            self.tap_until = now.saturating_add(65_000_000);
        }
        if buttons != PAD_A {
            self.hold = None;
        }
        if buttons.count_ones() > 1 {
            self.pending = None;
        } else if edge != 0 {
            match edge {
                PAD_X => self.pending = Some((2, now, self.serial)),
                PAD_B => self.pending = Some((1, now, self.serial)),
                PAD_A => self.hold = Some((now, self.serial)),
                _ => {}
            }
        }
        self.consumed
    }

    pub fn filter(&mut self, buttons: &mut u32, now: u64, focused: bool) -> u32 {
        let mask = self.pad(*buttons, now, focused);
        *buttons &= !mask;
        if now < self.tap_until {
            *buttons |= PAD_A;
        }
        mask
    }

    pub fn close(&mut self) {
        self.release_injected(u64::MAX);
        self.keyboard = None;
        self.tap_until = 0;
        self.active_at = None;
        self.hold = None;
        self.pending = None;
    }

    pub fn tick(&mut self, now: u64, active: bool, serial: Option<u64>) -> Option<(u32, u64)> {
        self.release_injected(now);
        if !active {
            self.close();
            return None;
        }
        if self
            .active_at
            .is_some_and(|t| now.saturating_sub(t) > STALE)
        {
            self.close();
        }
        self.active_at = Some(now);
        if let Some(serial) = serial {
            self.serial = serial;
        }
        if let Some((start, track)) = self.hold {
            if track != self.serial {
                self.hold = None;
            } else if now.saturating_sub(start) >= HOLD {
                self.hold = None;
                return (track != 0).then_some((3, track));
            }
        }
        self.pending.take().and_then(|(cmd, at, track)| {
            (now.saturating_sub(at) <= STALE && track == self.serial).then_some((cmd, track))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn commands_keep_the_backend_numbering() {
        assert_eq!(key_for_picture(139), Some(b'R'));
        assert_eq!(key_for_picture(128), Some(b'G'));
        assert_eq!(key_for_picture(30), None);
        let mut keyboard = Input::default();
        keyboard.tick(0, true, Some(12));
        assert!(!keyboard.key(b'G', true, false, 1, true));
        assert!(keyboard.key(b'R', true, false, 2, true));
        for n in 1..=4 {
            keyboard.disconnect_pad();
            assert!(keyboard.key(b'R', true, true, n * 200_000_000, true));
            assert_eq!(
                keyboard.tick(n * 200_000_000, true, Some(12)),
                (n == 2).then_some((3, 12))
            );
        }
        assert!(keyboard.key(b'R', false, false, 900_000_000, true));
        assert!(keyboard.injected.is_none());
        assert_eq!(keyboard.tick(910_000_000, true, Some(12)), None);
        let mut i = Input::default();
        i.tick(0, true, Some(1));
        for (key, cmd) in [(PAD_X, 2), (PAD_B, 1)] {
            assert_eq!(i.pad(key, 1, true), key);
            assert_eq!(i.tick(2, true, Some(1)), Some((cmd, 1)));
            assert_eq!(i.pad(key, 3, true), key);
            assert_eq!(i.tick(4, true, Some(1)), None);
            i.pad(0, 5, true);
        }
        assert_eq!(i.pad(PAD_A, 6, true), PAD_A);
        assert_eq!(i.tick(150_000_006, true, Some(1)), None);
        assert_eq!(i.tick(300_000_005, true, Some(1)), None);
        assert_eq!(i.tick(6 + HOLD, true, Some(1)), Some((3, 1)));
        assert_eq!(i.tick(7 + HOLD, true, Some(1)), None);
        let mut released = 0;
        i.filter(&mut released, 10 + HOLD, true);
        assert_eq!(released, 0, "holding A never toggles power");
        let mut down = PAD_A;
        assert_eq!(i.filter(&mut down, HOLD + 15, true), PAD_A);
        assert_eq!(down, 0);
        let mut up = 0;
        assert_eq!(i.filter(&mut up, HOLD + 100_000_000, true), 0);
        assert_eq!(up, PAD_A, "short tap reaches native radio power");
        let mut end = 0;
        i.filter(&mut end, HOLD + 180_000_000, true);
        assert_eq!(end, 0);
        assert_eq!(i.tick(HOLD + 180_000_000, true, Some(1)), None);
        i.pad(PAD_A, HOLD + 181_000_000, true);
        i.tick(HOLD + 190_000_000, false, Some(1));
        i.filter(&mut end, HOLD + 200_000_000, true);
        assert_eq!(end, 0, "no delayed A after leaving the wheel");
    }
    #[test]
    fn release_at_300_ms_favourites_once_even_between_ticks() {
        for (elapsed, favourite) in [(299_999_999, false), (300_000_000, true)] {
            let mut input = Input::default();
            input.tick(0, true, Some(9));
            input.pad(PAD_A, 0, true);
            assert_eq!(input.tick(200_000_000, true, Some(9)), None);
            let mut buttons = 0;
            input.filter(&mut buttons, elapsed, true);
            assert_eq!(buttons, if favourite { 0 } else { PAD_A });
            assert_eq!(
                input.tick(310_000_000, true, Some(9)),
                favourite.then_some((3, 9))
            );
            assert_eq!(input.tick(320_000_000, true, Some(9)), None);
        }
    }

    #[test]
    fn queued_commands_are_bounded_and_stale_or_unfocused_ones_are_discarded() {
        let mut i = Input::default();
        assert_eq!(i.pad(PAD_X, 1, true), 0);
        assert_eq!(i.tick(2, true, Some(1)), None);
        i.pad(0, 3, true);
        assert_eq!(i.pad(PAD_B | PAD_X, 4, true), PAD_B | PAD_X);
        assert_eq!(i.tick(5, true, Some(1)), None);
        i.pad(0, 6, true);
        i.pad(PAD_A, 7, true);
        i.tick(8, true, Some(2));
        assert!(i.hold.is_none());
        i.pad(PAD_X, 9, true);
        assert_eq!(i.tick(STALE + 10, true, Some(2)), None);
        assert_eq!(i.pad(PAD_X, STALE + 11, false), PAD_X);
        assert_eq!(i.pad(0, STALE + 12, false), 0);
    }
}
