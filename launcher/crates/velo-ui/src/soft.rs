use std::fs::File;
use std::io;
use std::io::Cursor;
use std::io::{BufWriter, Write};
use std::path::Path;

use crate::raster::Image;

pub fn encode_png(picture: &Image, output: impl Write) -> Result<(), png::EncodingError> {
    let mut enc = png::Encoder::new(output, picture.width, picture.height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
    let mut w = enc.write_header()?;
    w.write_image_data(&picture.rgba)?;
    w.finish()
}

pub fn write_png(picture: &Image, file_path: &Path) -> io::Result<()> {
    let file = File::create(file_path)?;
    encode_png(picture, BufWriter::new(file)).map_err(io::Error::other)
}

pub fn decode_png(raw_bytes: &[u8]) -> Result<Image, png::DecodingError> {
    let mut dec = png::Decoder::new(Cursor::new(raw_bytes));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = dec.read_info()?;
    let mut buffer = vec![0; reader.output_buffer_size().unwrap_or(0)];
    let details = reader.next_frame(&mut buffer)?;
    buffer.truncate(details.buffer_size());
    let (w, h) = (details.width, details.height);
    let rgba = match details.color_type {
        png::ColorType::Rgba => buffer,
        png::ColorType::Rgb => buffer
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|item| [item[0], item[1], item[2], 255])
            .collect(),
        png::ColorType::GrayscaleAlpha => buffer
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|item| [item[0], item[0], item[0], item[1]])
            .collect(),
        _ => buffer
            .iter()
            .flat_map(|&this_buffer| [this_buffer, this_buffer, this_buffer, 255])
            .collect(),
    };
    Ok(Image {
        width: w,
        height: h,
        rgba,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_round_trips_exact_bytes() {
        let mut picture = Image::new(7, 3);
        for (index, v) in picture.rgba.iter_mut().enumerate() {
            *v = (index * 37 % 256) as u8;
        }
        let mut raw_bytes = Vec::new();
        encode_png(&picture, &mut raw_bytes).unwrap();
        assert_eq!(decode_png(&raw_bytes).unwrap(), picture);
    }
}
