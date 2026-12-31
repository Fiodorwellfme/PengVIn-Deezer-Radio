// SPDX-License-Identifier: GPL-3.0-or-later
//! Native phone callbacks only enqueue input. Desktop and rendering work never runs in the title.
use crate::{
    Services,
    backend::*,
    library::{self, Item, Job, Update},
    phone_view::{self, Row, VISIBLE, View},
    title::Title,
};
use ::native::{Host, LogLevel, phone::*};
use std::{
    ffi::c_void,
    fs, io,
    path::Path,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicI8, AtomicU64, Ordering::*},
        mpsc::{self, Receiver, Sender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

static OPEN: AtomicBool = AtomicBool::new(false);
static LIST: AtomicBool = AtomicBool::new(false);
static KEYBOARD: AtomicBool = AtomicBool::new(false);
static EVENTS: OnceLock<Sender<Event>> = OnceLock::new();
static DRIVER: Mutex<Option<Driver>> = Mutex::new(None);
static NEXT: AtomicU64 = AtomicU64::new(0);
pub fn open() -> bool {
    OPEN.load(Acquire)
}
pub fn device(keyboard: bool) {
    KEYBOARD.store(keyboard, Release)
}
fn send(event: Event) {
    if let Some(tx) = EVENTS.get() {
        let _ = tx.send(event);
    }
}
// The SDK phone press set has no shoulder buttons. Sample these two from
// the gamepad callback and apply changes on the title thread.
static ADJUST: AtomicI8 = AtomicI8::new(0);
pub fn adjust(step: i8) {
    let _ = ADJUST.try_update(Relaxed, Relaxed, |v| {
        Some(v.saturating_add(step).clamp(-10, 10))
    });
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Volume {
    Phone,
    Vehicle(&'static str),
    Unavailable,
}

// A running car can remain audible on foot. Only the occupied car owns
// the buttons. Re-read its receiver alongside metadata for wheel changes.
fn volume_change(
    previous: Option<Volume>,
    seated: bool,
    delta: i8,
    refresh: bool,
    receiver: impl FnOnce(i8) -> Option<&'static str>,
) -> Option<Volume> {
    if !seated {
        return (previous != Some(Volume::Phone) || delta != 0).then_some(Volume::Phone);
    }
    if delta == 0 && !refresh && matches!(previous, Some(Volume::Vehicle(_) | Volume::Unavailable))
    {
        return None;
    }
    let level = receiver(delta).map_or(Volume::Unavailable, Volume::Vehicle);
    (previous != Some(level)).then_some(level)
}

fn icon() -> Option<Vec<u8>> {
    // Mask only the home tile. The station image remains square.
    let mut tile = crate::wheel::decode(include_bytes!("../logo.png"))?;
    for (i, pixel) in tile.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let x = (i % 256) as f32 - 127.5;
        let y = (i / 256) as f32 - 127.5;
        let alpha = (128.5 - x.hypot(y)).clamp(0., 1.);
        pixel[3] = (f32::from(pixel[3]) * alpha).round() as u8;
    }
    Some(tile)
}
pub enum Event {
    Open,
    Close,
    Page(bool),
    Key(u32),
    Level(Volume, i8),
    Track(Box<Info>),
    Library(Update),
    Failure,
    Stop,
}
struct Applet;
impl App for Applet {
    fn opened(&self) {
        LIST.store(false, Release);
        NEXT.store(0, Release);
        OPEN.store(true, Release);
        send(Event::Open)
    }
    fn closed(&self, _: u32) {
        OPEN.store(false, Release);
        ADJUST.store(0, Relaxed);
        send(Event::Close)
    }
    fn press(&self, key: u32, again: bool) -> bool {
        let list = LIST.load(Acquire);
        if key == PRESS_BACK && !list {
            return false;
        }
        if again && !matches!(key, PRESS_LEFT | PRESS_RIGHT | PRESS_UP | PRESS_DOWN) {
            return true;
        }
        if !list && matches!(key, PRESS_DOWN | PRESS_UP) {
            adjust(if key == PRESS_DOWN { -1 } else { 1 });
            return true;
        }
        if matches!(key, PRESS_BACK | PRESS_SECOND) {
            LIST.store(!list, Release);
            send(Event::Page(!list))
        } else {
            send(Event::Key(key))
        }
        true
    }
    fn wheel(&self, notches: i32) {
        let key = match (LIST.load(Acquire), notches > 0) {
            (true, true) => PRESS_UP,
            (true, false) => PRESS_DOWN,
            (false, true) => PRESS_LEFT,
            (false, false) => PRESS_RIGHT,
        };
        for _ in 0..notches.unsigned_abs().min(VISIBLE as u32) {
            send(Event::Key(key))
        }
    }
}
pub fn publish(info: Option<&Info>) {
    if !open() {
        return;
    }
    let t = now();
    if t < NEXT.load(Relaxed) {
        return;
    }
    if let Some(i) = info {
        NEXT.store(t + 200_000_000, Release);
        send(Event::Track(Box::new(i.clone())))
    }
}
enum Action {
    Command(u32, u64),
    Playlist(String),
    Done,
}
struct Driver {
    host: Host,
    id: u32,
    actions: Receiver<Action>,
    jobs: Sender<Job>,
    images: Sender<Vec<String>>,
    workers: Vec<JoinHandle<()>>,
    volume: Option<Volume>,
    portable: bool,
    starting: bool,
    pending: Option<(Action, u64)>,
}
pub fn install(host: Host) -> Result<(), &'static str> {
    let icon = icon().ok_or("Deezer: invalid phone icon")?;
    let (events, rx) = mpsc::channel();
    let (actions, input) = mpsc::channel();
    let (jobs, desk) = mpsc::channel();
    let (images, queue) = mpsc::channel();
    let id = host
        .phone()
        .add(
            &Listing {
                key: "deezer",
                name: "Deezer",
                icon: Some((256, 256, &icon)),
                ..Default::default()
            },
            Arc::new(Applet),
        )
        .ok_or("Deezer: phone registration refused")?;
    let mut driver = Driver {
        host,
        id,
        actions: input,
        jobs: jobs.clone(),
        images: images.clone(),
        workers: Vec::new(),
        volume: None,
        portable: false,
        starting: false,
        pending: None,
    };
    EVENTS
        .set(events.clone())
        .map_err(|_sender| "Deezer: phone already installed")?;
    let art = events.clone();
    let start = || -> std::io::Result<()> {
        driver.workers.push(
            thread::Builder::new()
                .name("Deezer library".into())
                .spawn(move || library::desktop(desk, events))?,
        );
        driver.workers.push(
            thread::Builder::new()
                .name("Deezer tiles".into())
                .spawn(move || library::images(queue, art))?,
        );
        driver.workers.push(
            thread::Builder::new()
                .name("Deezer phone".into())
                .spawn(move || screen(host, id, rx, actions, jobs, images))?,
        );
        Ok(())
    };
    let result = start();
    *DRIVER.lock().unwrap_or_else(|e| e.into_inner()) = Some(driver);
    if result.is_err() {
        shutdown();
        return Err("Deezer: phone worker unavailable");
    }
    Ok(())
}
pub fn shutdown() {
    let Some(d) = DRIVER.lock().unwrap_or_else(|e| e.into_inner()).take() else {
        return;
    };
    d.host.phone().remove(d.id);
    OPEN.store(false, Release);
    library::STOP.store(true, Release);
    unsafe { library::deezer_library_shutdown() };
    send(Event::Stop);
    let _ = d.jobs.send(Job::Stop);
    let _ = d.images.send(vec![]);
    for thread in d.workers {
        let _ = thread.join();
    }
}
fn routed(mut state: State, portable: bool, starting: bool) -> State {
    if open() {
        state.flags |= PHONE
    }
    if portable && state.flags & INTERIOR == 0 {
        state.flags |= SELECTED | POWERED | PORTABLE
    }
    if starting {
        state.flags |= PLAYLIST
    }
    state
}
pub fn tick(s: &Services, title: &Title, runtime: *mut c_void, state: State) -> State {
    let mut guard = DRIVER.lock().unwrap_or_else(|e| e.into_inner());
    let Some(d) = guard.as_mut() else {
        return state;
    };
    let car = state.flags & INTERIOR != 0;
    // A tune request belongs to the vehicle that started it. Never replay it
    // as a portable command after leaving the car or losing game focus.
    if d.pending.is_some() && (!car || state.flags & (VALID | FOCUSED | PAUSED) != VALID | FOCUSED)
    {
        d.pending = None;
        send(Event::Failure);
    }
    if state.flags & VALID == 0 {
        return state;
    }
    let ready = state.flags & (SELECTED | POWERED) == SELECTED | POWERED;
    if open() && state.flags & (FOCUSED | PAUSED) == FOCUSED {
        let delta = ADJUST.swap(0, Relaxed);
        let refresh = state.timestamp_ns >= NEXT.load(Relaxed);
        if let Some(level) = volume_change(d.volume, car, delta, refresh, |step| {
            title.phone_radio_volume(s, step)
        }) {
            d.volume = Some(level);
            send(Event::Level(level, delta));
        }
    } else {
        d.volume = None;
        ADJUST.store(0, Relaxed);
    }
    if car {
        d.portable = false
    }
    if d.pending.is_none()
        && let Ok(action) = d.actions.try_recv()
    {
        if matches!(action, Action::Done) {
            d.starting = false
        } else if state.flags & (FOCUSED | PAUSED) == FOCUSED {
            let start = matches!(action, Action::Playlist(_) | Action::Command(1 | 2 | 4, _));
            if start && !ready && car && title.tune(s, state.flags).is_none() {
                send(Event::Failure)
            } else {
                if start && !car {
                    d.portable = true
                }
                d.pending = Some((action, state.timestamp_ns));
            }
        } else {
            send(Event::Failure)
        }
    }
    if let Some((action, at)) = d.pending.take() {
        if car && !ready && !matches!(action, Action::Command(3 | 5, _)) {
            if state.timestamp_ns.saturating_sub(at) < 3_000_000_000 {
                d.pending = Some((action, at))
            } else {
                send(Event::Failure)
            }
        } else {
            match action {
                Action::Playlist(id) => {
                    d.starting = d.jobs.send(Job::Play(id)).is_ok();
                    if !d.starting {
                        send(Event::Failure)
                    }
                }
                Action::Command(cmd, serial) => {
                    if unsafe { deezer_radio_command(runtime, 0x100 | cmd, serial) } != 0 {
                        send(Event::Failure)
                    }
                }
                Action::Done => {}
            }
        }
    }
    routed(state, d.portable, d.starting)
}
fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b.split(|&v| v == 0).next().unwrap_or_default()).into_owned()
}
fn navigate(v: &mut View, key: u32) {
    if !v.playlists {
        v.control = match key {
            PRESS_LEFT => (v.control + 3) % 4,
            PRESS_RIGHT => (v.control + 1) % 4,
            _ => v.control,
        };
        return;
    }
    let delta = match key {
        PRESS_UP => -1,
        PRESS_DOWN => 1,
        PRESS_LEFT => -(VISIBLE as isize),
        PRESS_RIGHT => VISIBLE as isize,
        _ => 0,
    };
    v.selected = v
        .selected
        .saturating_add_signed(delta)
        .min(v.rows.len().saturating_sub(1));
    v.first = v
        .first
        .min(v.selected)
        .max((v.selected + 1).saturating_sub(VISIBLE));
}
fn track(v: &mut View, i: &Info, revision: &mut u64) {
    v.playing = i.playing != 0;
    v.favorite = crate::favourite::saved(i.track_serial);
    v.title = text(&i.title);
    v.artist = text(&i.artist);
    if v.title.is_empty() {
        v.title = "Choose a playlist".into()
    }
    v.duration = i.duration_ms;
    let elapsed = if v.playing && i.sampled_ns > 0 {
        now().saturating_sub(i.sampled_ns) / 1_000_000
    } else {
        0
    };
    v.position = i.position_ms.saturating_add(elapsed).min(v.duration);
    if *revision != i.artwork_revision {
        v.art = crate::wheel::cached_cover(i.artwork_revision);
        *revision = i.artwork_revision
    }
    v.keyboard = KEYBOARD.load(Acquire);
}
// The phone worker owns this preference. The mixer only reads the atomic
// gain, and changing a vehicle receiver never writes the phone setting.
fn load_percent(path: &Path) -> io::Result<u8> {
    match fs::read_to_string(path) {
        Ok(value) => value
            .trim()
            .parse::<u8>()
            .ok()
            .filter(|n| *n <= 100 && n.is_multiple_of(10))
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(100),
        Err(e) => Err(e),
    }
}

