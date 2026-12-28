// SPDX-License-Identifier: GPL-3.0-or-later
//! Native Deezer phone screen renderer. Produces straight RGBA pixels at SDK resolution.
use std::{
    ffi::{CString, c_char, c_double, c_int, c_void},
    sync::Arc,
};

#[link(name = ":libcairo.so.2")]
unsafe extern "C" {
    fn cairo_image_surface_create_for_data(
        data: *mut u8,
        format: c_int,
        width: c_int,
        height: c_int,
        stride: c_int,
    ) -> *mut c_void;
    fn cairo_create(surface: *mut c_void) -> *mut c_void;
    fn cairo_destroy(cr: *mut c_void);
    fn cairo_surface_destroy(surface: *mut c_void);
    fn cairo_set_source_rgba(cr: *mut c_void, r: c_double, g: c_double, b: c_double, a: c_double);
    fn cairo_curve_to(cr: *mut c_void, x1: f64, y1: f64, x2: f64, y2: f64, x3: f64, y3: f64);
    fn cairo_close_path(cr: *mut c_void);
    fn cairo_fill(cr: *mut c_void);
    fn cairo_set_line_width(cr: *mut c_void, w: f64);
    fn cairo_set_line_join(cr: *mut c_void, join: c_int);
    fn cairo_stroke(cr: *mut c_void);
    fn cairo_move_to(cr: *mut c_void, x: c_double, y: c_double);
}
#[link(name = ":libpangocairo-1.0.so.0")]
unsafe extern "C" {
    fn pango_cairo_create_layout(cr: *mut c_void) -> *mut c_void;
    fn pango_cairo_show_layout(cr: *mut c_void, layout: *mut c_void);
}
#[link(name = ":libpango-1.0.so.0")]
unsafe extern "C" {
    fn pango_layout_set_text(layout: *mut c_void, text: *const c_char, len: c_int);
    fn pango_layout_set_width(layout: *mut c_void, width: c_int);
    fn pango_layout_set_ellipsize(layout: *mut c_void, mode: c_int);
    fn pango_layout_set_single_paragraph_mode(layout: *mut c_void, single: c_int);
    fn pango_layout_set_font_description(layout: *mut c_void, desc: *mut c_void);
    fn pango_font_description_from_string(s: *const c_char) -> *mut c_void;
    fn pango_font_description_free(desc: *mut c_void);
}
#[link(name = ":libgobject-2.0.so.0")]
unsafe extern "C" {
    fn g_object_unref(object: *mut c_void);
}

pub const WIDTH: usize = 512;
pub const HEIGHT: usize = 1024;
pub const VISIBLE: usize = 5;

pub struct Row {
    pub name: String,
    pub art: Option<Arc<[u8]>>,
}
#[derive(Default)]
pub struct View {
    pub playlists: bool,
    pub rows: Vec<Row>,
    pub selected: usize,
    pub first: usize,
    pub control: usize,
    pub title: String,
    pub artist: String,
    pub art: Option<Arc<[u8]>>,
    pub playing: bool,
    pub favorite: Option<bool>,
    pub position: u64,
    pub duration: u64,
    pub status: String,
    pub volume: Option<crate::phone::Volume>,
    pub keyboard: bool,
    pub vendor: ::native::input::PadVendor,
}

const BG: [u8; 4] = [14, 15, 22, 255];
const WHITE: [u8; 4] = [247, 246, 252, 255];
const MUTED: [u8; 4] = [157, 158, 177, 255];
const PURPLE: [u8; 4] = [174, 91, 255, 255];

