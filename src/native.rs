// SPDX-License-Identifier: GPL-3.0-or-later
//! PengVIn native ABI v1 entry (`pengvin_mod_entry`).
//!
//! Adapt the original 2.5 title hooks to the native host's memory, input and audio services.
use crate::{SESSION_NEEDED, initialize};
use native::{HostApi, LogLevel, ModCallbacks, Utf8};
use pengvin_mod::hooks::{CallbackEx, HookEx, RegsEx};
use pengvin_mod::session::{
    AudioV25, HostExt, InputExt, Listeners, NativesExt, Pad, Session, Streams,
};
use pengvin_mod::{Before, Hook, Host, Install};
use std::ffi::{CString, c_char, c_void};
use std::mem::{MaybeUninit, offset_of};
use std::ptr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

static STARTUP: std::sync::Mutex<Option<std::thread::JoinHandle<()>>> = std::sync::Mutex::new(None);
static WATCHES: std::sync::Mutex<Option<crate::track::Watches>> = std::sync::Mutex::new(None);
/// The pinned host table, valid until after `shutdown` returns.
static API: AtomicUsize = AtomicUsize::new(0);
/// The 2.5 listeners the mod published during initialization.
static LISTENERS: OnceLock<Callbacks> = OnceLock::new();
#[derive(Clone, Copy)]
struct Callbacks {
    tick: Option<extern "C" fn(u32, f64, bool)>,
    shutdown: Option<extern "C" fn()>,
}

/// The host table, for code outside this module (cover downloads).
pub(crate) fn host() -> Option<&'static HostApi> {
    api()
}
fn api() -> Option<&'static HostApi> {
    let raw = API.load(Ordering::Acquire);
    // SAFETY: published once from a validated, host-pinned table.
    (raw != 0).then(|| unsafe { &*(raw as *const HostApi) })
}

// --- Host and host_ext ---

unsafe extern "C" fn read(address: usize, out: *mut u8, len: usize) -> bool {
    api().is_some_and(|a| unsafe { (a.memory.read)(address, out, len) })
}
unsafe extern "C" fn log(_: usize, data: *const u8, len: usize) {
    if let Some(a) = api() {
        unsafe { (a.log)(a.ctx, LogLevel::Info as u8, Utf8 { data, len }) };
    }
}
unsafe extern "C" fn show(_: usize, _: *const pengvin_mod::hud::Panel) {}
unsafe extern "C" fn find_pattern(
    start: usize,
    len: usize,
    pattern: *const u8,
    pattern_len: usize,
) -> usize {
    api().map_or(0, |a| unsafe {
        (a.memory.find_pattern)(
            start,
            len,
            Utf8 {
                data: pattern,
                len: pattern_len,
            },
        )
    })
}

// --- Natives ---

unsafe extern "C" fn resolve(name: *const u8, len: usize) -> u64 {
    if name.is_null() || len == 0 {
        return 0;
    }
    api().map_or(0, |a| unsafe {
        (a.natives.resolve)(Utf8 { data: name, len })
    })
}
fn invoke_with(hash: u64, args: *const u64, argc: usize, out: *mut u64, cap: usize) -> bool {
    if argc > 32 || (argc > 0 && args.is_null()) || out.is_null() {
        return false;
    }
    api().is_some_and(|a| unsafe { (a.natives.invoke)(hash, args, argc, out, cap) })
}
unsafe extern "C" fn invoke(hash: u64, args: *const u64, argc: usize, out: *mut u64) -> bool {
    invoke_with(hash, args, argc, out, 4)
}
unsafe extern "C" fn invoke16(hash: u64, args: *const u64, argc: usize, out: *mut u64) -> bool {
    invoke_with(hash, args, argc, out, 16)
}
unsafe extern "C" fn exists(hash: u64) -> bool {
    api().is_some_and(|a| (a.natives.exists)(hash))
}
extern "C" fn script_thread() -> usize {
    api().map_or(0, |a| (a.natives.script_thread)())
}

// --- Input ---

extern "C" fn block_input(mask: u32) {
    if let Some(a) = api() {
        (a.input.block_title)(a.input.ctx, mask);
    }
}
unsafe extern "C" fn pad_state(_: *mut Pad) -> bool {
    false
}
extern "C" fn in_view() -> bool {
    api().is_some_and(|a| (a.input.window_focused)())
}
unsafe extern "C" fn subscribe_key_edges(
    _: usize,
    _: pengvin_mod::session::KeyEdgeFn,
    _: usize,
) -> u64 {
    0
}
unsafe extern "C" fn unsubscribe_key_edges(_: usize, _: u64) -> bool {
    false
}

