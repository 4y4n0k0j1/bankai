use std::io;
use std::time::Duration;

use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph};
use ratatui::{DefaultTerminal, Frame};
use rodio::Player;
use souvlaki::{MediaControlEvent, SeekDirection};

use crate::art::{self, Cover};
use crate::blade::Blade;
use crate::lyrics::Lyrics;
use crate::media::Media;
use crate::picker::Picker;
use crate::spectrum::Analyzer;

const STEEL: Color = Color::Rgb(0xC9, 0xD1, 0xD9);
const STRAW: Color = Color::Rgb(0xD6, 0xB2, 0x5E);
const PURPLE: Color = Color::Rgb(0x8E, 0x6B, 0xAE);
const BLUE: Color = Color::Rgb(0x5B, 0x7D, 0xB1);
const ASH: Color = Color::Rgb(0x5C, 0x63, 0x70);

const HILT: &str = "◢◤◢◤◢";
const HILT_COLS: u16 = 18;
const COVER_COLS: u16 = 24;
const COVER_ROWS: u16 = 12;
// Spectrum height when lyrics share the space
const WAVE_ROWS: u16 = 10;
const TICK: Duration = Duration::from_millis(33);
const SEEK_STEP: Duration = Duration::from_secs(5);
const VOLUME_STEP: f32 = 0.05;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Action {
    // The song ended by itself, which repeat one treats differently from Next
    Finished,
    Next,
    Previous,
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Repeat {
    #[default]
    Off,
    All,
    One,
}

impl Repeat {
    fn cycle(self) -> Self {
        match self {
            Self::Off => Self::All,
            Self::All => Self::One,
            Self::One => Self::Off,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::All => "all",
            Self::One => "one",
        }
    }
}

// Settings that carry over from one track to the next
#[derive(Default)]
pub struct Modes {
    pub shuffle: bool,
    pub repeat: Repeat,
    pub picker: Picker,
}

pub struct Track {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub format: String,
    pub position: String,
    pub cover: Option<Vec<u8>>,
    pub lyrics: Lyrics,
    pub total: Option<Duration>,
}

pub fn run(
    terminal: &mut DefaultTerminal,
    player: &Player,
    track: &Track,
    analyzer: &mut Analyzer,
    media: &mut Option<Media>,
    modes: &mut Modes,
) -> io::Result<Action> {
    let mut blade = Blade::new();
    let mut cover = track
        .cover
        .as_deref()
        .filter(|_| blade.enabled)
        .and_then(Cover::from_bytes);
    let mut action = Action::Finished;

    if let Some(media) = media.as_mut() {
        media.announce(&track.title, &track.artist, track.total);
    }

    // Labelled so the inner event loop can leave both loops
    'playing: while !player.empty() {
        let mut spots = (Rect::default(), Rect::default());
        terminal.draw(|frame| {
            let has_cover = cover.is_some();
            spots = draw(
                frame,
                player,
                track,
                analyzer,
                blade.enabled,
                has_cover,
                modes,
            );
        })?;
        let (spot, art_area) = spots;

        if let Some(cover) = cover.as_mut() {
            cover.show(art_area)?;
        }
        let ratio = progress(player.get_pos(), track.total);
        blade.show(spot, HILT_COLS, ratio, player.is_paused())?;

        if let Some(media) = media.as_mut() {
            media.update(player.is_paused(), player.get_pos());
            while let Some(event) = media.next_event() {
                if let Some(chosen) = handle_media(event, player) {
                    action = chosen;
                    break 'playing;
                }
            }
        }

        if event::poll(TICK)? {
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    if let Some(chosen) = handle_key(key, player, modes) {
                        action = chosen;
                        break;
                    }
                }
                Event::Resize(..) => {
                    blade.reset();
                    if let Some(cover) = cover.as_mut() {
                        cover.reset();
                    }
                }
                _ => {}
            }
        }
    }

    art::clear()?;
    blade.clear()?;
    Ok(action)
}