struct Canvas {
    p: Vec<u8>,
}
impl Canvas {
    fn new() -> Self {
        Self {
            p: vec![0; WIDTH * HEIGHT * 4],
        }
    }
    fn pixel(&mut self, x: i32, y: i32, c: [u8; 4]) {
        if x < 0 || y < 0 || x >= WIDTH as i32 || y >= HEIGHT as i32 {
            return;
        }
        let i = (y as usize * WIDTH + x as usize) * 4;
        let a = c[3] as u32;
        for k in 0..3 {
            let src = if k == 0 {
                c[2]
            } else if k == 2 {
                c[0]
            } else {
                c[k]
            };
            self.p[i + k] = ((src as u32 * a + self.p[i + k] as u32 * (255 - a)) / 255) as u8
        }
        self.p[i + 3] = 255;
    }
    fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, c: [u8; 4]) {
        for yy in y.max(0)..(y + h).min(HEIGHT as i32) {
            for xx in x.max(0)..(x + w).min(WIDTH as i32) {
                self.pixel(xx, yy, c)
            }
        }
    }
    fn round(&mut self, x: i32, y: i32, w: i32, h: i32, r: i32, c: [u8; 4]) {
        let r = r.max(0).min(w / 2).min(h / 2);
        for yy in y.max(0)..(y + h).min(HEIGHT as i32) {
            for xx in x.max(0)..(x + w).min(WIDTH as i32) {
                let cx = if xx < x + r {
                    x + r
                } else if xx >= x + w - r {
                    x + w - r - 1
                } else {
                    xx
                };
                let cy = if yy < y + r {
                    y + r
                } else if yy >= y + h - r {
                    y + h - r - 1
                } else {
                    yy
                };
                if (xx - cx) * (xx - cx) + (yy - cy) * (yy - cy) <= r * r {
                    self.pixel(xx, yy, c)
                }
            }
        }
    }
    fn triangle(&mut self, cx: i32, cy: i32, r: i32, color: [u8; 4]) {
        for i in -r..=r {
            self.rect(cx - r * 2 / 3, cy + i, 1 + (r - i.abs()) * 3 / 2, 1, color);
        }
    }
    fn disc(&mut self, cx: i32, cy: i32, r: i32, c: [u8; 4]) {
        for y in -r..=r {
            for x in -r..=r {
                if x * x + y * y <= r * r {
                    self.pixel(cx + x, cy + y, c)
                }
            }
        }
    }
    fn ring(&mut self, cx: i32, cy: i32, r: i32, t: i32, c: [u8; 4]) {
        for y in -r..=r {
            for x in -r..=r {
                let d = x * x + y * y;
                if d <= r * r && d >= (r - t) * (r - t) {
                    self.pixel(cx + x, cy + y, c)
                }
            }
        }
    }
    fn line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, w: i32, c: [u8; 4]) {
        let dx = x1 - x0;
        let dy = y1 - y0;
        let n = dx.abs().max(dy.abs()).max(1);
        for i in 0..=n {
            self.disc(x0 + dx * i / n, y0 + dy * i / n, w / 2, c)
        }
    }
    fn text(&mut self, s: &str, x: i32, y: i32, size: i32, color: [u8; 4], maxw: i32) {
        unsafe {
            let surf = cairo_image_surface_create_for_data(
                self.p.as_mut_ptr(),
                0,
                WIDTH as i32,
                HEIGHT as i32,
                (WIDTH * 4) as i32,
            );
            let cr = cairo_create(surf);
            cairo_set_source_rgba(
                cr,
                color[0] as f64 / 255.,
                color[1] as f64 / 255.,
                color[2] as f64 / 255.,
                color[3] as f64 / 255.,
            );
            let layout = pango_cairo_create_layout(cr);
            let font = CString::new(format!("Noto Sans Medium {size}")).unwrap();
            let desc = pango_font_description_from_string(font.as_ptr());
            pango_layout_set_font_description(layout, desc);
            let value = CString::new(s.replace('\0', "�")).unwrap();
            pango_layout_set_text(layout, value.as_ptr(), -1);
            pango_layout_set_width(layout, maxw * 1024);
            pango_layout_set_ellipsize(layout, 3);
            pango_layout_set_single_paragraph_mode(layout, 1);
            cairo_move_to(cr, x as f64, y as f64);
            pango_cairo_show_layout(cr, layout);
            g_object_unref(layout);
            pango_font_description_free(desc);
            cairo_destroy(cr);
            cairo_surface_destroy(surf)
        }
    }
    fn art(&mut self, data: Option<&[u8]>, x: i32, y: i32, size: i32, r: i32) {
        let Some(d) = data.filter(|d| d.len() == 256 * 256 * 4) else {
            self.round(x, y, size, size, r, [36, 29, 53, 255]);
            for (i, h) in [0.30, 0.5, 0.7, 0.9, 0.65, 0.45, 0.25].iter().enumerate() {
                let bh = (size as f32 * h) as i32;
                let bx = x + size / 2 - size / 32 + (i as i32 - 3) * size / 8;
                self.round(
                    bx,
                    y + (size - bh) / 2,
                    size / 16,
                    bh,
                    (size / 32).max(1),
                    [255, 65 + i as u8 * 22, 104 + i as u8 * 18, 255],
                );
            }
            return;
        };
        for yy in 0..size {
            for xx in 0..size {
                let ix = ((yy as usize * 256 / size as usize) * 256
                    + xx as usize * 256 / size as usize)
                    * 4;
                let dx = if xx < r {
                    r - xx
                } else if xx >= size - r {
                    xx - (size - r - 1)
                } else {
                    0
                };
                let dy = if yy < r {
                    r - yy
                } else if yy >= size - r {
                    yy - (size - r - 1)
                } else {
                    0
                };
                if dx * dx + dy * dy <= r * r
                    || xx >= r && xx < size - r
                    || yy >= r && yy < size - r
                {
                    self.pixel(x + xx, y + yy, [d[ix], d[ix + 1], d[ix + 2], d[ix + 3]])
                }
            }
        }
    }
}

