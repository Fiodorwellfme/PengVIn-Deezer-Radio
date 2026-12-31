// SPDX-License-Identifier: GPL-3.0-or-later
mod audio;
mod backend;
mod desktop;
mod download;
mod exit;
mod favourite;
mod input;
mod library;
mod metadata;
mod native;
mod phone;
mod phone_view;
mod receiver;
mod service;
mod station_label;
mod title;
mod track;
mod wheel;
use backend::*;
use pengvin_mod::{
    Host, Install,
    session::{HostExt, InputExt, Listeners, NativesExt, Session},
};
use std::{
    ffi::{CStr, CString, c_char},
    mem::{offset_of, size_of},
    ptr,
    sync::{Arc, Condvar, Mutex, OnceLock, RwLock, atomic::Ordering},
    thread::JoinHandle,
};
// The launcher reads this ELF section without loading the mod.
// The packaged manifest carries the full setup instructions. The ELF fallback
// is limited to 320 characters without line breaks.
const MOD_INFO: &[u8] = br#"{"name":"Deezer Radio","author":"Fiodorwellfme","version":"1.0.0","description":"Play Deezer through the car radio, in car menu X/Square for previous song and B/Circle for next song. Hold A to add/remove a song from your favorites. Use the phone app to use your playlists. See the release for dependency installation commands. Install the Deezer Flatpak and sign in."}"#;
#[used]
#[unsafe(link_section = ".pengvin.mod")]
static MOD_METADATA: [u8; MOD_INFO.len()] = {
    let mut bytes = [0; MOD_INFO.len()];
    let mut i = 0;
    while i < bytes.len() {
        bytes[i] = MOD_INFO[i];
        i += 1;
    }
    bytes
};
// Only process-valid services are copied. Session/Install/Listeners and borrowed paths
// are never retained; no Rust ABI tables are duplicated in the C++ backend.
pub struct Services {
    host: Host,
    memory: HostExt,
    natives: NativesExt,
    input: InputExt,
    resolve: unsafe extern "C" fn(*const u8, usize) -> u64,
    invoke: unsafe extern "C" fn(u64, *const u64, usize, *mut u64) -> bool,
    data: CString,
}
static SERVICES: OnceLock<Services> = OnceLock::new();
static CONTROLLER: Mutex<Option<Controller>> = Mutex::new(None);
static INPUT: Mutex<Option<input::Input>> = Mutex::new(None);
static INITIALIZING: Mutex<()> = Mutex::new(());
pub static LIFETIME: RwLock<()> = RwLock::new(());
struct Controller {
    title: title::Title,
    runtime: usize,
    stopped: bool,
    monitor: Option<Monitor>,
    status: [u8; 256],
}
impl Controller {
    fn disable(&mut self, s: &Services, message: &str) {
        s.host.log(message);
        self.stopped = true;
        title::HOOK_GATE.store(0, Ordering::Release);
        audio::select(0, 0);
        self.monitor.take();
        reset_input();
        if self.runtime != 0 {
            unsafe { deezer_radio_destroy(self.runtime as *mut _) };
            self.runtime = 0;
        }
        self.title.restore(s);
    }
}
struct Monitor {
    stop: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}
