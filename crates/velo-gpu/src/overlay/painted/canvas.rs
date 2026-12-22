// Painted overlay blend canvas.
//! Our F3 panel as the user drew it: two translucent bars over the picture, Windows'
//! own fonts (Segoe UI, and a narrow Bahnschrift where asked for, smoothed), drawn into a premultiplied RGBA picture on the processor and
//! blended over the swap chain's buffer by a small pixel program (the panel of `hud.rs` used to
//! be copied over the picture, which cannot be translucent).

use std::cell::RefCell;
use std::collections::HashMap;
use std::mem;
use std::ptr;
use std::rc::Rc;
use windows_sys::Win32;

/// How much larger the figures (Bahnschrift) are drawn than the size asked.
pub(crate) const FIGURES: f32 = 1.18;

/// A premultiplied RGBA picture (bytes R, G, B, A).
pub(crate) struct Canvas {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
    /// The face of the texts from here on.
    pub face: Face,
    /// The layout's scale (pixels a reference unit): figures up to 21 units are drawn larger.
    pub k: f32,
}

/// A text's face: Segoe UI, or Windows' own Bahnschrift, semibold and a little narrow (Segoe UI
/// where Windows has not got it).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum Face {
    #[default]
    Plain,
    Names,
}

impl Face {
    /// The name Windows knows it by, and gives back.
    fn name(self) -> &'static str {
        match self {
            Face::Plain => "Verdana",
            Face::Names => "Bahnschrift SemiBold Condensed",
        }
    }
}

/// Horizontal placement of a text.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Align {
    Left,
}

impl Canvas {
    pub fn new(w: u32, number: u32) -> Canvas {
        Canvas {
            w,
            h: number,
            px: vec![0; (w * number * 4) as usize],
            face: Face::Plain,
            k: 1.0,
        }
    }

    /// `color` at `alpha` over what is there, at one pixel.
    fn put(&mut self, x: i32, y: i32, [r, g, b]: [u8; 3], alpha: f32) {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 || alpha <= 0.0 {
            return;
        }
        let a = alpha.min(1.0);
        let i = ((y as u32 * self.w + x as u32) * 4) as usize;
        let keep = 1.0 - a;
        let p = &mut self.px[i..i + 4];
        p[0] = (f32::from(r) * a + f32::from(p[0]) * keep).round() as u8;
        p[1] = (f32::from(g) * a + f32::from(p[1]) * keep).round() as u8;
        p[2] = (f32::from(b) * a + f32::from(p[2]) * keep).round() as u8;
        p[3] = (255.0 * a + f32::from(p[3]) * keep).round() as u8;
    }

    /// `text` in Segoe UI of `size` pixels and `weight` (400 normal, 600 semibold, 700 bold),
    /// its cell's top at `y`; returns its width.
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    pub fn text(
        &mut self,
        x: f32,
        y: f32,
        size: f32,
        weight: i32,
        color: [u8; 3],
        alpha: f32,
        alignment: Align,
        contents: &str,
    ) -> f32 {
        // (Bahnschrift's condensed figures look smaller than Verdana's labels at one size.)
        let size = if weight >= 600 && size <= 18.0 * self.k {
            size * FIGURES
        } else {
            size
        };
        let Some(located) = GDI.with(|g| {
            let mut g = g.borrow_mut();
            let or_insert_with = g.get_or_insert_with(Gdi::new);
            // (As the settings menu: figures and headings in Bahnschrift, the rest in Verdana.)
            or_insert_with.choose(if weight >= 600 {
                Face::Names
            } else {
                self.face
            });
            or_insert_with.cached(size, weight, contents)
        }) else {
            return 0.0;
        };
        let (w, h, bit_mask) = (located.0, located.1, &located.2);
        let x0 = match alignment {
            Align::Left => x,
        }
        .round() as i32;
        // (Bahnschrift's letters sit higher in their cell: the same middle as Segoe UI's.)
        let lower = if narrow_here(if weight >= 600 {
            Face::Names
        } else {
            self.face
        }) {
            size * 0.08
        } else {
            0.0
        };
        let y0 = (y + lower).round() as i32;
        // A dark halo first (below and to the right, and a lighter one on the other sides), so that
        // small text reads over a bright picture and over a grey one (no backdrop).
        let off = (size / 14.0).round().max(1.0) as i32;
        for (dx, dy, c, a) in [
            (off, off, [0u8, 0, 0], 0.80 * alpha),
            (off, 0, [0u8, 0, 0], 0.55 * alpha),
            (0, off, [0u8, 0, 0], 0.55 * alpha),
            (-off, 0, [0u8, 0, 0], 0.30 * alpha),
            (0, -off, [0u8, 0, 0], 0.30 * alpha),
            (0, 0, color, alpha),
        ] {
            for index in 0..h {
                for xx in 0..w {
                    let m = bit_mask[(index * w + xx) as usize];
                    if m > 0 {
                        self.put(
                            x0 + xx as i32 + dx,
                            y0 + index as i32 + dy,
                            c,
                            a * f32::from(m) / 255.0,
                        );
                    }
                }
            }
        }
        w as f32
    }
}

