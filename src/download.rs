// SPDX-License-Identifier: GPL-3.0-or-later
//! Cover art downloads. PengVIn keeps the game process off the network, so the backend's https
//! covers are fetched by `curl`, started through PengVIn's programs helper with the network
//! (`network = true` in mod.toml). The backend has already checked each URL against its cover
//! hosts before it gets here.
use native::{
    HostApi, LogLevel, Utf8,
    programs::{ProgramRun, ProgramStarted},
};
use std::{
    ffi::{CStr, c_char, c_int, c_void},
    fs::File,
    io::Read,
    os::fd::{AsRawFd, FromRawFd},
    sync::atomic::{AtomicBool, Ordering},
};

/// `deezer_fetch_fn` (include/deezer_radio.h).
pub(crate) type FetchFn = unsafe extern "C" fn(
    *const c_char,
    *mut u8,
    usize,
    Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
    *mut c_void,
) -> usize;

/// How often a download waiting on curl checks whether it is still wanted.
const POLL_MS: c_int = 100;

#[repr(C)]
struct PollFd {
    fd: c_int,
    events: i16,
    revents: i16,
}
const POLLIN: i16 = 1;
unsafe extern "C" {
    fn poll(fds: *mut PollFd, count: std::ffi::c_ulong, timeout: c_int) -> c_int;
}

/// `ENOSYS`: this PengVIn has no programs helper, so the backend may try on its own.
const ENOSYS: i32 = 38;
const ENOENT: i32 = 2;
static WARNED: AtomicBool = AtomicBool::new(false);