// --- Audio streams ---

unsafe extern "C" fn stream_open(_: usize, rate: u32, channels: u16, gain: f32) -> u32 {
    api().map_or(0, |a| unsafe {
        (a.audio.stream_open)(a.audio.ctx, rate, channels, gain)
    })
}
unsafe extern "C" fn stream_write(_: usize, handle: u32, samples: *const f32, len: usize) -> usize {
    api().map_or(0, |a| unsafe {
        (a.audio.stream_write)(a.audio.ctx, handle, samples, len)
    })
}
unsafe extern "C" fn stream_queued(_: usize, handle: u32) -> usize {
    api().map_or(0, |a| unsafe {
        (a.audio.stream_queued)(a.audio.ctx, handle)
    })
}
unsafe extern "C" fn stream_volume(_: usize, handle: u32, gain: f32) {
    if let Some(a) = api() {
        unsafe { (a.audio.stream_set_volume)(a.audio.ctx, handle, gain) };
    }
}
unsafe extern "C" fn stream_close(_: usize, handle: u32) {
    if let Some(a) = api() {
        unsafe { (a.audio.stream_close)(a.audio.ctx, handle) };
    }
}
unsafe extern "C" fn stream_pause(_: usize, handle: u32, paused: bool) -> bool {
    api().is_some_and(|a| unsafe { (a.audio.stream_set_paused)(a.audio.ctx, handle, paused) })
}
unsafe extern "C" fn stream_flush(_: usize, handle: u32) -> bool {
    api().is_some_and(|a| unsafe { (a.audio.stream_flush)(a.audio.ctx, handle) })
}
// The radio uses only its stream; clips and spatial voices are refused.
unsafe extern "C" fn no_file(_: usize, _: u32, _: *const c_char, _: f32) -> bool {
    false
}
unsafe extern "C" fn no_pcm(
    _: usize,
    _: u32,
    _: u32,
    _: u16,
    _: *const f32,
    _: usize,
    _: f32,
) -> bool {
    false
}
unsafe extern "C" fn no_slot_volume(_: usize, _: u32, _: f32) {}
unsafe extern "C" fn no_slot(_: usize, _: u32) {}
unsafe extern "C" fn no_slot_query(_: usize, _: u32) -> bool {
    false
}
unsafe extern "C" fn no_listener(_: usize, _: f32, _: f32, _: f32, _: f32) {}
unsafe extern "C" fn no_play_at(
    _: usize,
    _: *const f32,
    _: usize,
    _: u32,
    _: u16,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
) -> u32 {
    0
}
unsafe extern "C" fn no_move(_: usize, _: u32, _: f32, _: f32, _: f32) -> bool {
    false
}
unsafe extern "C" fn no_voice_value(_: usize, _: u32, _: f32) -> bool {
    false
}

// --- Hook staging ---

