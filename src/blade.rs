use std::io::{self, Write};

use base64::{Engine, engine::general_purpose::STANDARD};
use ratatui::crossterm::{cursor::MoveTo, queue, terminal::window_size};
use ratatui::layout::Rect;

const CHUNK: usize = 4096;
// The progress line moves in steps this wide, which means fewer redraws
const STEP: u32 = 4;
// Two ids take turns so there is always a picture on screen
const IDS: [u32; 2] = [1, 4];
// Samples per pixel in each direction
const SAMPLES: u32 = 3;

type Rgb = [u8; 3];
// Left, top, width and height
type Block = (u32, u32, u32, u32);
const BLACK: Rgb = [0x08, 0x08, 0x0A];
const CHARCOAL: Rgb = [0x24, 0x26, 0x2C];
const RIM: Rgb = [0x6E, 0x74, 0x80];
const GOLD: Rgb = [0xD6, 0xB2, 0x5E];
const GOLD_DEEP: Rgb = [0x8A, 0x66, 0x22];
const GOLD_BRIGHT: Rgb = [0xFF, 0xEB, 0xAE];
const STEEL: Rgb = [0xC4, 0xCC, 0xD8];

// The sword's measurements in pixels
#[derive(Clone, Copy, PartialEq)]
struct Shape {
    width: u32,
    height: u32,
    hilt: u32,
    mouth: u32,
}

// The sword rendered fully lit and fully unlit
struct Layers {
    shape: Shape,
    lit: Vec<u8>,
    dim: Vec<u8>,
}

pub struct Blade {
    pub enabled: bool,
    layers: Option<Layers>,
    // Area, progress pixel, scabbard pixel and label of the last picture
    drawn: Option<(Rect, u32, u32, String)>,
    shown: Option<u32>,
    sheath: f32,
    label: String,
}

impl Blade {
    pub fn new() -> Self {
        let kitty = std::env::var("TERM").is_ok_and(|term| term == "xterm-kitty");
        let pixels = window_size().is_ok_and(|s| s.width > 0 && s.height > 0);
        Self {
            enabled: kitty && pixels,
            layers: None,
            drawn: None,
            shown: None,
            sheath: 0.0,
            label: String::new(),
        }
    }

    // Forces a redraw, needed after the screen is cleared
    pub fn reset(&mut self) {
        self.drawn = None;
    }

    // Time shown under the handle, which also switches on the control icons
    pub fn set_label(&mut self, label: String) {
        self.label = label;
    }

    pub fn show(&mut self, area: Rect, hilt_cols: u16, ratio: f64, paused: bool) -> io::Result<()> {
        if !self.enabled || area.is_empty() {
            return Ok(());
        }
        let size = window_size()?;
        let cell_w = u32::from(size.width / size.columns.max(1));
        let width = u32::from(area.width) * cell_w;
        let height = u32::from(area.height) * u32::from(size.height / size.rows.max(1));
        if width == 0 || height == 0 {
            return Ok(());
        }
        let hilt = u32::from(hilt_cols) * cell_w;
        let exact = hilt + (f64::from(width.saturating_sub(hilt)) * ratio) as u32;
        let played = exact / STEP * STEP;

        let step = if paused { 0.12 } else { -0.12 };
        self.sheath = (self.sheath + step).clamp(0.0, 1.0);
        let mouth = width - (width.saturating_sub(hilt) as f32 * self.sheath) as u32;

        if let Some((a, p, m, label)) = &self.drawn {
            if *a == area && *p == played && *m == mouth && *label == self.label {
                return Ok(());
            }
        }

        let shape = Shape {
            width,
            height,
            hilt,
            mouth,
        };
        // The expensive render only happens when the shape changes
        if self.layers.as_ref().is_none_or(|l| l.shape != shape) {
            self.layers = Some(Layers {
                shape,
                lit: render(shape, true),
                dim: render(shape, false),
            });
        }
        let Some(layers) = &self.layers else {
            return Ok(());
        };
        let mut rgba = compose(layers, played);
        stamp(&mut rgba, shape, &self.label, paused);

        let id = if self.shown == Some(IDS[0]) {
            IDS[1]
        } else {
            IDS[0]
        };
        // Synchronised update: kitty shows the new and removes the old in one go
        io::stdout().write_all(b"\x1b[?2026h")?;
        send(area, &format!("i={id},s={width},v={height}"), &rgba)?;
        if let Some(old) = self.shown {
            delete(old)?;
        }
        io::stdout().write_all(b"\x1b[?2026l")?;
        io::stdout().flush()?;

        self.shown = Some(id);
        self.drawn = Some((area, played, mouth, self.label.clone()));
        Ok(())
    }

    pub fn clear(&mut self) -> io::Result<()> {
        if self.enabled {
            for id in IDS {
                delete(id)?;
            }
            io::stdout().flush()?;
        }
        self.shown = None;
        self.drawn = None;
        Ok(())
    }
}

