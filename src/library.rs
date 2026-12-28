// SPDX-License-Identifier: GPL-3.0-or-later
//! Desktop requests and thumbnail downloads run independently of one another and of paint.
use crate::{download, wheel};
use std::{
    collections::HashMap,
    ffi::{CStr, CString, c_char, c_void},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, Sender},
    },
};

pub struct Item {
    pub id: String,
    pub name: String,
    pub url: String,
}
pub type Image = Arc<[u8]>;
pub enum Job {
    Browse,
    Play(String),
    Stop,
}
pub enum Update {
    Lists(Option<Vec<Item>>),
    Cover(String, Image),
    Played(bool),
}
pub static STOP: AtomicBool = AtomicBool::new(false);
unsafe extern "C" {
    pub fn deezer_library_shutdown();
    fn deezer_library(
        ctx: *mut c_void,
        append: unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char, *const c_char),
    ) -> bool;
    fn deezer_listen(id: *const c_char) -> bool;
}
unsafe extern "C" fn append(
    ctx: *mut c_void,
    id: *const c_char,
    name: *const c_char,
    url: *const c_char,
) {
    let string = |s| unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned();
    let items = unsafe { &mut *ctx.cast::<Vec<Item>>() };
    items.push(Item {
        id: string(id),
        name: string(name),
        url: string(url),
    });
}
fn browse() -> Option<Vec<Item>> {
    let mut items = Vec::new();
    unsafe { deezer_library(std::ptr::from_mut(&mut items).cast(), append) }.then_some(items)
}
pub fn desktop(jobs: Receiver<Job>, events: Sender<crate::phone::Event>) {
    while let Ok(job) = jobs.recv() {
        if STOP.load(Ordering::Acquire) {
            break;
        }
        let update = match job {
            Job::Stop => break,
            Job::Browse => Update::Lists(browse()),
            Job::Play(id) => {
                Update::Played(CString::new(id).is_ok_and(|s| unsafe { deezer_listen(s.as_ptr()) }))
            }
        };
        if events.send(crate::phone::Event::Library(update)).is_err() {
            break;
        }
    }
}
fn thumbnail(url: &str) -> Option<CString> {
    let path = url.strip_prefix("https://cdn-images.dzcdn.net/images/")?;
    let mut parts = path.split('/');
    let (kind, key, file) = (parts.next()?, parts.next()?, parts.next()?);
    if !matches!(kind, "playlist" | "cover" | "misc" | "artist")
        || key.is_empty()
        || !key.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
        || parts.next().is_some()
        || !file.ends_with(".jpg")
    {
        return None;
    }
    CString::new(format!(
        "https://cdn-images.dzcdn.net/images/{kind}/{key}/250x250-000000-80-0-0.jpg"
    ))
    .ok()
}
unsafe extern "C" fn cancelled(_ctx: *mut c_void) -> i32 {
    STOP.load(Ordering::Acquire).into()
}
// The viewport replaces the previous work list on scroll. Retain covers only
// for the life of this session; no Deezer library data goes to disk.
pub fn images(queue: Receiver<Vec<String>>, events: Sender<crate::phone::Event>) {
    let mut cache: HashMap<String, Image> = HashMap::new();
    let mut bytes = vec![0u8; 2 * 1024 * 1024];
    while let Ok(mut wanted) = queue.recv() {
        loop {
            for next in queue.try_iter() {
                wanted = next
            }
            if STOP.load(Ordering::Acquire) {
                return;
            }
            let Some(url) = wanted.pop() else { break };
            let Some(src) = thumbnail(&url) else { continue };
            let image = if let Some(img) = cache.get(&url) {
                img.clone()
            } else {
                let n = unsafe {
                    download::fetch(
                        src.as_ptr(),
                        bytes.as_mut_ptr(),
                        bytes.len(),
                        Some(cancelled),
                        std::ptr::null_mut(),
                    )
                };
                let Some(img) = bytes.get(..n).and_then(wheel::decode) else {
                    continue;
                };
                let img: Image = img.into();
                cache.insert(url.clone(), img.clone());
                img
            };
            if events
                .send(crate::phone::Event::Library(Update::Cover(url, image)))
                .is_err()
            {
                return;
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn thumbnail_only_accepts_deezer_art() {
        assert!(
            thumbnail("https://cdn-images.dzcdn.net/images/cover/abb-ccd/500x500.jpg").is_some()
        );
        for url in [
            "file:///etc/passwd",
            "https://cdn-images.dzcdn.net.evil/images/playlist/acc/a.jpg",
            "https://cdn-images.dzcdn.net/images/playlist/../a.jpg",
        ] {
            assert!(thumbnail(url).is_none())
        }
    }
}
