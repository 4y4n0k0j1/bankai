use std::io;
use std::time::Duration;

use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph};
use ratatui::{DefaultTerminal, Frame};
use rodio::Player;

use crate::blade::Blade;
use crate::spectrum::Analyzer;

const STEEL: Color = Color::Rgb(0xC9, 0xD1, 0xD9);
const STRAW: Color = Color::Rgb(0xD6, 0xB2, 0x5E);
const PURPLE: Color = Color::Rgb(0x8E, 0x6B, 0xAE);
const BLUE: Color = Color::Rgb(0x5B, 0x7D, 0xB1);
const ASH: Color = Color::Rgb(0x5C, 0x63, 0x70);

const HILT: &str = "◢◤◢◤◢";
const HILT_COLS: u16 = 18;
const TICK: Duration = Duration::from_millis(33);
const SEEK_STEP: Duration = Duration::from_secs(5);
const VOLUME_STEP: f32 = 0.05;

pub struct Track {
    pub title: String,
    pub format: String,
    pub total: Option<Duration>,
}

pub fn run(player: &Player, track: &Track, analyzer: &mut Analyzer) -> io::Result<()> {
    let mut terminal = ratatui::try_init()?;
    let result = event_loop(&mut terminal, player, track, analyzer);
    ratatui::restore();
    result
}

fn event_loop(
    terminal: &mut DefaultTerminal,
    player: &Player,
    track: &Track,
    analyzer: &mut Analyzer,
) -> io::Result<()> {
    let mut blade = Blade::new();

    while !player.empty() {
        let mut spot = Rect::default();
        terminal.draw(|frame| spot = draw(frame, player, track, analyzer, blade.enabled))?;
        let ratio = progress(player.get_pos(), track.total);
        blade.show(spot, HILT_COLS, ratio, player.is_paused())?;

        if event::poll(TICK)? {
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    if handle_key(key, player) {
                        break;
                    }
                }
                Event::Resize(..) => blade.reset(),
                _ => {}
            }
        }
    }
    blade.clear()
}

fn handle_key(key: KeyEvent, player: &Player) -> bool {
    match key.code {
        KeyCode::Char('q') | KeyCode::Esc => return true,
        KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => return true,
        KeyCode::Char(' ') if player.is_paused() => player.play(),
        KeyCode::Char(' ') => player.pause(),
        KeyCode::Right => seek(player, player.get_pos().saturating_add(SEEK_STEP)),
        KeyCode::Left => seek(player, player.get_pos().saturating_sub(SEEK_STEP)),
        KeyCode::Up => player.set_volume((player.volume() + VOLUME_STEP).min(1.0)),
        KeyCode::Down => player.set_volume((player.volume() - VOLUME_STEP).max(0.0)),
        _ => {}
    }
    false
}

fn seek(player: &Player, target: Duration) {
    // A failed seek leaves playback where it was
    let _ = player.try_seek(target);
}

fn draw(
    frame: &mut Frame,
    player: &Player,
    track: &Track,
    analyzer: &mut Analyzer,
    pixels: bool,
) -> Rect {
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

    let [info, spectrum, blade, times, keys] = Layout::vertical([
        Constraint::Length(3),
        Constraint::Fill(1),
        Constraint::Length(if pixels { 3 } else { 1 }),
        Constraint::Length(2),
        Constraint::Length(1),
    ])
    .horizontal_margin(2)
    .areas(inner);

    let details = vec![
        Line::default(),
        Line::styled(track.title.as_str(), Style::new().fg(STEEL).bold()),
        Line::styled(track.format.as_str(), Style::new().fg(ASH)),
    ];
    frame.render_widget(Paragraph::new(details), info);

    let position = player.get_pos();
    if !pixels {
        let ratio = progress(position, track.total);
        let line = blade_line(usize::from(blade.width), ratio);
        frame.render_widget(Paragraph::new(line), blade);
    }

    let total = track.total.map_or("--:--".into(), clock);
    let steel = Style::new().fg(STEEL);
    frame.render_widget(Paragraph::new(clock(position)).style(steel), times);
    frame.render_widget(Paragraph::new(total).style(steel).right_aligned(), times);

    let volume = (player.volume() * 100.0).round();
    let hints = format!("space sheathe  ←→ seek  ↑↓ vol {volume}%  q quit");
    frame.render_widget(Paragraph::new(hints).style(Style::new().fg(ASH)), keys);

    let [_, wave] =
        Layout::horizontal([Constraint::Length(HILT_COLS), Constraint::Fill(1)]).areas(spectrum);
    let levels = analyzer.levels(usize::from(wave.width.div_ceil(2)), !player.is_paused());
    draw_spectrum(frame, wave, levels);

    blade
}

fn draw_spectrum(frame: &mut Frame, area: Rect, levels: &[f32]) {
    const BLOCKS: [&str; 8] = ["▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];
    let rows = area.height.min(16);
    let columns = (area.left()..area.right()).step_by(2);

    for (i, (x, level)) in columns.zip(levels).enumerate() {
        let color = match i * 3 / levels.len() {
            0 => STRAW,
            1 => PURPLE,
            _ => BLUE,
        };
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

fn blade_line(width: usize, ratio: f64) -> Line<'static> {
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