fn delete(id: u32) -> io::Result<()> {
    write!(io::stdout(), "\x1b_Ga=d,d=I,i={id},q=2\x1b\\")
}

pub fn send(area: Rect, header: &str, rgba: &[u8]) -> io::Result<()> {
    let data = STANDARD.encode(rgba);
    let mut out = io::stdout().lock();
    queue!(out, MoveTo(area.x, area.y))?;

    // Kitty accepts at most 4096 bytes of data per message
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

// Lit pixels left of the progress point, unlit ones right of it
fn compose(layers: &Layers, played: u32) -> Vec<u8> {
    let mut rgba = layers.dim.clone();
    let row_bytes = layers.shape.width as usize * 4;
    let cut = played.min(layers.shape.width) as usize * 4;

    for (row, lit) in rgba
        .chunks_exact_mut(row_bytes)
        .zip(layers.lit.chunks_exact(row_bytes))
    {
        row[..cut].copy_from_slice(&lit[..cut]);
        // A thin gold marker, only where the sword is
        for pixel in row[cut..].chunks_exact_mut(4).take(2) {
            if pixel[3] > 0 {
                pixel[..3].copy_from_slice(&GOLD);
            }
        }
    }
    rgba
}

// Averages several samples inside each pixel to smooth the edges
fn render(shape: Shape, lit: bool) -> Vec<u8> {
    let mut rgba = Vec::with_capacity((shape.width * shape.height * 4) as usize);
    let offset = |i: u32| (i as f32 + 0.5) / SAMPLES as f32;

    for y in 0..shape.height {
        for x in 0..shape.width {
            let (mut sum, mut hits) = ([0u32; 3], 0u32);
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let point = (x as f32 + offset(sx), y as f32 + offset(sy));
                    if let Some(color) = shade(point.0, point.1, shape, lit) {
                        for (total, part) in sum.iter_mut().zip(color) {
                            *total += u32::from(part);
                        }
                        hits += 1;
                    }
                }
            }
            let color = sum.map(|total| (total / hits.max(1)) as u8);
            let alpha = (hits * 255 / (SAMPLES * SAMPLES)) as u8;
            rgba.extend_from_slice(&[color[0], color[1], color[2], alpha]);
        }
    }
    rgba
}

// Blends two colours, t=0 gives the first and t=1 the second
fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    std::array::from_fn(|i| (f32::from(a[i]) + (f32::from(b[i]) - f32::from(a[i])) * t) as u8)
}

// The colour at one point, or None where there is no sword
fn shade(x: f32, y: f32, shape: Shape, lit: bool) -> Option<Rgb> {
    let (width, height) = (shape.width as f32, shape.height as f32);
    let (hilt, mouth) = (shape.hilt as f32, shape.mouth as f32);
    let dy = y - height * 0.40;

    // Rectangular guard with a bevelled rim
    let (gx, gy) = ((x - hilt).abs(), dy.abs());
    let (half_w, half_h) = (height * 0.07, height * 0.36);
    if gx <= half_w && gy <= half_h {
        return Some(if gx > half_w - 1.5 || gy > half_h - 1.5 {
            RIM
        } else {
            mix(CHARCOAL, BLACK, gx / half_w)
        });
    }

    // Handle
    if x < hilt {
        let half = height * 0.15;
        if dy.abs() > half {
            return None;
        }
        // 1.0 along the middle and 0.0 at the edges, which makes it look round
        let round = 1.0 - (dy / half).powi(2);
        if x < half * 0.7 {
            return Some(mix(CHARCOAL, RIM, round));
        }
        let u = (x / (half * 2.2)).fract() - 0.5;
        let diamond = u.abs() + (dy / (half * 2.0)).abs();
        return Some(if diamond < 0.28 {
            // Speckles suggest the ray skin under the wrap
            let grain = ((x * 2.1).sin() * (y * 2.7).sin()).abs();
            mix(CHARCOAL, [0x5A, 0x5E, 0x66], grain)
        } else if diamond < 0.34 {
            RIM
        } else {
            mix(BLACK, CHARCOAL, round)
        });
    }

    // Scabbard
    if x >= mouth {
        let half = height * 0.21;
        if dy.abs() > half {
            return None;
        }
        let v = dy / half;
        if x - mouth < height * 0.12 || width - x < height * 0.18 {
            return Some(mix(RIM, BLACK, v.abs()));
        }
        // A soft highlight gives the lacquer its shine
        let gloss = 1.0 - ((v + 0.45) / 0.22).powi(2);
        return Some(mix(BLACK, RIM, gloss.max(0.0) * 0.8));
    }

    // Blade
    let thick = height * 0.30;
    let top = -thick * 0.5;
    let taper = ((width - x) / (height * 0.9)).clamp(0.0, 1.0).sqrt();
    if dy < top || dy > top + thick * taper {
        return None;
    }
    if x - hilt < height * 0.28 {
        return Some(mix(GOLD_DEEP, GOLD, 1.0 - (dy / (thick * 0.5)).abs()));
    }

    // 0.0 at the spine and 1.0 at the cutting edge
    let v = (dy - top) / thick;
    // The wavy temper line
    let hamon = 0.68 + 0.05 * (x * 0.045).sin() + 0.025 * (x * 0.13).sin();

    Some(if v < 0.10 {
        [0x46, 0x4B, 0x55]
    } else if (v - 0.42).abs() < 0.035 {
        [0x60, 0x67, 0x74]
    } else if v < hamon {
        mix(CHARCOAL, BLACK, v)
    } else {
        let t = (v - hamon) / (1.0 - hamon);
        if lit {
            mix(GOLD_DEEP, GOLD_BRIGHT, t)
        } else {
            mix(CHARCOAL, STEEL, t)
        }
    })
}