fn handle_key(key: KeyEvent, player: &Player, modes: &mut Modes) -> Option<Action> {
    // Raw mode swallows the usual interrupt, so handle it here
    if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
        return Some(Action::Quit);
    }
    // The open panel gets first pick of the keys
    if modes.picker.is_open() && modes.picker.key(key.code) {
        return None;
    }
    match key.code {
        KeyCode::Char('q') | KeyCode::Esc => return Some(Action::Quit),
        KeyCode::Char('n') => return Some(Action::Next),
        KeyCode::Char('p') => return Some(Action::Previous),
        KeyCode::Tab => modes.picker.toggle(),
        KeyCode::Char('s') => modes.shuffle = !modes.shuffle,
        KeyCode::Char('r') => modes.repeat = modes.repeat.cycle(),
        KeyCode::Char(' ') if player.is_paused() => player.play(),
        KeyCode::Char(' ') => player.pause(),
        KeyCode::Right => seek(player, player.get_pos().saturating_add(SEEK_STEP)),
        KeyCode::Left => seek(player, player.get_pos().saturating_sub(SEEK_STEP)),
        KeyCode::Up => player.set_volume((player.volume() + VOLUME_STEP).min(1.0)),
        KeyCode::Down => player.set_volume((player.volume() - VOLUME_STEP).max(0.0)),
        _ => {}
    }
    None
}

fn handle_media(event: MediaControlEvent, player: &Player) -> Option<Action> {
    match event {
        MediaControlEvent::Play => player.play(),
        MediaControlEvent::Pause | MediaControlEvent::Stop => player.pause(),
        MediaControlEvent::Toggle if player.is_paused() => player.play(),
        MediaControlEvent::Toggle => player.pause(),
        MediaControlEvent::Next => return Some(Action::Next),
        MediaControlEvent::Previous => return Some(Action::Previous),
        MediaControlEvent::Quit => return Some(Action::Quit),
        MediaControlEvent::Seek(SeekDirection::Forward) => {
            seek(player, player.get_pos().saturating_add(SEEK_STEP));
        }
        MediaControlEvent::Seek(SeekDirection::Backward) => {
            seek(player, player.get_pos().saturating_sub(SEEK_STEP));
        }
        MediaControlEvent::SetPosition(position) => seek(player, position.0),
        // Anything else, like opening a URI, is ignored on purpose
        _ => {}
    }
    None
}

fn seek(player: &Player, target: Duration) {
    // A failed seek leaves playback where it was
    let _ = player.try_seek(target);
}

// Returns the areas where the blade and cover images belong
fn draw(
    frame: &mut Frame,
    player: &Player,
    track: &Track,
    analyzer: &mut Analyzer,
    pixels: bool,
    has_cover: bool,
    modes: &mut Modes,
) -> (Rect, Rect) {
    let state = if player.is_paused() {
        " sheathed "
    } else {
        " released "
    };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(ASH))
        .title(Line::from(" bankai ").style(Style::new().fg(STRAW)))
        .title(
            Line::from(state)
                .style(Style::new().fg(STEEL))
                .right_aligned(),
        );

    let area = frame.area();
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let side = if modes.picker.is_open() { 35 } else { 0 };
    let [main, panel] =
        Layout::horizontal([Constraint::Fill(1), Constraint::Percentage(side)]).areas(inner);

    let [info, middle, blade, times, keys] = Layout::vertical([
        // One blank row above the cover
        Constraint::Length(COVER_ROWS + 1),
        Constraint::Fill(1),
        // The pixel katana needs three rows, the text one needs one
        Constraint::Length(if pixels { 3 } else { 1 }),
        Constraint::Length(2),
        Constraint::Length(1),
    ])
    .horizontal_margin(2)
    .areas(main);

    let [art, _, text] = Layout::horizontal([
        Constraint::Length(if has_cover { COVER_COLS } else { 0 }),
        Constraint::Length(if has_cover { 2 } else { 0 }),
        Constraint::Fill(1),
    ])
    .areas(info);
    // Lines the cover up with the title
    let art = Rect {
        y: art.y + 1,
        height: art.height.saturating_sub(1),
        ..art
    };

    let ash = Style::new().fg(ASH);
    let steel = Style::new().fg(STEEL);
    let shuffle = if modes.shuffle { "on" } else { "off" };
    let status = format!(
        "{}  {}  shuffle {shuffle}  repeat {}",
        track.format,
        track.position,
        modes.repeat.label()
    );
    let details = vec![
        Line::default(),
        Line::styled(track.title.as_str(), steel.bold()),
        Line::styled(track.artist.as_str(), steel),
        Line::styled(track.album.as_str(), ash),
        Line::styled(status, ash),
    ];
    frame.render_widget(Paragraph::new(details), text);

    let position = player.get_pos();
    let ratio = progress(position, track.total);

    // Without lyrics the spectrum takes all the room
    let wave_rows = if track.lyrics.is_empty() {
        middle.height
    } else {
        WAVE_ROWS
    };
    let [words, spectrum] =
        Layout::vertical([Constraint::Fill(1), Constraint::Length(wave_rows)]).areas(middle);
    let view = track.lyrics.view(position, ratio, words.height);
    frame.render_widget(Paragraph::new(view).centered(), words);

    if !pixels {
        let line = blade_line(usize::from(blade.width), ratio);
        frame.render_widget(Paragraph::new(line), blade);
    }

    let total = track.total.map_or("--:--".into(), clock);
    frame.render_widget(Paragraph::new(clock(position)).style(steel), times);
    frame.render_widget(Paragraph::new(total).style(steel).right_aligned(), times);

    let volume = (player.volume() * 100.0).round();
    let action = if player.is_paused() {
        "draw"
    } else {
        "sheathe"
    };
    let hints = if modes.picker.is_open() {
        "enter add  ← up  a add folder  space pause  n/p track  tab close".to_string()
    } else {
        format!(
            "space {action}  tab files  ←→ seek  ↑↓ vol {volume}%  n/p  s shuffle  r repeat  q back"
        )
    };
    frame.render_widget(Paragraph::new(hints).style(ash), keys);

    // Start the spectrum after the handle
    let [_, wave] =
        Layout::horizontal([Constraint::Length(HILT_COLS), Constraint::Fill(1)]).areas(spectrum);
    // One bar per two columns leaves a gap between bars
    let levels = analyzer.levels(usize::from(wave.width.div_ceil(2)), !player.is_paused());
    draw_spectrum(frame, wave, levels);

    if modes.picker.is_open() {
        modes.picker.draw(frame, panel);
    }

    (blade, art)
}

