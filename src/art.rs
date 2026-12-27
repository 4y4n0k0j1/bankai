use std::io::{self, Cursor, Write};

use image::{DynamicImage, ImageReader, Limits, RgbaImage, imageops::FilterType};
use ratatui::{crossterm::terminal::window_size, layout::Rect};

use crate::blade::send;

// Big enough for any preview, small enough to keep memory low
const MAX_SOURCE: u32 = 1024;
// Corner radius as a share of the shorter side
const RADIUS: f32 = 0.08;

pub struct Cover {
    source: DynamicImage,
    drawn: Option<Rect>,
}

impl Cover {
    pub fn from_bytes(data: &[u8]) -> Option<Self> {
        let mut reader = ImageReader::new(Cursor::new(data))
            .with_guessed_format()
            .ok()?;
        // Limits defend against tiny files that unpack into gigabytes
        let mut limits = Limits::default();
        limits.max_image_width = Some(8192);
        limits.max_image_height = Some(8192);
        limits.max_alloc = Some(256 * 1024 * 1024);
        reader.limits(limits);

        let mut source = reader.decode().ok()?;
        if source.width() > MAX_SOURCE || source.height() > MAX_SOURCE {
            source = source.resize(MAX_SOURCE, MAX_SOURCE, FilterType::Lanczos3);
        }
        Some(Self {
            source,
            drawn: None,
        })
    }

    pub fn reset(&mut self) {
        self.drawn = None;
    }

    pub fn show(&mut self, area: Rect) -> io::Result<()> {
        if self.drawn == Some(area) || area.width < 8 || area.height < 4 {
            return Ok(());
        }
        let size = window_size()?;
        let cell_w = u32::from(size.width / size.columns.max(1));
        let cell_h = u32::from(size.height / size.rows.max(1));
        let box_w = u32::from(area.width) * cell_w;
        let box_h = u32::from(area.height) * cell_h;
        if box_w == 0 || box_h == 0 {
            return Ok(());
        }

        // Fit inside the box without changing the picture's shape
        let scale = (box_w as f32 / self.source.width().max(1) as f32)
            .min(box_h as f32 / self.source.height().max(1) as f32);
        let width = ((self.source.width() as f32 * scale) as u32).max(1);
        let height = ((self.source.height() as f32 * scale) as u32).max(1);

        let mut picture = self
            .source
            .resize_exact(width, height, FilterType::Lanczos3)
            .to_rgba8();
        round_corners(&mut picture);

        // No cell size is given, so kitty draws it pixel for pixel
        send(area, &format!("i=2,s={width},v={height}"), &picture)?;
        self.drawn = Some(area);
        Ok(())
    }
}

// Makes pixels outside each corner's circle transparent, with a soft edge
fn round_corners(picture: &mut RgbaImage) {
    let (width, height) = (picture.width() as f32, picture.height() as f32);
    let radius = width.min(height) * RADIUS;

    for (x, y, pixel) in picture.enumerate_pixels_mut() {
        let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
        // Distance past the centre of the nearest corner circle
        let dx = (radius - px).max(px - (width - radius)).max(0.0);
        let dy = (radius - py).max(py - (height - radius)).max(0.0);
        let coverage = (radius - dx.hypot(dy) + 0.5).clamp(0.0, 1.0);
        pixel.0[3] = (f32::from(pixel.0[3]) * coverage) as u8;
    }
}

pub fn clear() -> io::Result<()> {
    let mut out = io::stdout().lock();
    out.write_all(b"\x1b_Ga=d,d=I,i=2,q=2\x1b\\")?;
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corners_are_cut_and_centre_is_kept() {
        let mut picture = RgbaImage::from_pixel(100, 100, image::Rgba([255; 4]));
        round_corners(&mut picture);
        assert_eq!(picture.get_pixel(0, 0).0[3], 0);
        assert_eq!(picture.get_pixel(50, 50).0[3], 255);
    }
}
