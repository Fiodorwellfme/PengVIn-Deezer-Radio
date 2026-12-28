// SPDX-License-Identifier: GPL-3.0-or-later
use ::native::{Host, LogLevel};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

unsafe extern "C" {
    fn deezer_prepare(can_launch: i32) -> i32;
    fn deezer_radio_startup_pause() -> i32;
}

static FINISHED: AtomicBool = AtomicBool::new(false);

// Once script ticks begin, the playback policy owns transport exclusively.
pub fn handoff() {
    FINISHED.store(true, Ordering::Release);
}

const APP: &[&str] = &[
    "flatpak",
    "run",
    "--a11y-bus",
    "--unset-env=NO_AT_BRIDGE",
    "--env=GNOME_ACCESSIBILITY=1",
    "--env=AT_SPI_BUS_ADDRESS=unix:path=/run/flatpak/at-spi-bus",
    "--env=ACCESSIBILITY_ENABLED=1",
    "--talk-name=org.a11y.Bus",
    "dev.aunetx.deezer",
    "--force-renderer-accessibility",
];

// Before asking a running player to quit, verify that this host can
// actually start Flatpak and locate the matching installation.
fn installed(host: &Host) -> bool {
    let Ok(probe) = host.programs().start(
        &["flatpak", "info", "--show-ref", "dev.aunetx.deezer"],
        None,
        0,
        true,
    ) else {
        return false;
    };
    let start = Instant::now();
    let mut output = [0; 256];
    crate::download::read_all(probe.output, &mut output, || {
        FINISHED.load(Ordering::Acquire) || start.elapsed() >= Duration::from_secs(2)
    })
    .is_some_and(|n| output[..n].starts_with(b"app/dev.aunetx.deezer/"))
}

pub fn prepare(host: &Host) {
    // Ask the user's service manager to own the app so it keeps the normal
    // desktop environment and survives the title and its program helper.
    let managed = Path::new("/usr/bin/systemd-run").exists()
        && std::env::var_os("XDG_RUNTIME_DIR")
            .is_some_and(|p| Path::new(&p).join("systemd/private").exists());
    let mut args = Vec::new();
    if managed {
        args.extend([
            "systemd-run",
            "--user",
            "--collect",
            "--quiet",
            "--service-type=exec",
            "--",
        ]);
    }
    args.extend_from_slice(APP);
    let result = unsafe { deezer_prepare(i32::from(installed(host))) };
    if result == 0 {
        return;
    }
    if result < 0 {
        host.log(
            LogLevel::Warn,
            "Deezer Radio: could not verify Deezer accessibility, leaving the player alone",
        );
        return;
    }
    if result != 2 && FINISHED.load(Ordering::Acquire) {
        return;
    }
    let Ok(_launcher) = host.programs().start(&args, None, 0, true) else {
        host.log(
            LogLevel::Warn,
            "Deezer Radio: could not start the Deezer Flatpak",
        );
        return;
    };
    host.log(
        LogLevel::Info,
        match result {
            2 => "Deezer Radio: restarting Deezer with accessibility",
            3 => "Deezer Radio: starting Deezer, desktop accessibility bus unavailable",
            _ => "Deezer Radio: starting Deezer with accessibility",
        },
    );
    let start = Instant::now();
    while !FINISHED.load(Ordering::Acquire) && start.elapsed() < Duration::from_secs(20) {
        std::thread::sleep(Duration::from_millis(250));
        if FINISHED.load(Ordering::Acquire) {
            break;
        }
        if unsafe { deezer_radio_startup_pause() } > 0 {
            return;
        }
    }
    if !FINISHED.load(Ordering::Acquire) {
        host.log(
            LogLevel::Warn,
            "Deezer Radio: player not ready after launch, continuing to watch MPRIS",
        );
    }
}
