use std::io;
use std::time::Duration;

use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph};
use ratatui::{DefaultTerminal, Frame};
use rodio::Player;

const STEEL: Color = Color::Rgb(0xC9, 0xD1, 0xD9);
const STRAW: Color = Color::Rgb(0xD6, 0xB2, 0x5E);
const ASH: Color = Color::Rgb(0x5C, 0x63, 0x70);

const HILT: &str = "◢◤◢◤◢";
const TICK: Duration = Duration::from_millis(100);
const SEEK_STEP: Duration = Duration::from_secs(5);
const VOLUME_STEP: f32 = 0.05;
// Track info and starup
pub struct Track {
    pub title: String,
    pub format: String,
    pub total: Option<Duration>,
}

pub fn run(player: &Player, track: &Track) -> io::Result<()> {
    let mut terminal = ratatui::try_init()?;
    let result = event_loop(&mut terminal, player, track);
    ratatui::restore();
    result
}

// Event loop for the UI
fn event_loop(terminal: &mut DefaultTerminal, player: &Player, track: &Track) -> io::Result<()> {
    while !player.empty() {
        terminal.draw(|frame| draw(frame, player, track))?;

        if event::poll(TICK)? {
            if let Event::Key(key) = event::read()? {
                if key.kind == KeyEventKind::Press && handle_key(key, player) {
                    break;
                }
            }
        }
    }
    Ok(())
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
// Draw the UI
fn draw(frame: &mut Frame, player: &Player, track: &Track) {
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

    let [info, _spectrum, blade, times, keys] = Layout::vertical([
        Constraint::Length(3),
        Constraint::Fill(1),
        Constraint::Length(1),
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
    let ratio = progress(position, track.total);
    frame.render_widget(
        Paragraph::new(blade_line(usize::from(blade.width), ratio)),
        blade,
    );

    let total = track.total.map_or("--:--".into(), clock);
    let steel = Style::new().fg(STEEL);
    frame.render_widget(Paragraph::new(clock(position)).style(steel), times);
    frame.render_widget(Paragraph::new(total).style(steel).right_aligned(), times);

    let volume = (player.volume() * 100.0).round();
    let hints = format!("space sheathe  ←→ seek  ↑↓ vol {volume}%  q quit");
    frame.render_widget(Paragraph::new(hints).style(Style::new().fg(ASH)), keys);
}
//Helpers and tests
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
        Span::styled("╸", Style::new().fg(STRAW)),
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