// Each row of a 3x5 character is three bits
fn glyph(c: char) -> [u8; 5] {
    match c {
        '0' => [7, 5, 5, 5, 7],
        '1' => [2, 6, 2, 2, 7],
        '2' => [7, 1, 7, 4, 7],
        '3' => [7, 1, 7, 1, 7],
        '4' => [5, 5, 7, 1, 1],
        '5' => [7, 4, 7, 1, 7],
        '6' => [7, 4, 7, 5, 7],
        '7' => [7, 1, 1, 1, 1],
        '8' => [7, 5, 7, 5, 7],
        '9' => [7, 5, 7, 1, 7],
        ':' => [0, 2, 0, 2, 0],
        '/' => [1, 1, 2, 4, 4],
        _ => [0; 5],
    }
}

// Paints a solid rectangle, ignoring anything outside the picture
fn fill(rgba: &mut [u8], width: u32, (x, y, w, h): Block, color: Rgb) {
    for row in y..y.saturating_add(h) {
        for col in x..x.saturating_add(w).min(width) {
            let at = (row as usize * width as usize + col as usize) * 4;
            if let Some(pixel) = rgba.get_mut(at..at + 4) {
                pixel.copy_from_slice(&[color[0], color[1], color[2], 255]);
            }
        }
    }
}

// A sideways triangle built from one-pixel columns
fn triangle(blocks: &mut Vec<Block>, x: u32, y: u32, size: u32, points_right: bool) {
    let width = (size * 2 / 3).max(1);
    for col in 0..width {
        // Distance from the flat side
        let along = if points_right { col } else { width - 1 - col };
        let half = size * (width - along) / (2 * width);
        if half > 0 {
            blocks.push((x + col, y + size / 2 - half, 1, 2 * half));
        }
    }
}

// Previous, pause or play, and next
fn icons(blocks: &mut Vec<Block>, x: u32, y: u32, size: u32, paused: bool) {
    let bar = (size / 5).max(1);
    blocks.push((x, y, bar, size));
    triangle(blocks, x + bar, y, size, false);

    let middle = x + size * 2;
    if paused {
        triangle(blocks, middle, y, size, true);
    } else {
        blocks.push((middle, y, bar + 1, size));
        blocks.push((middle + bar * 3, y, bar + 1, size));
    }

    let next = x + size * 4;
    triangle(blocks, next, y, size, true);
    blocks.push((next + size * 2 / 3, y, bar, size));
}

// Draws the time under the handle and the icons under the blade
fn stamp(rgba: &mut [u8], shape: Shape, label: &str, paused: bool) {
    if label.is_empty() {
        return;
    }
    let scale = (shape.height / 24).max(2);
    // Three columns per character plus one of spacing
    let text = label.chars().count() as u32 * 4 * scale;
    let x = (shape.hilt.saturating_sub(text) / 2).max(scale);
    let y = shape.height.saturating_sub(6 * scale);

    let mut blocks = Vec::new();
    for (i, c) in label.chars().enumerate() {
        for (row, bits) in glyph(c).iter().enumerate() {
            for col in 0..3 {
                if bits & (4 >> col) != 0 {
                    let px = x + (i as u32 * 4 + col) * scale;
                    let py = y + row as u32 * scale;
                    blocks.push((px, py, scale, scale));
                }
            }
        }
    }
    let after_guard = shape.hilt + shape.height * 3 / 10;
    icons(&mut blocks, after_guard, y, 5 * scale, paused);

    // All outlines first so they never cover the gold of a neighbour
    for &(x, y, w, h) in &blocks {
        let outline = (x.saturating_sub(1), y.saturating_sub(1), w + 2, h + 2);
        fill(rgba, shape.width, outline, BLACK);
    }
    for &block in &blocks {
        fill(rgba, shape.width, block, GOLD);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_never_writes_out_of_bounds() {
        let shape = Shape {
            width: 8,
            height: 8,
            hilt: 4,
            mouth: 8,
        };
        let mut rgba = vec![0; 8 * 8 * 4];
        stamp(&mut rgba, shape, "00:00 / 99:59", true);
        assert_eq!(rgba.len(), 8 * 8 * 4);
    }
}