fn draw_spectrum(frame: &mut Frame, area: Rect, levels: &[f32]) {
    const BLOCKS: [&str; 8] = ["▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];
    let rows = area.height.min(16);
    let columns = (area.left()..area.right()).step_by(2);

    for (i, (x, level)) in columns.zip(levels).enumerate() {
        // Thirds of the width are bass, middle and treble
        let color = match i * 3 / levels.len() {
            0 => STRAW,
            1 => PURPLE,
            _ => BLUE,
        };
        // Height counted in eighths of a cell
        let filled = (level * f32::from(rows) * 8.0).round() as u16;

        for row in 0..rows {
            let eighths = filled.saturating_sub(row * 8).min(8);
            if eighths == 0 {
                break;
            }
            frame.buffer_mut()[(x, area.bottom() - 1 - row)]
                .set_symbol(BLOCKS[usize::from(eighths) - 1])
                .set_fg(color);
        }
    }
}

fn progress(position: Duration, total: Option<Duration>) -> f64 {
    total
        .filter(|t| !t.is_zero())
        .map_or(0.0, |t| (position.as_secs_f64() / t.as_secs_f64()).min(1.0))
}

// Text fallback for terminals that can't show pixels
fn blade_line(width: usize, ratio: f64) -> Line<'static> {
    // Room left after the hilt, guard, marker and tip
    let length = width.saturating_sub(HILT.chars().count() + 3);
    let played = (length as f64 * ratio).round() as usize;

    Line::from(vec![
        Span::styled(HILT, Style::new().fg(STRAW)),
        Span::styled("┃", Style::new().fg(STRAW)),
        Span::styled("━".repeat(played), Style::new().fg(STEEL)),
        Span::styled("━", Style::new().fg(STRAW)),
        Span::styled("─".repeat(length - played), Style::new().fg(ASH)),
        Span::styled("╲", Style::new().fg(ASH)),
    ])
}

fn clock(time: Duration) -> String {
    let secs = time.as_secs();
    format!("{:02}:{:02}", secs / 60, secs % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blade_fills_exact_width() {
        for ratio in [0.0, 0.5, 1.0] {
            assert_eq!(blade_line(60, ratio).width(), 60);
        }
    }
}