/// Kept for the process: the host calls back into it from title threads.
enum Bridge {
    V1(Before),
    Ex {
        before: Option<CallbackEx>,
        after: Option<CallbackEx>,
    },
}
unsafe extern "C" fn bridge_before(user: usize, regs: *mut native::hooks::Regs) {
    match unsafe { &*(user as *const Bridge) } {
        // The 2.5 `Regs` is the `r11..ret` tail of the native frame.
        Bridge::V1(callback) => unsafe {
            callback(
                regs.cast::<u8>()
                    .add(offset_of!(native::hooks::Regs, r11))
                    .cast::<pengvin_mod::Regs>(),
            )
        },
        Bridge::Ex {
            before: Some(callback),
            ..
        } => unsafe { callback(regs.cast::<RegsEx>()) },
        Bridge::Ex { before: None, .. } => {}
    }
}
unsafe extern "C" fn bridge_after(user: usize, regs: *mut native::hooks::Regs) {
    if let Bridge::Ex {
        after: Some(callback),
        ..
    } = unsafe { &*(user as *const Bridge) }
    {
        unsafe { callback(regs.cast::<RegsEx>()) };
    }
}
#[allow(clippy::too_many_arguments)] // the native stage functions' own parameters
fn stage_hook(
    a: &HostApi,
    address: usize,
    expected: *const u8,
    expected_len: usize,
    bridge: Bridge,
    gate: *const u64,
    call_target: usize,
    skippable: bool,
) -> bool {
    let (before, after) = match &bridge {
        Bridge::V1(_) => (true, false),
        Bridge::Ex { before, after } => (before.is_some(), after.is_some()),
    };
    let before = before.then_some(bridge_before as native::hooks::HookCallback);
    let after = after.then_some(bridge_after as native::hooks::HookCallback);
    let boxed = Box::new(bridge);
    let user = ptr::from_ref(&*boxed) as usize;
    let staged = unsafe {
        if call_target == 0 {
            (a.hooks.stage_entry)(
                a.hooks.ctx,
                address,
                expected,
                expected_len,
                before,
                after,
                user,
                gate,
            )
        } else {
            (a.hooks.stage_call)(
                a.hooks.ctx,
                address,
                call_target,
                before,
                after,
                user,
                gate,
                skippable,
            )
        }
    };
    if staged {
        Box::leak(boxed);
    }
    staged
}
unsafe extern "C" fn stage(
    _: *mut c_void,
    address: usize,
    expected: *const u8,
    expected_len: usize,
    replacement: *const u8,
    hook: *const Hook,
) -> bool {
    let Some(a) = api() else { return false };
    if hook.is_null() {
        return !replacement.is_null()
            && unsafe {
                (a.hooks.stage_patch)(a.hooks.ctx, address, expected, replacement, expected_len)
            };
    }
    let hook = unsafe { *hook };
    stage_hook(
        a,
        address,
        expected,
        expected_len,
        Bridge::V1(hook.before),
        hook.gate,
        hook.call_target,
        hook.skippable,
    )
}
unsafe extern "C" fn stage_ex(
    _: *mut c_void,
    address: usize,
    expected: *const u8,
    expected_len: usize,
    hook: *const HookEx,
) -> bool {
    let Some(a) = api() else { return false };
    if hook.is_null()
        || (unsafe { ptr::addr_of!((*hook).size).read() } as usize) < size_of::<HookEx>()
    {
        return false;
    }
    let hook = unsafe { *hook };
    if hook.before.is_none() && hook.after.is_none() {
        return false;
    }
    let bridge = Bridge::Ex {
        before: hook.before,
        after: hook.after,
    };
    stage_hook(
        a,
        address,
        expected,
        expected_len,
        bridge,
        hook.gate,
        hook.call_target,
        hook.skippable,
    )
}

// --- Native callbacks ---

unsafe extern "C" fn tick(_: usize, frame: u32, dt: f64, player_ready: bool) {
    if let Some(tick) = LISTENERS.get().and_then(|l| l.tick) {
        tick(frame, dt, player_ready);
    }
}
pub fn inject(key: u8, down: bool) -> bool {
    api().is_some_and(|a| unsafe { (a.input_ext.inject_key)(a.input_ext.ctx, key, down) })
}
unsafe extern "C" fn on_key(_: usize, key: u8, down: bool, repeats: u16, _: u8) -> bool {
    crate::INPUT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
        .is_some_and(|i| i.key(key, down, repeats != 0, crate::backend::now(), in_view()))
}
unsafe extern "C" fn on_gamepad(
    _: usize,
    slot: u32,
    connected: bool,
    pad: *mut native::input::Pad,
) -> u32 {
    if slot != 0 {
        return 0;
    }
    if !connected || pad.is_null() {
        if let Some(i) = crate::INPUT
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
        {
            i.disconnect_pad();
        }
        return 0;
    }
    let pad = unsafe { &mut *pad };
    crate::filter_buttons(&mut pad.buttons)
}
unsafe extern "C" fn shutdown(_: usize) {
    WATCHES.lock().unwrap_or_else(|e| e.into_inner()).take();
    crate::desktop::handoff();
    if let Some(stop) = LISTENERS.get().and_then(|l| l.shutdown) {
        stop();
    }
    if let Some(thread) = STARTUP.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = thread.join();
    }
    crate::favourite::shutdown();
    // The runtime, and with it the artwork thread, is gone: no more downloads.
    unsafe { crate::backend::deezer_radio_set_fetch(None) };
}