fn save_percent(path: &Path, percent: u8) -> io::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = fs::File::create_new(&tmp)?;
    let result = writeln!(file, "{percent}").and_then(|_| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

impl Volume {
    fn apply(
        self,
        delta: i8,
        percent: &mut u8,
        path: &Path,
        warn: impl FnOnce(io::Error),
    ) -> Option<String> {
        match self {
            Self::Phone => {
                let next = percent.saturating_add_signed(delta * 10).min(100);
                if next != *percent {
                    *percent = next;
                    crate::audio::set_phone_volume(next);
                    if let Err(e) = save_percent(path, next) {
                        warn(e);
                    }
                }
                Some(format!("{percent}%"))
            }
            Self::Vehicle(label) => Some(label.to_owned()),
            Self::Unavailable => None,
        }
    }
}

fn screen(
    host: Host,
    id: u32,
    rx: Receiver<Event>,
    actions: Sender<Action>,
    jobs: Sender<Job>,
    images: Sender<Vec<String>>,
) {
    let path = Path::new(host.data_dir()).join("phone-volume");
    let mut percent = load_percent(&path).unwrap_or_else(|e| {
        host.log(
            LogLevel::Warn,
            &format!("Deezer: cannot load phone volume: {e}"),
        );
        100
    });
    crate::audio::set_phone_volume(percent);
    let mut v = View {
        control: 1,
        title: "Connecting…".into(),
        ..Default::default()
    };
    let mut items: Vec<Item> = vec![];
    let (mut serial, mut revision) = (0, 0);
    let (mut fetching, mut playing_list) = (false, false);
    let mut last: Vec<u8> = Vec::new();
    while let Ok(event) = rx.recv() {
        let mut refresh = false;
        let previous = v.playlists;
        match event {
            Event::Stop => break,
            Event::Open => {
                v.playlists = false;
                v.vendor = host.input().pad_vendor(0);
                v.keyboard = KEYBOARD.load(Acquire);
                last.clear();
                v.status.clear()
            }
            Event::Close => {
                last.clear();
                let _ = images.send(vec![]);
                continue;
            }
            Event::Page(list) => {
                v.playlists = list;
                v.status.clear();
                if list && fetching && items.is_empty() {
                    v.status = "Loading playlists…".into()
                }
                if list && !fetching && !playing_list {
                    fetching = jobs.send(Job::Browse).is_ok();
                    if items.is_empty() {
                        v.status = "Loading playlists…".into()
                    }
                }
                refresh = true
            }
            Event::Key(k) => {
                v.vendor = host.input().pad_vendor(0);
                v.keyboard = KEYBOARD.load(Acquire);
                if playing_list {
                    continue;
                }
                if !v.playlists || !items.is_empty() {
                    v.status.clear();
                }
                if k == PRESS_ACCEPT && v.playlists {
                    if let Some(item) = items.get(v.selected) {
                        playing_list = actions.send(Action::Playlist(item.id.clone())).is_ok();
                        v.status = "Starting playlist…".into();
                        LIST.store(false, Release);
                        v.playlists = false;
                    } else if !fetching {
                        fetching = jobs.send(Job::Browse).is_ok();
                        v.status = "Loading playlists…".into()
                    }
                } else if !v.playlists && matches!(k, PRESS_ACCEPT | PRESS_FIRST) {
                    let cmd = match (k, v.control) {
                        (PRESS_FIRST, _) | (_, 3) => 3,
                        (_, 0) => 2,
                        (_, 2) => 1,
                        _ if v.playing => 5,
                        _ => 4,
                    };
                    if cmd == 3 && v.favorite.is_none() {
                        v.status = "Checking favorites…".into()
                    } else {
                        let _ = actions.send(Action::Command(cmd, serial));
                    }
                } else {
                    let old = v.first;
                    navigate(&mut v, k);
                    refresh = old != v.first;
                }
            }
            Event::Level(level, delta) => {
                v.volume = level.apply(delta, &mut percent, &path, |e| {
                    host.log(
                        LogLevel::Warn,
                        &format!("Deezer: cannot save phone volume: {e}"),
                    );
                });
                v.vendor = host.input().pad_vendor(0);
                v.keyboard = KEYBOARD.load(Acquire);
            }
            Event::Track(info) => {
                let old = (
                    serial,
                    revision,
                    v.playing,
                    v.favorite,
                    v.position / 1000,
                    v.duration,
                    v.keyboard,
                );
                serial = info.track_serial;
                track(&mut v, &info, &mut revision);
                if v.favorite.is_some() && v.status == "Checking favorites…" {
                    v.status.clear()
                }
                if old
                    == (
                        serial,
                        revision,
                        v.playing,
                        v.favorite,
                        v.position / 1000,
                        v.duration,
                        v.keyboard,
                    )
                {
                    continue;
                }
                if v.playlists && old.2 == v.playing && old.6 == v.keyboard {
                    continue;
                }
            }
            Event::Library(Update::Lists(result)) => {
                fetching = false;
                if !playing_list {
                    v.status.clear()
                }
                if let Some(new) = result {
                    let selected = items
                        .get(v.selected)
                        .and_then(|row| new.iter().position(|n| n.id == row.id))
                        .unwrap_or(0);
                    v.rows = new
                        .iter()
                        .map(|row| {
                            let art = items
                                .iter()
                                .position(|prev| prev.url == row.url)
                                .and_then(|i| v.rows[i].art.clone());
                            Row {
                                name: row.name.clone(),
                                art,
                            }
                        })
                        .collect();
                    items = new;
                    v.selected = selected;
                    if v.playlists {
                        navigate(&mut v, 0)
                    } else {
                        v.first = selected.saturating_sub(VISIBLE - 1)
                    }
                    if items.is_empty() {
                        v.status = "No playlists found".into()
                    }
                    refresh = true
                } else {
                    v.status = if items.is_empty() {
                        "Library unavailable · select to retry"
                    } else {
                        "Showing cached playlists"
                    }
                    .into()
                }
            }
            Event::Library(Update::Cover(url, cover)) => {
                for (item, row) in items.iter().zip(&mut v.rows) {
                    if item.url == url {
                        row.art = Some(cover.clone())
                    }
                }
                if !v.playlists {
                    continue;
                }
            }
            Event::Library(Update::Played(ok)) => {
                playing_list = false;
                let _ = actions.send(Action::Done);
                v.status = if ok {
                    String::new()
                } else {
                    "Deezer couldn’t start this playlist".into()
                };
            }
            Event::Failure => {
                playing_list = false;
                v.status = "Playback unavailable".into()
            }
        }
        if !open() {
            continue;
        }
        if refresh {
            let wanted = if v.playlists {
                items
                    .iter()
                    .zip(&v.rows)
                    .skip(v.first)
                    .take(VISIBLE)
                    .filter(|(_, r)| r.art.is_none())
                    .map(|(i, _)| i.url.clone())
                    .rev()
                    .collect()
            } else {
                vec![]
            };
            let _ = images.send(wanted);
        }
        let frame = phone_view::render(&v);
        if previous != v.playlists && !last.is_empty() {
            slide(&last, &frame, v.playlists, |pixels| {
                host.phone().paint(id, pixels)
            })
        }
        if open() {
            host.phone().paint(id, &frame);
        }
        last = frame;
    }
}
fn slide(from: &[u8], to: &[u8], forward: bool, paint: impl Fn(&[u8]) -> bool) {
    let mut frame = to.to_vec();
    let row = phone_view::WIDTH * 4;
    let start = Instant::now();
    loop {
        let t = start.elapsed().as_secs_f32() / 0.16;
        if t >= 1. {
            break;
        }
        let n = (((1. - t).powi(3) * phone_view::WIDTH as f32) as usize) * 4;
        for (i, p) in frame.chunks_exact_mut(row).enumerate().skip(112) {
            let a = &from[i * row..][..row];
            let b = &to[i * row..][..row];
            if forward {
                p[..n].copy_from_slice(&a[row - n..]);
                p[n..].copy_from_slice(&b[..row - n]);
            } else {
                p[..row - n].copy_from_slice(&b[n..]);
                p[row - n..].copy_from_slice(&a[..n]);
            }
        }
        if !paint(&frame) {
            break;
        }
        thread::sleep(Duration::from_millis(16));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_phone_tile_has_transparent_corners() {
        let tile = icon().unwrap();
        let alpha = |x: usize, y: usize| tile[(y * 256 + x) * 4 + 3];
        for i in [0, 255] {
            for j in [0, 255] {
                assert_eq!(alpha(i, j), 0);
            }
        }
        assert_eq!(alpha(128, 128), 255);
        assert!(
            tile.as_chunks::<4>()
                .0
                .iter()
                .any(|p| p[3] > 0 && p[3] < 255)
        );
    }
    #[test]
    fn phone_level_survives_receiver_changes_and_restart() {
        let path = std::env::temp_dir().join(format!("deezer-phone-volume-{}", std::process::id()));
        let mut percent = load_percent(&path).unwrap();
        assert_eq!(percent, 100);
        let fail = |e| panic!("saving phone volume failed: {e}");
        let no_receiver = |_| panic!("phone must not read or write a vehicle");
        let phone = volume_change(None, false, -9, false, no_receiver).unwrap();
        assert_eq!(
            phone.apply(-9, &mut percent, &path, fail).as_deref(),
            Some("10%")
        );
        assert_eq!(crate::audio::phone_gain(), 0.1);
        let mut previous = Some(phone);
        for (step, label) in [(0, "MED"), (1, "HIGH"), (-1, "MED"), (-1, "LOW")] {
            let level = volume_change(previous, true, step, false, |delta| {
                assert_eq!(delta, step);
                Some(label)
            })
            .unwrap();
            assert_eq!(
                level.apply(step, &mut percent, &path, fail).as_deref(),
                Some(label)
            );
            assert_eq!(crate::audio::phone_gain(), 0.1);
            previous = Some(level);
        }
        let foot = volume_change(previous, false, 0, false, no_receiver).unwrap();
        assert_eq!(
            foot.apply(0, &mut percent, &path, fail).as_deref(),
            Some("10%")
        );
        assert_eq!(volume_change(Some(foot), false, 0, true, no_receiver), None);
        assert_eq!(load_percent(&path).unwrap(), 10);
        for (step, expected) in [(-2, 0), (10, 100)] {
            let level = volume_change(Some(foot), false, step, false, no_receiver).unwrap();
            assert_eq!(
                level.apply(step, &mut percent, &path, fail),
                Some(format!("{expected}%"))
            );
            assert_eq!(load_percent(&path).unwrap(), expected);
        }
        fs::write(&path, "120").unwrap();
        assert_eq!(
            load_percent(&path).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        fs::remove_file(path).unwrap();
    }
    #[test]
    fn outside_car_remains_a_vehicle_source_until_phone_playback() {
        let outside = State {
            flags: VALID | FOCUSED | POWERED | SELECTED,
            ..Default::default()
        };
        assert_eq!(routed(outside, false, false).flags & !PHONE, outside.flags);
        assert_eq!(
            routed(outside, true, false).flags & !PHONE,
            outside.flags | PORTABLE
        );
    }
    #[test]
    fn phone_audio_never_competes_with_the_vehicle() {
        for car in [
            INTERIOR,
            INTERIOR | SELECTED | POWERED,
            INTERIOR | RECEIVER_OFF,
        ] {
            let s = State {
                flags: VALID | car,
                ..Default::default()
            };
            assert_eq!(routed(s, true, false).flags & !PHONE, s.flags);
        }
        let s = State {
            flags: VALID | FOCUSED,
            ..Default::default()
        };
        assert_eq!(routed(s, false, false).flags & !PHONE, s.flags);
        assert_eq!(
            routed(s, true, true).flags & !PHONE,
            s.flags | PORTABLE | SELECTED | POWERED | PLAYLIST
        );
    }
    #[test]
    fn navigation_pages_and_clamps_to_real_rows() {
        let mut v = View::default();
        navigate(&mut v, PRESS_LEFT);
        assert_eq!(v.control, 3);
        navigate(&mut v, PRESS_RIGHT);
        assert_eq!(v.control, 0);
        v.playlists = true;
        navigate(&mut v, PRESS_RIGHT);
        assert_eq!(v.selected, 0);
        v.rows = (0..12)
            .map(|i| Row {
                name: i.to_string(),
                art: None,
            })
            .collect();
        for key in [PRESS_RIGHT, PRESS_RIGHT, PRESS_DOWN, PRESS_DOWN] {
            navigate(&mut v, key)
        }
        assert_eq!((v.selected, v.first), (11, 7));
        for key in [PRESS_LEFT, PRESS_LEFT, PRESS_UP, PRESS_UP] {
            navigate(&mut v, key)
        }
        assert_eq!((v.selected, v.first), (0, 0));
    }
    #[test]
    fn paused_metadata_and_favorite_are_track_specific() {
        let mut v = View::default();
        let mut info = Info {
            position_ms: 2200,
            duration_ms: 60200,
            ..Default::default()
        };
        info.title[..6].copy_from_slice("Éclat".as_bytes());
        track(&mut v, &info, &mut 0);
        assert_eq!(v.position, 2200);
        assert_eq!(v.title, "Éclat");
        assert_eq!(v.favorite, None);
        info.playing = 1;
        info.sampled_ns = now() - 1000000000;
        track(&mut v, &info, &mut 0);
        assert!(v.position >= 3200);
    }
    #[test]
    fn phone_frames_are_opaque_native_rgba() {
        let mut v = View {
            title: "夜の街 🎵".into(),
            artist: "Mélodie".into(),
            ..Default::default()
        };
        let player = phone_view::render(&v);
        assert_eq!(
            player.len(),
            SCREEN_WIDTH as usize * SCREEN_HEIGHT as usize * 4
        );
        assert!(player.as_chunks::<4>().0.iter().all(|px| px[3] == 255));
        v.playlists = true;
        v.rows.push(Row {
            name: "音楽".into(),
            art: Some(Arc::from(vec![255u8; 256 * 256 * 4])),
        });
        assert_ne!(player, phone_view::render(&v));
    }
}
