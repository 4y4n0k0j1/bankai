use std::io::{self, Cursor, Write};

use image::{ImageReader, Limits, imageops::FilterType};
use ratatui::layout::Rect;

use crate::blade::send;

pub struct Cover {
    rgba: Vec<u8>,
    drawn: Option<Rect>,
}

impl Cover {
    pub fn from_bytes(data: &[u8]) -> Option<Self> {
        let mut reader = ImageReader::new(Cursor::new(data))
            .with_guessed_format()
            .ok()?;
        let mut limits = Limits::default();
        limits.max_image_width = Some(4096);
        limits.max_image_height = Some(4096);
        limits.max_alloc = Some(64 * 1024 * 1024);
        reader.limits(limits);

        let image = reader.decode().ok()?;
        let rgba = image
            .resize_to_fill(256, 256, FilterType::Triangle)
            .to_rgba8();
        Some(Self {
            rgba: rgba.into_raw(),
            drawn: None,
        })
    }

    pub fn reset(&mut self) {
        self.drawn = None;
    }

    pub fn show(&mut self, area: Rect) -> io::Result<()> {
        if self.drawn == Some(area) || area.width < 16 || area.height < 8 {
            return Ok(());
        }
        send(area, "i=2,s=256,v=256,c=16,r=8", &self.rgba)?;
        self.drawn = Some(area);
        Ok(())
    }
}

pub fn clear() -> io::Result<()> {
    let mut out = io::stdout().lock();
    out.write_all(b"\x1b_Ga=d,d=I,i=2,q=2\x1b\\")?;
    out.flush()
}