/// PengVIn native ABI v1 entry.
/// # Safety
/// `host` and `callbacks` must be the loader's live tables, as `EntryFn` documents.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pengvin_mod_entry(
    host: *const HostApi,
    callbacks: *mut ModCallbacks,
) -> bool {
    std::panic::catch_unwind(|| unsafe { entry(host, callbacks) }).unwrap_or(false)
}
unsafe fn entry(host: *const HostApi, callbacks: *mut ModCallbacks) -> bool {
    let Some(host) = (unsafe { native::Host::from_raw(host) }) else {
        return false;
    };
    if callbacks.is_null() || LISTENERS.get().is_some() {
        return false;
    }
    let a: &'static HostApi = unsafe { &*ptr::from_ref(host.raw()) };
    let Some(watches) = crate::track::Watches::install(a.native_watch) else {
        host.log(
            LogLevel::Error,
            "Deezer Radio: native song and artist watches unavailable",
        );
        return false;
    };
    API.store(ptr::from_ref(a) as usize, Ordering::Release);
    let data = unsafe { std::slice::from_raw_parts(a.data_dir.data, a.data_dir.len) };
    let Ok(data) = CString::new(data) else {
        return false;
    };

    // The 2.5 tables, as the loader fills them for a 2.5 mod (only the fields read).
    let mut table = MaybeUninit::<Session>::uninit();
    let session = table.as_mut_ptr();
    let mut listeners = Listeners {
        size: size_of::<Listeners>() as u32,
        ..Listeners::default()
    };
    let mut install = unsafe { Install::with_ex(ptr::null_mut(), stage, stage_ex) };
    let accepted = unsafe {
        ptr::addr_of_mut!((*session).size).write(SESSION_NEEDED as u32);
        ptr::addr_of_mut!((*session).major).write(2);
        ptr::addr_of_mut!((*session).minor).write(5);
        ptr::addr_of_mut!((*session).host).write(Host::new(
            a.title_base,
            a.title_image_size,
            a.title_timestamp,
            0,
            read,
            log,
            show,
        ));
        ptr::addr_of_mut!((*session).host_ext).write(HostExt {
            write: a.memory.write,
            is_readable: a.memory.is_readable,
            call_win64: a.memory.call_win64,
            find_pattern,
            title_tls_block: a.memory.title_tls_block,
            win32_tid: a.memory.win32_tid,
        });
        ptr::addr_of_mut!((*session).natives_ext).write(NativesExt::new(
            exists,
            invoke16,
            script_thread,
        ));
        ptr::addr_of_mut!((*session).input_ext).write(InputExt::new(
            0,
            block_input,
            pad_state,
            in_view,
            subscribe_key_edges,
            unsubscribe_key_edges,
        ));
        ptr::addr_of_mut!((*session).resolve).write(resolve);
        ptr::addr_of_mut!((*session).invoke).write(invoke);
        ptr::addr_of_mut!((*session).data_dir).write(data.as_ptr());
        ptr::addr_of_mut!((*session).streams).write(Streams::new(
            0,
            stream_open,
            stream_write,
            stream_queued,
            stream_volume,
            stream_close,
        ));
        ptr::addr_of_mut!((*session).audio_v25).write(AudioV25 {
            ctx: 0,
            stream_pause,
            stream_flush,
            clip_play_file_slot: no_file,
            clip_play_pcm_slot: no_pcm,
            clip_volume_slot: no_slot_volume,
            clip_stop_slot: no_slot,
            clip_is_playing_slot: no_slot_query,
            spatial_set_listener: no_listener,
            spatial_play_at: no_play_at,
            spatial_move_voice: no_move,
            spatial_set_volume: no_voice_value,
            spatial_set_filter: no_voice_value,
            spatial_stop_voice: no_slot_query,
            spatial_is_playing: no_slot_query,
        });
        initialize(session, ptr::null(), &mut install, &mut listeners)
    };
    if !accepted {
        API.store(0, Ordering::Release);
        return false;
    }
    *WATCHES.lock().unwrap_or_else(|e| e.into_inner()) = Some(watches);
    let _ = LISTENERS.set(Callbacks {
        tick: listeners.tick,
        shutdown: listeners.shutdown,
    });
    // Covers come through PengVIn's programs helper: the game itself has no network.
    unsafe { crate::backend::deezer_radio_set_fetch(Some(crate::download::fetch)) };
    let callbacks = unsafe { &mut *callbacks };
    callbacks.user = 0;
    callbacks.tick = Some(tick);
    callbacks.shutdown = Some(shutdown);
    callbacks.on_key = Some(on_key);
    callbacks.on_gamepad = Some(on_gamepad);
    callbacks.overlay = None;
    crate::wheel::prepare_logo();
    // MPRIS can block. Keep it off the loading and script threads.
    let startup = std::thread::Builder::new()
        .name("deezer-startup".into())
        .spawn(|| {
            if let Some(host) = api().and_then(|a| unsafe { native::Host::from_raw(a) }) {
                crate::desktop::prepare(&host);
            }
        });
    match startup {
        Ok(job) => *STARTUP.lock().unwrap_or_else(|e| e.into_inner()) = Some(job),
        Err(_) => {
            if let Some(s) = crate::SERVICES.get() {
                s.host
                    .log("Deezer Radio: startup worker unavailable, retrying in game");
            }
        }
    }
    true
}