/// Whether this thread's GDI draws `face` in one of Bahnschrift's.
fn narrow_here(face: Face) -> bool {
    face != Face::Plain
        && GDI.with(|g| {
            g.borrow()
                .as_ref()
                .is_some_and(|value| value.found.get(&face) == Some(&true))
        })
}

fn is_digit(unit: u16) -> bool {
    (u16::from(b'0')..=u16::from(b'9')).contains(&unit)
}

/// Whether a text is laid out digit by digit: Segoe UI's semibold digits differ in width (its
/// regular and bold ones do not). (Not with a surrogate pair, which must not be split.)
fn tabular(weight: i32, wide: &[u16]) -> bool {
    weight == 600
        && wide.iter().any(|&this_wide| is_digit(this_wide))
        && !wide
            .iter()
            .any(|this_wide| (0xD800..0xE000).contains(this_wide))
}

thread_local! {
    static GDI: RefCell<Option<Gdi>> = const { RefCell::new(None) };
}

/// A memory device context with a 32-bit picture to draw text into, and the fonts made so far.
struct Gdi {
    dc: Win32::Graphics::Gdi::HDC,
    bits: *mut u8,
    bitmap: Win32::Graphics::Gdi::HBITMAP,
    bw: u32,
    bh: u32,
    fonts: Vec<((Face, u32, i32), Win32::Graphics::Gdi::HFONT)>,
    /// The face of the texts now, and which of the narrow ones Windows has (each asked once).
    face: Face,
    found: HashMap<Face, bool>,
    /// Texts drawn before (labels repeat every picture; numbers often do).
    cache: HashMap<(Face, u32, i32, String), Rc<(u32, u32, Vec<u8>)>>,
}

impl Drop for Gdi {
    /// The painting thread ends with its panel: what it made is given back.
    fn drop(&mut self) {
        use windows_sys::Win32::Graphics::Gdi::{DeleteDC, DeleteObject};
        // SAFETY: our DC, deleted first so that nothing of ours is selected into a live one,
        // then the bitmap and the fonts we made; none is used after.
        unsafe {
            DeleteDC(self.dc);
            DeleteObject(self.bitmap);
            for &(_, font) in &self.fonts {
                DeleteObject(font);
            }
        }
    }
}

