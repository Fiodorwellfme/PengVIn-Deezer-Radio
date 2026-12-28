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
static ANSWER: AtomicU64 = AtomicU64::new(0);

pub fn saved(serial: u64) -> Option<bool> {
    let value = ANSWER.load(Ordering::Acquire);
    (serial != 0 && value >> 1 == serial).then_some(value & 1 != 0)
}

unsafe extern "C" {
    fn deezer_favourite(owner: *const c_char, id: *const c_char, toggle: i32) -> i32;
}

fn run(host: &Host, job: Job) {
    let result =
        unsafe { deezer_favourite(job.owner.as_ptr(), job.id.as_ptr(), i32::from(job.toggle)) };
    let answer = match result {
        1 => job.serial << 1 | 1,
        0 => job.serial << 1,
        _ => 0,
    };
    ANSWER.store(answer, Ordering::Release);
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
            if worker.sender.try_send(job).is_err() && toggle != 0 {
                host.log(LogLevel::Warn, "Deezer Radio: favourite worker busy");
            }
        }
    });
}

pub fn shutdown() {
    if let Some(worker) = WORKER.lock().unwrap_or_else(|e| e.into_inner()).take() {
        drop(worker.sender);
        let _ = worker.thread.join();
    }
}
