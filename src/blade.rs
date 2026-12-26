use std::io::{self, Write};

use base64::{Engine, engine::general_purpose::STANDARD};
use ratatui::crossterm::{cursor::MoveTo, queue, terminal::window_size};
use ratatui::layout::Rect;

const CHUNK: usize = 4096;
const BLACK: [u8; 3] = [0x08, 0x08, 0x0A];
const CHARCOAL: [u8; 3] = [0x2A, 0x2C, 0x31];
const RIM: [u8; 3] = [0x6E, 0x74, 0x80];
const GLOW: [u8; 3] = [0xD6, 0xB2, 0x5E];

pub struct Blade {
    pub enabled: bool,
    drawn: Option<(Rect, u32, u32)>,
    sheath: f32,
}

pub fn send(area: Rect, header: &str, rgba: &[u8]) -> io::Result<()> {
    let data = STANDARD.encode(rgba);
    let mut out = io::stdout().lock();
    queue!(out, MoveTo(area.x, area.y))?;

    let total = data.len().div_ceil(CHUNK);
    for (i, chunk) in data.as_bytes().chunks(CHUNK).enumerate() {
        let more = u8::from(i + 1 < total);
        if i == 0 {
            write!(out, "\x1b_Ga=T,f=32,p=1,C=1,q=2,{header},m={more};")?;
        } else {
            write!(out, "\x1b_Gq=2,m={more};")?;
        }
        out.write_all(chunk)?;
        out.write_all(b"\x1b\\")?;
    }
    out.flush()
}

impl Blade {
    pub fn new() -> Self {
        let kitty = std::env::var("TERM").is_ok_and(|term| term == "xterm-kitty");
        let pixels = window_size().is_ok_and(|s| s.width > 0 && s.height > 0);
        Self {
            enabled: kitty && pixels,
            drawn: None,
            sheath: 0.0,
        }
    }

    pub fn reset(&mut self) {
        self.drawn = None;
    }

    pub fn show(&mut self, area: Rect, hilt_cols: u16, ratio: f64, paused: bool) -> io::Result<()> {
        if !self.enabled || area.is_empty() {
            return Ok(());
        }
        let size = window_size()?;
        let cell_w = u32::from(size.width / size.columns.max(1));
        let width = u32::from(area.width) * cell_w;
        let height = u32::from(area.height) * u32::from(size.height / size.rows.max(1));
        let hilt = u32::from(hilt_cols) * cell_w;
        let played = hilt + (f64::from(width.saturating_sub(hilt)) * ratio) as u32;
        let step = if paused { 0.12 } else { -0.12 };
        self.sheath = (self.sheath + step).clamp(0.0, 1.0);
        let mouth = width - (width.saturating_sub(hilt) as f32 * self.sheath) as u32;

        if self.drawn == Some((area, played, mouth)) {
            return Ok(());
        }
        // send the image to the terminal
        let header = format!("i=1,s={width},v={height}");
        send(area, &header, &render(width, height, hilt, played, mouth))?;

        self.drawn = Some((area, played, mouth));

        Ok(())
    }

    pub fn clear(&self) -> io::Result<()> {
        if self.enabled {
            let mut out = io::stdout().lock();
            out.write_all(b"\x1b_Ga=d,d=I,i=1,q=2\x1b\\")?;
            out.flush()?;
        }
        Ok(())
    }
}

fn render(width: u32, height: u32, hilt: u32, played: u32, mouth: u32) -> Vec<u8> {
    let mut pixels = Vec::new();
    let (w, h) = (width as f32, height as f32);
    for y in 0..height {
        for x in 0..width {
            let color = shade(
                x as f32,
                y as f32,
                w,
                h,
                hilt as f32,
                played as f32,
                mouth as f32,
            );
            pixels.extend(color);
        }
    }
    pixels
}

fn paint(color: [u8; 3], edge: f32) -> [u8; 4] {
    let alpha = ((edge + 0.5).clamp(0.0, 1.0) * 255.0) as u8;
    [color[0], color[1], color[2], alpha]
}

fn shade(x: f32, y: f32, width: f32, height: f32, hilt: f32, played: f32, mouth: f32) -> [u8; 4] {
    let dy = y - height * 0.55;

    let guard = ((x - hilt) / (height * 0.09)).powi(2) + (dy / (height * 0.42)).powi(2);
    if guard <= 1.0 {
        return paint(if guard > 0.6 { RIM } else { BLACK }, 1.0);
    }

    if x < hilt {
        let half = height * 0.15;
        let u = (x / (half * 2.4)).fract() - 0.5;
        let color = if u.abs() + (dy / (half * 2.0)).abs() < 0.32 {
            CHARCOAL
        } else if dy.abs() > half - 1.5 {
            RIM
        } else {
            BLACK
        };
        return paint(color, half - dy.abs());
    }

    let along = (x - hilt) / (width - hilt).max(1.0);
    let curve = height * 0.22 * along * along;
    let thick = height * 0.28;

    if x >= mouth {
        let half = thick * 0.75;
        let offset = dy + curve;
        let collar = x - mouth < height * 0.15 || width - x < height * 0.2;
        let color = if (x - played).abs() < 2.0 {
            GLOW
        } else if collar || offset.abs() > half - 1.5 {
            RIM
        } else if (offset + half * 0.4).abs() < 1.5 {
            CHARCOAL
        } else {
            BLACK
        };
        return paint(color, (half - offset.abs()).min(width - x));
    }

    let top = -thick * 0.5 - curve;
    let taper = ((width - x) / (height * 1.2)).clamp(0.0, 1.0).sqrt();
    let bottom = top + thick * taper;
    let depth = (dy - top) / (bottom - top).max(1.0);

    let color = if depth > 0.82 {
        if x <= played { GLOW } else { RIM }
    } else if depth < 0.14 || (depth - 0.45).abs() < 0.05 {
        CHARCOAL
    } else {
        BLACK
    };
    paint(color, (dy - top).min(bottom - dy))
}