impl Gdi {
    fn new() -> Gdi {
        use windows_sys::Win32::Graphics::Gdi::*;
        let (bw, bh) = (4096u32, 512u32);
        // SAFETY: a memory DC and a DIB section of our own, selected into it for the run.
        unsafe {
            let dc = CreateCompatibleDC(ptr::null_mut());
            let mut bitmapinfo: BITMAPINFO = mem::zeroed();
            bitmapinfo.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            bitmapinfo.bmiHeader.biWidth = bw as i32;
            bitmapinfo.bmiHeader.biHeight = -(bh as i32);
            bitmapinfo.bmiHeader.biPlanes = 1;
            bitmapinfo.bmiHeader.biBitCount = 32;
            bitmapinfo.bmiHeader.biCompression = BI_RGB;
            let mut bit_pattern = ptr::null_mut();
            let bmp = CreateDIBSection(
                dc,
                &bitmapinfo,
                DIB_RGB_COLORS,
                &mut bit_pattern,
                ptr::null_mut(),
                0,
            );
            SelectObject(dc, bmp);
            SetBkMode(dc, TRANSPARENT as i32);
            SetTextColor(dc, 0x00FF_FFFF);
            Gdi {
                dc,
                bits: bit_pattern.cast(),
                bitmap: bmp,
                bw,
                bh,
                fonts: Vec::new(),
                face: Face::Plain,
                found: HashMap::new(),
                cache: HashMap::new(),
            }
        }
    }

    /// The face for the texts from here on: `face` if Windows gives it (it gives another for a
    /// name it has not got, which is asked back), else Segoe UI.
    fn choose(&mut self, face: Face) {
        use windows_sys::Win32::Graphics::Gdi::GetTextFaceW;
        if face != Face::Plain && !self.found.contains_key(&face) {
            self.face = face;
            self.font(20.0, 400);
            let mut name = [0u16; 64];
            // SAFETY: our DC, with the font just selected; the buffer and its length.
            let n = unsafe { GetTextFaceW(self.dc, name.len() as i32, name.as_mut_ptr()) };
            let actual = String::from_utf16_lossy(&name[..(n.max(0) as usize).min(name.len())]);
            self.found
                .insert(face, actual.trim_end_matches('\0') == face.name());
        }
        let here = self.found.get(&face) == Some(&true);
        self.face = if here { face } else { Face::Plain };
    }

    fn font(&mut self, size: f32, weight: i32) {
        use windows_sys::Win32::Graphics::Gdi::*;
        let lookup_key = (self.face, size.round() as u32, weight);
        let font = match self
            .fonts
            .iter()
            .find(|this_font| this_font.0 == lookup_key)
        {
            Some(this_fonts) => this_fonts.1,
            None => {
                let face: Vec<u16> = self.face.name().encode_utf16().chain([0]).collect();
                // SAFETY: a plain font creation; kept for the run.
                let f = unsafe {
                    CreateFontW(
                        -(lookup_key.1 as i32),
                        0,
                        0,
                        0,
                        weight,
                        0,
                        0,
                        0,
                        u32::from(DEFAULT_CHARSET),
                        u32::from(OUT_TT_PRECIS),
                        u32::from(CLIP_DEFAULT_PRECIS),
                        u32::from(ANTIALIASED_QUALITY),
                        u32::from(VARIABLE_PITCH | FF_SWISS),
                        face.as_ptr(),
                    )
                };
                self.fonts.push((lookup_key, f));
                f
            }
        };
        // SAFETY: our DC and a font of ours.
        unsafe { SelectObject(self.dc, font) };
    }

    /// How many times as large a text of `size` is drawn before it is brought down: GDI fits
    /// small letters to the pixels, which opened holes in words ("Tem p"); drawn large and
    /// averaged down they keep their shapes. Less for a text too tall for the picture.
    fn times(&self, size: f32) -> u32 {
        (self.bh / (size.round().max(1.0) as u32 * 2)).clamp(1, 4)
    }

