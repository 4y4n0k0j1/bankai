use std::io::{self, Write};

use image::imageops::FilterType;
use ratatui::{crossterm::terminal::window_size, layout::Rect};

use crate::blade::send;

// One text row tall, so each key name sits on the same line as its icon
pub const ICON_COLS: u16 = 2;
pub const ICON_ROWS: u16 = 1;
// Kitty image ids from here up belong to the icons
const FIRST_ID: usize = 20;
// How much of its strength a switched-off icon keeps
const DIM: f32 = 0.4;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Icon {
    Back,
    Files,
    Mute,
    Next,
    Pause,
    Play,
    Previous,
    Repeat,
    RepeatOnce,
    Seek,
    Shuffle,
    VolumeDown,
    VolumeUp,
}

impl Icon {
    // The pictures are built into the program, so nothing is loaded from disk at run time
    fn bytes(self) -> &'static [u8] {
        match self {
            Self::Back => include_bytes!("../../assets/back.png"),
            Self::Files => include_bytes!("../../assets/files.png"),
            Self::Mute => include_bytes!("../../assets/mute.png"),
            Self::Next => include_bytes!("../../assets/next.png"),
            Self::Pause => include_bytes!("../../assets/pause.png"),
            Self::Play => include_bytes!("../../assets/play_or_pause.png"),
            Self::Previous => include_bytes!("../../assets/previous.png"),
            Self::Repeat => include_bytes!("../../assets/repeat.png"),
            Self::RepeatOnce => include_bytes!("../../assets/repeat_once.png"),
            Self::Seek => include_bytes!("../../assets/seek.png"),
            Self::Shuffle => include_bytes!("../../assets/shuffle.png"),
            Self::VolumeDown => include_bytes!("../../assets/volume_down.png"),
            Self::VolumeUp => include_bytes!("../../assets/volume_up.png"),
        }
    }
}

// One icon on screen
#[derive(Clone, Copy, PartialEq)]
pub struct Spot {
    pub icon: Icon,
    pub area: Rect,
    pub lit: bool,
}

#[derive(Default)]
pub struct Icons {
    drawn: Vec<Spot>,
}

impl Icons {
    // Forces a redraw after the screen is cleared
    pub fn reset(&mut self) {
        self.drawn.clear();
    }

    pub fn show(&mut self, spots: &[Spot]) -> io::Result<()> {
        // Nothing is sent unless a button moved or changed
        if self.drawn == spots {
            return Ok(());
        }
        self.clear()?;

        let size = window_size()?;
        let width = ICON_COLS * (size.width / size.columns.max(1));
        let height = ICON_ROWS * (size.height / size.rows.max(1));
        let side = u32::from(width.min(height));
        if side == 0 {
            return Ok(());
        }

        for (n, spot) in spots.iter().enumerate() {
            let Ok(source) = image::load_from_memory(spot.icon.bytes()) else {
                continue;
            };
            // Resized to the exact screen pixels, which keeps the lines crisp
            let mut picture = source
                .resize_exact(side, side, FilterType::Lanczos3)
                .to_rgba8();
            if !spot.lit {
                for pixel in picture.pixels_mut() {
                    pixel.0[3] = (f32::from(pixel.0[3]) * DIM) as u8;
                }
            }
            let header = format!("i={},s={side},v={side}", FIRST_ID + n);
            send(spot.area, &header, &picture)?;
        }
        self.drawn = spots.to_vec();
        Ok(())
    }

    pub fn clear(&mut self) -> io::Result<()> {
        let mut out = io::stdout().lock();
        for n in 0..self.drawn.len() {
            write!(out, "\x1b_Ga=d,d=I,i={},q=2\x1b\\", FIRST_ID + n)?;
        }
        out.flush()?;
        self.drawn.clear();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_decodes() {
        use Icon::*;
        for icon in [
            Back, Files, Mute, Next, Pause, Play, Previous, Repeat, RepeatOnce, Seek, Shuffle,
            VolumeDown, VolumeUp,
        ] {
            assert!(image::load_from_memory(icon.bytes()).is_ok(), "{icon:?}");
        }
    }
}