pub fn render(v: &View) -> Vec<u8> {
    use ::native::input::PadVendor;
    let (accept, back, first, second) = if v.keyboard {
        ("ENTER", "ESC", "SPACE", "TAB")
    } else {
        match v.vendor {
            PadVendor::PlayStation => ("×", "○", "□", "△"),
            PadVendor::Switch => ("B", "A", "Y", "X"),
            _ => ("A", "B", "X", "Y"),
        }
    };
    let mut c = Canvas::new();
    c.rect(0, 0, 512, 1024, BG);
    for (i, h) in [13, 26, 35, 23, 35, 26, 13].iter().enumerate() {
        c.round(36 + i as i32 * 6, 56 - h / 2, 4, *h, 2, PURPLE);
    }
    c.text("DEEZER", 92, 31, 24, WHITE, 220);
    use crate::phone::Volume;
    let (less, more) = if v.keyboard {
        if v.playlists {
            ("", "")
        } else {
            ("↓", "↑")
        }
    } else {
        match v.vendor {
            PadVendor::PlayStation => ("L1", "R1"),
            PadVendor::Switch => ("L", "R"),
            _ => ("LB", "RB"),
        }
    };
    let level = match v.volume {
        Some(Volume::Phone(n)) => format!("{n}%"),
        Some(Volume::Vehicle(label)) => label.to_string(),
        _ => "—".to_string(),
    };
    c.round(261, 32, 215, 48, 24, [33, 31, 46, 255]);
    c.text(less, 279, 42, 14, MUTED, 43);
    c.text(&level, 337, 41, 15, WHITE, 77);
    c.text(more, 429, 42, 14, MUTED, 43);
    c.rect(36, 111, 440, 1, [46, 47, 60, 255]);
    if v.playlists {
        c.text("PLAYLISTS", 36, 136, 25, WHITE, 440);
        if v.rows.is_empty() {
            c.text(
                if v.status.is_empty() {
                    "No playlists"
                } else {
                    &v.status
                },
                36,
                421,
                14,
                MUTED,
                440,
            );
        }
        for i in 0..VISIBLE {
            let idx = v.first + i;
            let Some(row) = v.rows.get(idx) else { continue };
            let y = 204 + i as i32 * 139;
            let active = idx == v.selected;
            if active {
                c.round(25, y - 12, 462, 125, 18, [36, 28, 51, 255]);
                c.round(25, y - 12, 4, 125, 2, PURPLE)
            }
            c.art(row.art.as_deref(), 42, y, 98, 14);
            c.text(
                &row.name,
                158,
                y + 27,
                18,
                if active { WHITE } else { [224, 224, 235, 255] },
                276,
            );
            c.disc(
                451,
                y + 47,
                17,
                if active { PURPLE } else { [45, 44, 58, 255] },
            );
            c.triangle(452, y + 47, 7, WHITE)
        }
        c.rect(36, 919, 440, 1, [46, 47, 60, 255]);
        c.text(
            &format!("{} PLAYLISTS", v.rows.len()),
            36,
            931,
            10,
            MUTED,
            190,
        );
        c.text(
            &format!("↑↓ SELECT    {accept} PLAY    ←→ PAGE    {back} BACK"),
            36,
            968,
            11,
            WHITE,
            440,
        );
    } else {
        c.art(v.art.as_deref(), 60, 150, 392, 25);
        c.text(&v.title, 48, 572, 29, WHITE, 416);
        c.text(&v.artist, 48, 614, 21, MUTED, 416);
        let dur = v.duration.max(1);
        let width = (v.position.min(dur).saturating_mul(416) / dur) as i32;
        c.round(48, 682, 416, 5, 2, [53, 54, 68, 255]);
        c.round(48, 682, width, 5, 2, PURPLE);
        c.text(&time(v.position), 48, 703, 14, MUTED, 75);
        c.text(&time(v.duration), 400, 703, 14, MUTED, 64);
        let xs = [83, 198, 314, 429];
        for (i, &x) in xs.iter().enumerate() {
            let r = if i == 1 { 39 } else { 31 };
            c.disc(
                x,
                802,
                r,
                if v.control == i {
                    [52, 36, 73, 255]
                } else {
                    [28, 29, 42, 255]
                },
            );
            if v.control == i {
                c.ring(x, 802, r, 2, PURPLE)
            }
            match i {
                0 => {
                    c.line(x + 8, 791, x - 3, 802, 3, WHITE);
                    c.line(x - 3, 802, x + 8, 813, 3, WHITE);
                    c.rect(x - 15, 791, 3, 22, WHITE)
                }
                1 if v.playing => {
                    c.round(x - 11, 790, 7, 24, 2, WHITE);
                    c.round(x + 4, 790, 7, 24, 2, WHITE)
                }
                1 => c.triangle(x + 2, 802, 13, WHITE),
                2 => {
                    c.line(x - 8, 791, x + 3, 802, 3, WHITE);
                    c.line(x + 3, 802, x - 8, 813, 3, WHITE);
                    c.rect(x + 11, 791, 3, 22, WHITE)
                }
                _ => match v.favorite {
                    Some(on) => heart(&mut c, x, 802, on),
                    None => {
                        for i in -1..=1 {
                            c.disc(x + i * 10, 802, 3, MUTED)
                        }
                    }
                },
            }
        }
        let labels = [
            "PREV",
            if v.playing { "PAUSE" } else { "PLAY" },
            "NEXT",
            match v.favorite {
                Some(true) => "SAVED",
                Some(false) => "SAVE",
                None => "…",
            },
        ];
        for i in 0..4 {
            c.text(
                labels[i],
                xs[i] - 24,
                859,
                11,
                if v.control == i { WHITE } else { MUTED },
                70,
            )
        }
        c.rect(36, 919, 440, 1, [46, 47, 60, 255]);
        c.text(&format!("{second}  PLAYLISTS"), 36, 929, 12, WHITE, 210);
        c.text(
            &format!("←→ NAVIGATE     {accept} SELECT     {back} BACK"),
            36,
            968,
            11,
            MUTED,
            440,
        );
        c.text(
            &match v.favorite {
                Some(true) => format!("{first}  REMOVE FAVORITE"),
                Some(false) => format!("{first}  ADD FAVORITE"),
                None => "CHECKING FAVORITES…".into(),
            },
            222,
            929,
            11,
            if v.favorite.is_some() { WHITE } else { MUTED },
            262,
        );
    }
    if !v.status.is_empty() && (!v.playlists || !v.rows.is_empty()) {
        c.round(30, 988, 452, 25, 9, [30, 31, 43, 255]);
        c.text(&v.status, 42, 991, 10, MUTED, 428)
    }
    for px in c.p.as_chunks_mut::<4>().0 {
        px.swap(0, 2)
    }
    c.p
}
// Cache only the left half of the Cairo coverage mask. Use it for both
// sides so asymmetric rasterizer rounding cannot move the point off center.
type HalfHeart = [[u8; 20]; 37];
fn outline(on: bool) -> HalfHeart {
    let mut mask = [[0u8; 20]; 37];
    let (x, y) = (18.5, 18.5);
    unsafe {
        // CAIRO_FORMAT_A8 with its stride rounded up to four bytes.
        let surface = cairo_image_surface_create_for_data(mask.as_mut_ptr().cast(), 2, 19, 37, 20);
        let cr = cairo_create(surface);
        cairo_move_to(cr, x, y + 14.);
        cairo_curve_to(cr, x - 3., y + 11., x - 16., y + 3., x - 16., y - 5.);
        cairo_curve_to(cr, x - 16., y - 15., x - 5., y - 17., x, y - 9.);
        cairo_curve_to(cr, x + 5., y - 17., x + 16., y - 15., x + 16., y - 5.);
        cairo_curve_to(cr, x + 16., y + 3., x + 3., y + 11., x, y + 14.);
        cairo_close_path(cr);
        if on {
            cairo_fill(cr);
        } else {
            cairo_set_line_width(cr, 2.5);
            cairo_set_line_join(cr, 1);
            cairo_stroke(cr);
        }
        cairo_destroy(cr);
        cairo_surface_destroy(surface);
    }
    mask
}
fn heart(c: &mut Canvas, x: i32, y: i32, on: bool) {
    use std::sync::OnceLock;
    static MASKS: [OnceLock<HalfHeart>; 2] = [const { OnceLock::new() }; 2];
    let mask = MASKS[on as usize].get_or_init(|| outline(on));
    for (row, data) in mask.iter().enumerate() {
        for dx in -18i32..=18 {
            let a = data[18 - dx.unsigned_abs() as usize];
            if a != 0 {
                c.pixel(
                    x + dx,
                    y + row as i32 - 18,
                    if on {
                        [255, 65, 112, a]
                    } else {
                        [255, 255, 255, a]
                    },
                )
            }
        }
    }
}
fn time(ms: u64) -> String {
    format!("{}:{:02}", ms / 60000, (ms / 1000) % 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn both_heart_states_are_centered_and_antialiased() {
        for on in [true, false] {
            let mut canvas = Canvas::new();
            heart(&mut canvas, 32, 32, on);
            let coverage = |x: usize, y: usize| canvas.p[(y * WIDTH + x) * 4 + 2];
            assert_eq!(coverage(32, 32), if on { 255 } else { 0 });
            let mut partial = false;
            for y in 10..54 {
                for i in 1..22 {
                    let a = coverage(32 - i, y);
                    let b = coverage(32 + i, y);
                    partial |= a > 0 && a < 255;
                    assert_eq!(a, b);
                }
            }
            assert!(partial);
        }
    }
}
