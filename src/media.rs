use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use souvlaki::{
    MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, MediaPosition, PlatformConfig,
};

pub struct Media {
    controls: MediaControls,
    events: Receiver<MediaControlEvent>,
    // Last state we published, so the bus isn't flooded every frame
    last: Option<(bool, u64)>,
}

impl Media {
    // Returns None without D-Bus so the music still plays
    pub fn new() -> Option<Self> {
        let config = PlatformConfig {
            dbus_name: "bankai",
            display_name: "Bankai",
            hwnd: None,
        };
        let mut controls = MediaControls::new(config).ok()?;

        // Bounded so a misbehaving app can't grow our memory without limit
        let (sender, events) = mpsc::sync_channel(16);
        controls
            .attach(move |event| {
                // Dropping an event is better than blocking the D-Bus thread
                let _ = sender.try_send(event);
            })
            .ok()?;

        Some(Self {
            controls,
            events,
            last: None,
        })
    }

    pub fn announce(&mut self, title: &str, artist: &str, duration: Option<Duration>) {
        self.last = None;
        // The file path is deliberately left out so it isn't shared
        let _ = self.controls.set_metadata(MediaMetadata {
            title: Some(title),
            artist: Some(artist),
            duration,
            ..Default::default()
        });
    }

    pub fn update(&mut self, paused: bool, position: Duration) {
        let state = (paused, position.as_secs());
        if self.last == Some(state) {
            return;
        }
        self.last = Some(state);

        let progress = Some(MediaPosition(position));
        let playback = if paused {
            MediaPlayback::Paused { progress }
        } else {
            MediaPlayback::Playing { progress }
        };
        let _ = self.controls.set_playback(playback);
    }

    pub fn next_event(&self) -> Option<MediaControlEvent> {
        // try_recv never waits, so the screen keeps drawing
        self.events.try_recv().ok()
    }
}