unsafe extern "C" {
    fn deezer_radio_set_pause(runtime: *mut std::ffi::c_void, paused: i32);
}
impl Monitor {
    fn start(s: &'static Services, runtime: usize) -> std::io::Result<Self> {
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let worker = stop.clone();
        let thread = std::thread::Builder::new()
            .name("radio-pause".into())
            .spawn(move || {
                let (lock, wake) = &*worker;
                loop {
                    let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                    if *guard {
                        break;
                    }
                    drop(guard);
                    // No title calls on this thread: only guarded reads. Unavailable state mutes.
                    unsafe {
                        deezer_radio_set_pause(
                            runtime as *mut _,
                            i32::from(s.paused() != Some(false)),
                        )
                    };
                    let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                    if *guard {
                        break;
                    }
                    let _ = wake.wait_timeout(guard, std::time::Duration::from_millis(20));
                }
            })?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}
impl Drop for Monitor {
    fn drop(&mut self) {
        let (lock, wake) = &*self.stop;
        *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
        wake.notify_all();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
// Validate prefix sizes using raw pointers before forming references to extensions.
const SESSION_NEEDED: usize = offset_of!(Session, host_ext) + size_of::<HostExt>();
const LISTENERS_NEEDED: usize =
    offset_of!(Listeners, overlay) + size_of::<Option<extern "C" fn(&pengvin_mod::hud::Overlay)>>();
unsafe fn tables(session: *const Session, listeners: *mut Listeners) -> bool {
    if session.is_null() || listeners.is_null() {
        return false;
    }
    unsafe {
        ptr::addr_of!((*session).size).read() as usize >= SESSION_NEEDED
            && ptr::addr_of!((*session).major).read() == 2
            && ptr::addr_of!((*session).minor).read() >= 5
            && ptr::addr_of!((*listeners).size).read() as usize >= LISTENERS_NEEDED
    }
}
unsafe fn initialize(
    session: *const Session,
    _ini: *const c_char,
    install: *mut Install,
    listeners: *mut Listeners,
) -> bool {
    if !unsafe { tables(session, listeners) } || install.is_null() {
        return false;
    }
    let Ok(_init) = INITIALIZING.try_lock() else {
        return false;
    };
    if SERVICES.get().is_some() {
        return false;
    }
    // Each copied field ends before SESSION_NEEDED. Do not read the entire Session.
    let s = unsafe {
        Services {
            host: ptr::addr_of!((*session).host).read(),
            memory: ptr::addr_of!((*session).host_ext).read(),
            natives: ptr::addr_of!((*session).natives_ext).read(),
            input: ptr::addr_of!((*session).input_ext).read(),
            resolve: ptr::addr_of!((*session).resolve).read(),
            invoke: ptr::addr_of!((*session).invoke).read(),
            data: {
                let data = ptr::addr_of!((*session).data_dir).read();
                if data.is_null() {
                    return false;
                }
                CStr::from_ptr(data).to_owned()
            },
        }
    };
    let Some(title) = title::Title::validate(&s) else {
        s.host.log(
            "Deezer Radio: unsupported title layout or missing native; initialization refused",
        );
        return false;
    };
    if !title.stage(&s, unsafe { &mut *install }) {
        s.host.log("Deezer Radio: layout hook staging failed");
        return false;
    }
    // After this point all operations are infallible publication. No audio is started in init.
    if SERVICES.set(s).is_err() {
        return false;
    }
    *CONTROLLER.lock().unwrap_or_else(|e| e.into_inner()) = Some(Controller {
        title,
        runtime: 0,
        stopped: false,
        monitor: None,
        status: [0; 256],
    });
    *INPUT.lock().unwrap_or_else(|e| e.into_inner()) = Some(input::Input::default());
    unsafe {
        (*listeners).input.pad = Some(pad);
        (*listeners).tick = Some(tick);
        (*listeners).shutdown = Some(shutdown);
        (*listeners).overlay = None;
    }
    true
}
/// PengVIn ABI 2.5 entry. Initialization stages changes and publishes callbacks only.
/// # Safety
/// Arguments must point to the loader's live tables and NUL-terminated paths.
#[cfg(test)]
unsafe extern "C" fn pengvin_mod_v2(
    session: *const Session,
    ini: *const c_char,
    install: *mut Install,
    listeners: *mut Listeners,
) -> bool {
    std::panic::catch_unwind(|| unsafe { initialize(session, ini, install, listeners) })
        .unwrap_or(false)
}
fn reset_input() {
    if let Some(i) = INPUT.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        i.close();
        *i = input::Input::default();
    }
}
extern "C" fn pad(mut buttons: u32, _left: f32, _right: f32) -> u32 {
    filter_buttons(&mut buttons)
}
fn filter_buttons(buttons: &mut u32) -> u32 {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Some(s) = SERVICES.get() else { return 0 };
        let focused = s.input.in_view();
        INPUT
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
            .map_or(0, |i| i.filter(buttons, now(), focused))
    }))
    .unwrap_or(0)
}
extern "C" fn tick(_frame: u32, _dt: f64, player: bool) {
    if std::panic::catch_unwind(|| run_tick(player)).is_err() {
        shutdown();
    }
}
fn run_tick(player: bool) {
    let Some(s) = SERVICES.get() else { return };
    let mut guard = CONTROLLER.lock().unwrap_or_else(|e| e.into_inner());
    let Some(c) = guard.as_mut() else { return };
    if c.stopped {
        return;
    }
    if !player || s.natives.script_thread() == 0 {
        audio::select(0, 0);
        metadata::publish(None, 0);
        wheel::publish(c.runtime as *mut _, None, 0);
        if c.runtime != 0 {
            unsafe {
                deezer_radio_publish(c.runtime as *mut _, &State::new());
            }
        }
        if let Some(i) = INPUT.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            i.close();
        }
        return;
    }
    if !wheel::prepare_image(s) {
        static REPORT: OnceLock<()> = OnceLock::new();
        REPORT.get_or_init(|| {
            s.host
                .log("Deezer Radio: native image unavailable, retrying on the script thread")
        });
    }
    match c.title.register(s) {
        Ok(false) => {
            audio::select(0, 0);
            return;
        }
        Err(error) => {
            if let Some(report) = c.title.report.take() {
                for line in report.lines() {
                    s.host.log(&format!("Deezer Radio: {line}"));
                }
            }
            c.disable(s, &format!("Deezer Radio: {error}"));
            return;
        }
        Ok(true) => {}
    }
    let state = c.title.sample(s).unwrap_or_else(State::new);
    if c.runtime == 0 && state.flags & VALID != 0 {
        desktop::handoff();
        let output = audio::output();
        let mut error = [0i8; 256];
        c.runtime =
            unsafe { deezer_radio_create(s.data.as_ptr(), &output, error.as_mut_ptr(), 256) }
                as usize;
        if c.runtime == 0 {
            c.disable(
                s,
                &format!(
                    "Deezer Radio: {}",
                    unsafe { CStr::from_ptr(error.as_ptr()) }.to_string_lossy()
                ),
            );
            return;
        }
        match Monitor::start(s, c.runtime) {
            Ok(m) => c.monitor = Some(m),
            Err(e) => {
                c.disable(s, &format!("Deezer Radio: pause monitor failed: {e}"));
                return;
            }
        }
    }
    if c.runtime == 0 {
        return;
    }
    unsafe {
        let runtime = c.runtime as *mut _;
        let transport = phone::tick(s, &c.title, runtime, state);
        let published = deezer_radio_publish(runtime, &transport) == 0;
        audio::select(c.title.station, if published { transport.flags } else { 0 });
        let mut info = Info::default();
        let info = (deezer_radio_info(runtime, &mut info) == 0).then_some(info);
        const REQUIRED: u32 = VALID | SELECTED | POWERED | FOCUSED | WHEEL;
        let active = published
            && !phone::open()
            && state.flags & (REQUIRED | PAUSED) == REQUIRED
            && wheel::controls_active();
        let command = INPUT
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
            .and_then(|i| i.tick(now(), active, info.as_ref().map(|t| t.track_serial)));
        if let Some((command, serial)) = command {
            deezer_radio_command(runtime, command, serial);
        }
        if let Some(i) = &info
            && c.status != i.status
        {
            c.status = i.status;
            if let Ok(msg) = CStr::from_bytes_until_nul(&c.status)
                && !msg.is_empty()
            {
                s.host
                    .log(&format!("Deezer Radio: {}", msg.to_string_lossy()));
            }
        }
        wheel::publish(runtime, info.as_ref(), state.flags);
        phone::publish(info.as_ref());
        metadata::publish(info, state.flags);
    }
}
extern "C" fn shutdown() {
    let _ = std::panic::catch_unwind(|| {
        title::HOOK_GATE.store(0, Ordering::Release);
        let _hooks = LIFETIME.write().unwrap_or_else(|e| e.into_inner());
        let controller = CONTROLLER.lock().unwrap_or_else(|e| e.into_inner()).take();
        // A tick already holding CONTROLLER may have enabled the gate while
        // shutdown waited. With the controller removed no tick can re-enable it.
        title::HOOK_GATE.store(0, Ordering::Release);
        reset_input();
        *INPUT.lock().unwrap_or_else(|e| e.into_inner()) = None;
        audio::select(0, 0);
        if let Some(mut c) = controller {
            c.monitor.take();

            if c.runtime != 0 {
                unsafe { deezer_radio_destroy(c.runtime as *mut _) };
                c.runtime = 0;
            }
            if let Some(s) = SERVICES.get() {
                c.title.restore(s);
            }
        }
    });
}
#[cfg(test)]
mod tests;