/// The `curl` command for one cover: https only, no redirects, bounded in time and size.
pub(crate) fn command(url: &str, capacity: usize) -> Vec<String> {
    [
        "curl",
        "--disable",
        "--silent",
        "--fail",
        "--proto",
        "=https",
        "--max-redirs",
        "0",
        "--globoff",
        "--max-time",
        "8",
        "--max-filesize",
        &capacity.to_string(),
        "--url",
        url,
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

fn warn(api: &HostApi, message: &str) {
    if !WARNED.swap(true, Ordering::Relaxed) {
        let text = format!("Deezer Radio: {message}");
        unsafe {
            (api.log)(
                api.ctx,
                LogLevel::Warn as u8,
                Utf8 {
                    data: text.as_ptr(),
                    len: text.len(),
                },
            )
        };
    }
}

/// Reads `output` to its end into `out`; `None` if it holds more than `out`, or once `cancelled`
/// says so: it waits for data in steps of [`POLL_MS`] and asks in between. Returning drops the
/// pipe, which ends curl.
pub(crate) fn read_all(
    mut output: File,
    out: &mut [u8],
    cancelled: impl Fn() -> bool,
) -> Option<usize> {
    let mut n = 0;
    loop {
        if cancelled() {
            return None;
        }
        let mut wait = PollFd {
            fd: output.as_raw_fd(),
            events: POLLIN,
            revents: 0,
        };
        // SAFETY: one valid descriptor, borrowed for the call.
        match unsafe { poll(&mut wait, 1, POLL_MS) } {
            0 => continue,
            r if r < 0 => {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return None;
            }
            // Data, the end, or an error: a read below says which, without waiting.
            _ => {}
        }
        if n == out.len() {
            // One more byte means the cover is too large.
            let mut probe = [0u8; 1];
            return match output.read(&mut probe) {
                Ok(0) => Some(n),
                _ => None,
            };
        }
        match output.read(&mut out[n..]) {
            Ok(0) => return Some(n),
            Ok(read) => n += read,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
}

/// `deezer_fetch_fn`, called on the backend's artwork thread.
pub(crate) unsafe extern "C" fn fetch(
    url: *const c_char,
    out: *mut u8,
    capacity: usize,
    cancelled: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
    context: *mut c_void,
) -> usize {
    let Some(api) = crate::native::host() else {
        return usize::MAX;
    };
    if url.is_null() || out.is_null() {
        return 0;
    }
    let Ok(url) = unsafe { CStr::from_ptr(url) }.to_str() else {
        return 0;
    };
    let args = command(url, capacity);
    let Ok(args) = args
        .iter()
        .map(|a| std::ffi::CString::new(a.as_str()))
        .collect::<Result<Vec<_>, _>>()
    else {
        return 0;
    };
    let argv: Vec<*const c_char> = args.iter().map(|a| a.as_ptr()).collect();
    let run = ProgramRun {
        size: size_of::<ProgramRun>() as u32,
        argc: argv.len() as u32,
        argv: argv.as_ptr(),
        input: -1,
        extra: 0,
        flags: ProgramRun::NETWORK,
    };
    let mut started = ProgramStarted {
        size: size_of::<ProgramStarted>() as u32,
        pid: 0,
        output: -1,
        errors: -1,
        extra: [-1; 8],
    };
    // SAFETY: `run` and the strings it points at outlive the call; the host fills `started`.
    match unsafe { (api.programs.run)(api.programs.ctx, &run, &mut started) } {
        0 => {}
        ENOSYS => return usize::MAX,
        ENOENT => {
            warn(api, "cover art needs curl installed (it is not on PATH)");
            return 0;
        }
        errno => {
            warn(
                api,
                &format!("cover art download unavailable (error {errno})"),
            );
            return 0;
        }
    }
    // SAFETY: on success the host hands over these descriptors, owned by no one else. Closing the
    // error output at once is fine: curl --silent writes nothing there.
    let output = unsafe { File::from_raw_fd(started.output) };
    drop(unsafe { File::from_raw_fd(started.errors) });
    // SAFETY: the backend lends `capacity` writable bytes for the call.
    let out = unsafe { std::slice::from_raw_parts_mut(out, capacity) };
    // SAFETY: the backend's check, valid with its context for the call.
    let cancelled = || cancelled.is_some_and(|f| unsafe { f(context) } != 0);
    read_all(output, out, cancelled).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curl_is_limited_to_https_without_redirects_and_bounded() {
        let c = command("https://cdn-images.dzcdn.net/images/cover/x", 4096);
        let at = |flag: &str| c.iter().position(|a| a == flag).map(|i| c[i + 1].as_str());
        assert_eq!(c[0], "curl");
        assert_eq!(at("--proto"), Some("=https"));
        assert_eq!(at("--max-redirs"), Some("0"));
        assert_eq!(at("--max-filesize"), Some("4096"));
        assert_eq!(at("--max-time"), Some("8"));
        // The URL is an option's value, so a URL can never be read as an option.
        assert_eq!(
            at("--url"),
            Some("https://cdn-images.dzcdn.net/images/cover/x")
        );
        assert_eq!(
            c.last().map(String::as_str),
            Some("https://cdn-images.dzcdn.net/images/cover/x")
        );
    }

    /// A pipe holding `bytes`, its writing end kept open by the caller when `keep` is set.
    fn pipe(bytes: &[u8], keep: bool) -> (File, Option<std::io::PipeWriter>) {
        use std::io::Write;
        let (reader, mut writer) = std::io::pipe().unwrap();
        writer.write_all(bytes).unwrap();
        (
            File::from(std::os::fd::OwnedFd::from(reader)),
            keep.then_some(writer),
        )
    }

    #[test]
    fn output_is_read_whole_and_refused_when_too_large() {
        let mut out = [0u8; 4];
        assert_eq!(read_all(pipe(b"abc", false).0, &mut out, || false), Some(3));
        assert_eq!(&out[..3], b"abc");
        assert_eq!(
            read_all(pipe(b"abcd", false).0, &mut out, || false),
            Some(4)
        );
        assert_eq!(read_all(pipe(b"abcde", false).0, &mut out, || false), None);
    }

    #[test]
    fn a_stalled_download_gives_up_soon_after_it_is_cancelled() {
        // curl still running, its output open and silent: only cancelling ends the read.
        let (output, _curl) = pipe(b"ab", true);
        let began = std::time::Instant::now();
        let cancel_at = began + std::time::Duration::from_millis(150);
        let mut out = [0u8; 16];
        assert_eq!(
            read_all(output, &mut out, || std::time::Instant::now() >= cancel_at),
            None
        );
        assert!(
            began.elapsed() < std::time::Duration::from_millis(150 + 2 * POLL_MS as u64),
            "{:?}",
            began.elapsed()
        );
    }

    #[test]
    fn urls_are_not_globbed() {
        assert!(
            command("https://cdn-images.dzcdn.net/images/cover/[1-9999]", 1)
                .iter()
                .any(|a| a == "--globoff")
        );
    }
}
