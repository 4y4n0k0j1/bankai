use std::time::Duration;

use ratatui::style::{Color, Style};
use ratatui::text::Line;

const MAX_LINES: usize = 2_000;

#[derive(Default)]
pub struct Lyrics {
    // Plain lyrics carry a zero time on every line
    lines: Vec<(Duration, String)>,
    synced: bool,
}

// Reads "01:23.45", and returns None for labels such as "ar:Name"
fn timestamp(tag: &str) -> Option<Duration> {
    let (minutes, seconds) = tag.split_once(':')?;
    let minutes: u32 = minutes.parse().ok()?;
    let seconds: f64 = seconds.parse().ok()?;
    let seconds = Duration::try_from_secs_f64(seconds).ok()?;
    Some(Duration::from_secs(u64::from(minutes) * 60).saturating_add(seconds))
}

impl Lyrics {
    pub fn parse(text: &str) -> Self {
        let (mut timed, mut plain) = (Vec::new(), Vec::new());

        for line in text.lines().take(MAX_LINES) {
            let mut rest = line.trim();
            let mut times = Vec::new();
            // One line can start with several timestamps, such as a chorus
            while let Some((tag, after)) = rest.strip_prefix('[').and_then(|r| r.split_once(']')) {
                if let Some(time) = timestamp(tag) {
                    times.push(time);
                }
                rest = after;
            }
            let words = crate::clean(rest);
            if times.is_empty() {
                plain.push((Duration::ZERO, words));
            } else {
                timed.extend(times.into_iter().take(16).map(|t| (t, words.clone())));
            }
        }

        let synced = !timed.is_empty();
        if synced {
            timed.sort_by_key(|(time, _)| *time);
        }
        Self {
            lines: if synced { timed } else { plain },
            synced,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.lines.iter().all(|(_, words)| words.is_empty())
    }

    // The line being sung, if the lyrics are timed
    fn current(&self, position: Duration) -> Option<usize> {
        if !self.synced {
            return None;
        }
        // Binary search for the last line that has already started
        self.lines
            .partition_point(|(time, _)| *time <= position)
            .checked_sub(1)
    }

    // The lines that fit on screen at this moment
    pub fn view(&self, position: Duration, ratio: f64, height: u16) -> Vec<Line<'_>> {
        let height = usize::from(height);
        let current = self.current(position);
        let last_start = self.lines.len().saturating_sub(height);
        let start = match current {
            // Keeps the sung line in the middle
            Some(index) => index.saturating_sub(height / 2),
            // Plain lyrics scroll along with the song
            None if !self.synced => (last_start as f64 * ratio) as usize,
            None => 0,
        };

        self.lines
            .iter()
            .enumerate()
            .skip(start)
            .take(height)
            .map(|(i, (_, words))| {
                let style = if Some(i) == current {
                    Style::new().fg(Color::Rgb(0xD6, 0xB2, 0x5E)).bold()
                } else {
                    Style::new().fg(Color::Rgb(0x8A, 0x92, 0x9E))
                };
                Line::styled(words.as_str(), style)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_timed_lines() {
        let lyrics = Lyrics::parse("[ar:x]\n[00:10.00]second\n[00:05.00]first");
        assert_eq!(lyrics.current(Duration::from_secs(1)), None);
        assert_eq!(lyrics.current(Duration::from_secs(7)), Some(0));
        assert_eq!(lyrics.current(Duration::from_secs(60)), Some(1));
    }

    #[test]
    fn keeps_plain_lyrics() {
        let lyrics = Lyrics::parse("one\ntwo");
        assert!(!lyrics.synced);
        assert_eq!(lyrics.lines.len(), 2);
    }
}
