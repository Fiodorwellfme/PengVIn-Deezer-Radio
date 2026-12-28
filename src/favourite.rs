// SPDX-License-Identifier: GPL-3.0-or-later
use ::native::{Host, LogLevel};
use std::{
    ffi::{CStr, c_char},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc::{SyncSender, sync_channel},
    },
    thread::JoinHandle,
};

struct Job {
    owner: std::ffi::CString,
    id: std::ffi::CString,
    serial: u64,
    toggle: bool,
}
struct Worker {
    sender: SyncSender<Job>,
    thread: JoinHandle<()>,
}
static WORKER: Mutex<Option<Worker>> = Mutex::new(None);
// The serial includes the MPRIS owner. Never show a late answer on another song.
#[derive(Default)]
struct Lookup {
    answer: AtomicU64,
    pending: AtomicU64,
}
static LOOKUP: Lookup = Lookup {
    answer: AtomicU64::new(0),
    pending: AtomicU64::new(0),
};

impl Lookup {
    fn saved(&self, serial: u64) -> Option<bool> {
        let value = self.answer.load(Ordering::Acquire);
        (serial != 0 && value >> 1 == serial).then_some(value & 1 != 0)
    }

    fn needs_read(&self, serial: u64) -> bool {
        serial != 0
            && self.pending.load(Ordering::Acquire) != serial
            && self.saved(serial).is_none()
    }

    fn finish(&self, serial: u64, toggle: bool, result: i32) {
        // A failed inspection says nothing about a previously verified state.
        // An unconfirmed press might have changed it. Re-read, never re-press.
        match result {
            0 | 1 => self
                .answer
                .store(serial << 1 | result as u64, Ordering::Release),
            _ if toggle => self.answer.store(0, Ordering::Release),
            _ => {}
        }
        self.clear_pending(serial);
    }

    fn clear_pending(&self, serial: u64) {
        let _ = self
            .pending
            .compare_exchange(serial, 0, Ordering::Release, Ordering::Relaxed);
    }
}

pub fn saved(serial: u64) -> Option<bool> {
    LOOKUP.saved(serial)
}

#[unsafe(no_mangle)]
extern "C" fn deezer_favourite_needs_read(serial: u64) -> bool {
    LOOKUP.needs_read(serial)
}

unsafe extern "C" {
    fn deezer_favourite(owner: *const c_char, id: *const c_char, toggle: i32) -> i32;
}

fn run(host: &Host, job: Job) {
    let result =
        unsafe { deezer_favourite(job.owner.as_ptr(), job.id.as_ptr(), i32::from(job.toggle)) };
    LOOKUP.finish(job.serial, job.toggle, result);
    if job.toggle {
        match result {
            1 => host.log(LogLevel::Info, "Deezer Radio: favourite added"),
            0 => host.log(LogLevel::Info, "Deezer Radio: favourite removed"),
            -2 => host.log(
                LogLevel::Info,
                "Deezer Radio: track changed, favourite cancelled",
            ),
            _ => host.log(
                LogLevel::Warn,
                "Deezer Radio: could not confirm the change to Favourite tracks",
            ),
        }
    }
}

// One sleeping worker serializes AT-SPI checks and presses without blocking audio.
pub unsafe extern "C" fn request(
    owner: *const c_char,
    id: *const c_char,
    serial: u64,
    toggle: u32,
) {
    let _ = std::panic::catch_unwind(|| {
        let Some(api) = crate::native::host() else {
            return;
        };
        let Some(host) = (unsafe { Host::from_raw(api) }) else {
            return;
        };
        let (Ok(owner), Ok(id)) = (
            unsafe { CStr::from_ptr(owner) }.to_str(),
            unsafe { CStr::from_ptr(id) }.to_str(),
        ) else {
            return;
        };
        if serial == 0
            || !owner.starts_with(':')
            || !id.starts_with("/org/node/mediaplayer/deezer/track/t")
        {
            return;
        }
        let mut slot = WORKER.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            let (sender, receiver) = sync_channel(2);
            let thread = std::thread::Builder::new()
                .name("deezer-favourite".into())
                .spawn(move || {
                    while let Ok(job) = receiver.recv() {
                        run(&host, job);
                    }
                });
            let Ok(thread) = thread else {
                host.log(LogLevel::Warn, "Deezer Radio: favourite worker unavailable");
                return;
            };
            *slot = Some(Worker { sender, thread });
        }
        if let Some(worker) = slot.as_ref() {
            let job = Job {
                owner: std::ffi::CString::new(owner).unwrap(),
                id: std::ffi::CString::new(id).unwrap(),
                serial,
                toggle: toggle != 0,
            };
            LOOKUP.pending.store(serial, Ordering::Release);
            if worker.sender.try_send(job).is_err() {
                LOOKUP.clear_pending(serial);
                if toggle != 0 {
                    host.log(LogLevel::Warn, "Deezer Radio: favourite worker busy");
                }
            }
        }
    });
}

pub fn shutdown() {
    if let Some(worker) = WORKER.lock().unwrap_or_else(|e| e.into_inner()).take() {
        drop(worker.sender);
        let _ = worker.thread.join();
        LOOKUP.answer.store(0, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_retry_unanswered_reads_for_the_current_track() {
        let state = Lookup::default();
        assert!(!state.needs_read(0));
        state.finish(1, false, 1);
        state.finish(1, false, -1);
        assert_eq!(state.saved(1), Some(true));
        assert_eq!(state.saved(2), None);
        state.pending.store(3, Ordering::Release);
        state.finish(2, false, -2);
        assert!(
            !state.needs_read(3),
            "late completion cannot clear a newer request"
        );
        state.finish(3, false, -1);
        assert!(state.needs_read(3));
        state.finish(3, false, 0);
        assert_eq!(state.saved(3), Some(false));
        assert!(!state.needs_read(3));
        state.finish(3, true, -1);
        assert!(state.needs_read(3));
        assert_eq!(state.saved(3), None);
    }
}
