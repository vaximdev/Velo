//! Launcher and Steam library artwork: the Velo marks, and any loose images
//! the player supplies. Nothing is downloaded or read out of game archives.

use super::*;
use image::{
    DynamicImage, ImageFormat, ImageReader, Limits, Rgba, RgbaImage,
    imageops::{self, FilterType},
};
use std::{io::Cursor, sync::OnceLock};

/// Steam grid slots: name, file suffix, width, height.
pub const SLOTS: [(&str, &str, u32, u32); 5] = [
    ("portrait", "p", 600, 900),
    ("wide", "", 920, 430),
    ("hero", "_hero", 3840, 1240),
    ("logo", "_logo", 1280, 720),
    ("icon", "_icon", 256, 256),
];

const EXTENSIONS: [&str; 3] = ["png", "jpg", "jpeg"];
const MAX_FILE: u64 = 32 << 20;

static WORDMARK: &[u8] = include_bytes!("../../../assets/brand/velo-logo.png");
static MARK: &[u8] = include_bytes!("../../../assets/brand/velo-mark.png");

fn embedded(cell: &'static OnceLock<RgbaImage>, png: &[u8]) -> &'static RgbaImage {
    cell.get_or_init(|| {
        image::load_from_memory_with_format(png, ImageFormat::Png)
            .expect("embedded brand image is a valid PNG")
            .into_rgba8()
    })
}

/// The full Velo logo, white on transparent.
pub fn wordmark() -> &'static RgbaImage {
    static IMAGE: OnceLock<RgbaImage> = OnceLock::new();
    embedded(&IMAGE, WORDMARK)
}

/// The V on its own, square, white on transparent.
pub fn mark() -> &'static RgbaImage {
    static IMAGE: OnceLock<RgbaImage> = OnceLock::new();
    embedded(&IMAGE, MARK)
}

/// Pastes `source` centred on `at`, `width` pixels wide and `strength` opaque.
fn stamp(
    canvas: &mut RgbaImage,
    source: &RgbaImage,
    width: f32,
    location: [f32; 2],
    strength: f32,
) {
    let height = width * source.height() as f32 / source.width() as f32;
    let (w, h) = ((width as u32).max(1), (height as u32).max(1));
    let mut scaled = imageops::resize(source, w, h, FilterType::Lanczos3);
    for pixel in scaled.pixels_mut() {
        pixel[3] = (pixel[3] as f32 * strength) as u8;
    }
    let left = location[0] - w as f32 * 0.5;
    let top = location[1] - h as f32 * 0.5;
    imageops::overlay(canvas, &scaled, left as i64, top as i64);
}

/// Library artwork for players who have not supplied their own.
fn house_art(name: &str, w: u32, number: u32) -> RgbaImage {
    let (fw, fh) = (w as f32, number as f32);
    let middle = [fw * 0.5, fh * 0.5];
    if name == "logo" {
        let mut canvas = RgbaImage::new(w, number);
        stamp(&mut canvas, wordmark(), fw * 0.86, middle, 1.);
        return canvas;
    }
    // Near-black, a little lighter towards the top.
    let mut canvas = RgbaImage::from_fn(w, number, |_, y| {
        let v = 11 + (14. * (1. - y as f32 / fh).powi(2)) as u8;
        Rgba([v, v, v + 1, 255])
    });
    match name {
        "icon" => stamp(&mut canvas, mark(), fw * 0.7, middle, 1.),
        "hero" => stamp(&mut canvas, mark(), fh * 1.5, [fw * 0.7, middle[1]], 0.1),
        _ => {
            stamp(&mut canvas, mark(), fw.max(fh) * 0.95, middle, 0.05);
            stamp(&mut canvas, wordmark(), fw * 0.7, middle, 1.);
        }
    }
    canvas
}

fn decode(raw_bytes: Vec<u8>, maximum: [u32; 2], maximum_allocation: u64) -> Result<DynamicImage> {
    let mut limits = Limits::default();
    limits.max_image_width = Some(maximum[0]);
    limits.max_image_height = Some(maximum[1]);
    limits.max_alloc = Some(maximum_allocation);
    let mut reader = ImageReader::new(Cursor::new(raw_bytes)).with_guessed_format()?;
    reader.limits(limits);
    Ok(reader.decode()?)
}