    /// Where each character of `wide` goes in the font selected when every digit takes the same
    /// room (a narrower one in its middle), and the whole width: a live figure
    /// keeps its size and place as it changes.
    fn places(&self, wide: &[u16]) -> (Vec<i32>, u32) {
        use windows_sys::Win32::Graphics::Gdi::GetTextExtentPoint32W;
        let width = |unit: u16| {
            let mut size = Win32::Foundation::SIZE::default();
            // SAFETY: our DC; one character.
            unsafe { GetTextExtentPoint32W(self.dc, &unit, 1, &mut size) };
            size.cx.max(0)
        };
        let cell = (u16::from(b'0')..=u16::from(b'9'))
            .map(width)
            .max()
            .unwrap_or(0);
        let mut x = 0;
        let places = wide
            .iter()
            .map(|&unit| {
                let owned = width(unit);
                let space_left = if is_digit(unit) { cell } else { owned };
                let location = x + (space_left - owned) / 2;
                x += space_left;
                location
            })
            .collect();
        (places, x.max(0) as u32)
    }

    /// [`Gdi::draw`], kept: a text drawn before is not drawn again.
    fn cached(
        &mut self,
        size: f32,
        weight: i32,
        contents: &str,
    ) -> Option<Rc<(u32, u32, Vec<u8>)>> {
        let lookup_key = (
            self.face,
            (size * 4.0).round() as u32,
            weight,
            contents.to_owned(),
        );
        if let Some(located) = self.cache.get(&lookup_key) {
            return Some(located.clone());
        }
        if self.cache.len() > 2000 {
            self.cache.clear();
        }
        let created = Rc::new(self.draw(size, weight, contents)?);
        self.cache.insert(lookup_key, created.clone());
        Some(created)
    }

    /// The text's coverage, one byte a pixel: (width, height, mask).
    fn draw(&mut self, size: f32, weight: i32, contents: &str) -> Option<(u32, u32, Vec<u8>)> {
        use windows_sys::Win32::Graphics::Gdi::*;
        if self.dc.is_null() || self.bits.is_null() || contents.is_empty() {
            return None;
        }
        let times = self.times(size);
        self.font(size.round() * times as f32, weight);
        let wide: Vec<u16> = contents.encode_utf16().collect();
        let mut sz = Win32::Foundation::SIZE::default();
        // SAFETY: our DC, its DIB's memory (bw x bh x 4 bytes), the string and its length.
        unsafe {
            GetTextExtentPoint32W(self.dc, wide.as_ptr(), wide.len() as i32, &mut sz);
            let places =
                (self.face == Face::Plain && tabular(weight, &wide)).then(|| self.places(&wide));
            if let Some((_, total)) = &places {
                sz.cx = *total as i32;
            }
            // The picture's size once brought down (a little room right and under for what
            // reaches past the text's own), and the large one that gives it.
            let (w, h) = (
                ((sz.cx.max(1) as u32).div_ceil(times) + 4).min(self.bw / times),
                ((sz.cy.max(1) as u32).div_ceil(times) + 2).min(self.bh / times),
            );
            let (lw, lh) = (w * times, h * times);
            for table_row in 0..lh {
                ptr::write_bytes(
                    self.bits.add((table_row * self.bw * 4) as usize),
                    0,
                    (lw * 4) as usize,
                );
            }
            if let Some((places, _)) = &places {
                for (unit, &place) in wide.iter().zip(places) {
                    TextOutW(self.dc, place, 0, unit, 1);
                }
            } else {
                TextOutW(self.dc, 0, 0, wide.as_ptr(), wide.len() as i32);
            }
            GdiFlush();
            let mut running_sum = vec![0u32; (w * h) as usize];
            for table_row in 0..lh {
                for column in 0..lw {
                    let add_result = self.bits.add(((table_row * self.bw + column) * 4) as usize);
                    let cover = (*add_result)
                        .max(*add_result.add(1))
                        .max(*add_result.add(2));
                    running_sum[((table_row / times) * w + column / times) as usize] +=
                        u32::from(cover);
                }
            }
            // (Thin strokes averaged down look faint: lifted a little.)
            let entire = (times * times * 255) as f32;
            let bit_mask = running_sum
                .iter()
                .map(|&this_sum| ((this_sum as f32 / entire).powf(0.8) * 255.0).round() as u8)
                .collect();
            Some((w, h, bit_mask))
        }
    }
}