/// Fits logos and icons inside the slot; crops everything else to fill it.
fn fill_slot(source: &DynamicImage, name: &str, w: u32, number: u32) -> RgbaImage {
    if matches!(name, "logo" | "icon") {
        let fitted = source.resize(w, number, FilterType::Lanczos3).to_rgba8();
        let mut canvas = RgbaImage::new(w, number);
        let (left, top) = ((w - fitted.width()) / 2, (number - fitted.height()) / 2);
        imageops::overlay(&mut canvas, &fitted, left.into(), top.into());
        return canvas;
    }
    let (sw, sh) = (source.width(), source.height());
    let cw = sw.min(sh * w / number).max(1);
    let character = sh.min(sw * number / w).max(1);
    source
        .crop_imm((sw - cw) / 2, (sh - character) / 2, cw, character)
        .resize_exact(w, number, FilterType::Lanczos3)
        .into_rgba8()
}

fn first_supplied(roots: &[PathBuf], name: &str) -> Result<Option<PathBuf>> {
    for root in roots {
        for ext in EXTENSIONS {
            let file_path = root.join(format!("{name}.{ext}"));
            clean(&file_path)?;
            if file_path.try_exists()? {
                return Ok(Some(file_path));
            }
        }
    }
    Ok(None)
}

/// PNG for one Steam slot, from the player's own image when there is one.
pub fn render(roots: &[PathBuf], name: &str, w: u32, number: u32) -> Result<Vec<u8>> {
    let art = match first_supplied(roots, name)? {
        Some(file_path) => {
            let source = decode(read(&file_path, MAX_FILE)?, [16384; 2], 256 << 20)?;
            ensure!(source.width() > 0 && source.height() > 0);
            fill_slot(&source, name, w, number)
        }
        None => house_art(name, w, number),
    };
    let mut cursor = Cursor::new(Vec::new());
    art.write_to(&mut cursor, ImageFormat::Png)?;
    Ok(cursor.into_inner())
}

/// Where to look for the player's artwork, most specific first: beside the
/// launcher, beside the game, then the launcher's own state folder.
pub fn search_dirs(
    root: &Path,
    game_folder: Option<&Path>,
    state_art: Option<&Path>,
) -> Vec<PathBuf> {
    let beside_game = game_folder
        .into_iter()
        .flat_map(|game| ["artwork", "Artwork"].map(|sub| game.join(sub)));
    let current_state = match state_art {
        Some(folder) => Some(folder.to_path_buf()),
        None => state_dir().ok().map(|base| base.join("art")),
    };
    let mut folders = vec![root.join("artwork")];
    for folder in beside_game.chain(current_state) {
        if !folders.contains(&folder) {
            folders.push(folder);
        }
    }
    folders
}

/// First readable `<stem>.png`, `.jpg` or `.jpeg` in `dirs`. Unreadable or
/// oversized files are passed over.
pub fn load_custom_image(folders: &[PathBuf], stem: &str) -> Option<DynamicImage> {
    folders
        .iter()
        .flat_map(|folder| EXTENSIONS.map(|ext| folder.join(format!("{stem}.{ext}"))))
        .filter(|file_path| clean(file_path).is_ok() && file_path.is_file())
        .filter_map(|file_path| read(&file_path, MAX_FILE).ok())
        .find_map(|payload| decode(payload, [5120, 4096], 96 << 20).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_first() {
        let folder = tempfile::tempdir().unwrap();
        let colour = Rgba([2, 4, 6, 255]);
        RgbaImage::from_pixel(80, 30, colour)
            .save(folder.path().join("wide.png"))
            .unwrap();
        let png = render(&[folder.path().into()], "wide", 100, 60).unwrap();
        let art = image::load_from_memory(&png).unwrap().to_rgba8();
        assert_eq!(*art.get_pixel(50, 30), colour);
        assert_eq!(art.dimensions(), (100, 60));
    }

    #[test]
    fn house_art_fills_every_slot_and_only_the_logo_is_transparent() {
        for (name, _, w, h) in SLOTS {
            let (w, h) = (w / 4, h / 4);
            let art = house_art(name, w, h);
            assert_eq!(art.dimensions(), (w, h));
            let corner = if name == "logo" { 0 } else { 255 };
            assert_eq!(art.get_pixel(0, 0)[3], corner, "{name}");
            assert!(
                art.pixels().any(|item| item[3] > 0 && item[0] > 30),
                "{name}"
            );
        }
    }
}
