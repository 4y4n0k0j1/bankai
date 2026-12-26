use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use base64::{Engine, engine::general_purpose::STANDARD};
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::crossterm::{cursor::MoveTo, queue, terminal::window_size};
use ratatui::layout::Rect;
use rodio::{ChannelCount, Player, Sample, SampleRate, Source};
use souvlaki::{MediaControlEvent, SeekDirection};

use crate::Session;
use crate::blade::Blade;
use crate::ui::Action;

const FPS: u32 = 24;
// Kitty scales the picture up, so decoding bigger than this wastes CPU
const MAX_WIDTH: u32 = 960;
const RATE: u32 = 48_000;
const HILT_COLS: u16 = 18;
const SEEK_STEP: Duration = Duration::from_secs(5);
// Crop to fill when the shapes differ by less than this
const FILL_LIMIT: f32 = 0.12;

pub struct Info {
    duration: Duration,
    has_audio: bool,
    width: u32,
    height: u32,
}

enum Control {
    Leave(Action),
    Seek(Duration),
    ToggleBlade,
    Fullscreen,
}

// A child process that is always killed and reaped when dropped
struct Ffmpeg(Child);

impl Drop for Ffmpeg {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

// Makes leftover pixels black, and restores your colour on every exit path
struct BlackBackground;

impl BlackBackground {
    fn new() -> io::Result<Self> {
        io::stdout().write_all(b"\x1b]11;#000000\x1b\\")?;
        Ok(Self)
    }
}

impl Drop for BlackBackground {
    fn drop(&mut self) {
        let _ = io::stdout().write_all(b"\x1b]111\x1b\\");
        let _ = io::stdout().flush();
    }
}

// The file: prefix stops a name like "http:x" being treated as a network address
fn file_url(path: &Path) -> OsString {
    let mut url = OsString::from("file:");
    url.push(path);
    url
}

// Returns None when the file has no real video stream
pub fn inspect(path: &Path) -> Option<Info> {
    let output = Command::new("ffprobe")
        .args(["-v", "error", "-protocol_whitelist", "file,pipe"])
        .args([
            "-show_entries",
            "stream=codec_type,width,height:stream_disposition=attached_pic:format=duration",
        ])
        .args(["-of", "default=noprint_wrappers=1"])
        .arg(file_url(path))
        .stdin(Stdio::null())
        .output()
        .ok()?;

    let (mut video, mut has_audio) = (false, false);
    let (mut current, mut size) = ((0, 0), None);
    let mut seconds = 0.0;
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        match line.split_once('=') {
            Some(("codec_type", kind)) => {
                video = kind == "video";
                has_audio |= kind == "audio";
            }
            Some(("width", value)) => current.0 = value.parse().unwrap_or(0),
            Some(("height", value)) => current.1 = value.parse().unwrap_or(0),
            // Cover art is also a "video" stream, so it doesn't count
            Some(("DISPOSITION:attached_pic", "0")) if video => size = Some(current),
            Some(("duration", value)) => seconds = value.parse().unwrap_or(0.0),
            _ => {}
        }
    }

    let (width, height) = size?;
    let duration = Duration::try_from_secs_f64(seconds).ok()?;
    (!duration.is_zero()).then_some(Info {
        duration,
        has_audio,
        width,
        height,
    })
}

fn spawn(mut command: Command) -> io::Result<(Ffmpeg, ChildStdout)> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let output = child.stdout.take();
    let process = Ffmpeg(child);
    let output = output.ok_or_else(|| io::Error::other("no ffmpeg output"))?;
    Ok((process, output))
}

// Arguments go straight to ffmpeg with no shell, so file names can't inject commands
fn ffmpeg(path: &Path, start: Duration) -> Command {
    let mut command = Command::new("ffmpeg");
    command
        .args([
            "-v",
            "quiet",
            "-nostdin",
            "-protocol_whitelist",
            "file,pipe",
        ])
        .arg("-ss")
        .arg(format!("{:.3}", start.as_secs_f64()))
        .arg("-i")
        .arg(file_url(path));
    command
}

// Fills the screen when that only trims a little, otherwise keeps the whole picture
fn video_filter(info: &Info, width: u32, height: u32) -> String {
    let source = info.width as f32 / info.height.max(1) as f32;
    let screen = width as f32 / height.max(1) as f32;
    let shape = if (source / screen - 1.0).abs() < FILL_LIMIT {
        format!("scale={width}:{height}:force_original_aspect_ratio=increase,crop={width}:{height}")
    } else {
        format!(
            "scale={width}:{height}:force_original_aspect_ratio=decrease,\
             pad={width}:{height}:(ow-iw)/2:(oh-ih)/2"
        )
    };
    format!("fps={FPS},{shape}")
}

// Reads fixed-size pieces on a thread, and the bounded channel makes ffmpeg wait
fn read_chunks(mut output: ChildStdout, size: usize, capacity: usize) -> Receiver<Vec<u8>> {
    let (sender, receiver) = mpsc::sync_channel(capacity);
    thread::spawn(move || {
        loop {
            let mut chunk = vec![0; size];
            if output.read_exact(&mut chunk).is_err() || sender.send(chunk).is_err() {
                break;
            }
        }
    });
    receiver
}

// Raw bytes to 32-bit float samples
fn decode(bytes: &[u8]) -> std::vec::IntoIter<Sample> {
    let samples: Vec<Sample> = bytes
        .chunks_exact(4)
        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect();
    samples.into_iter()
}

// Turns ffmpeg's raw audio into something rodio can play
struct PcmSource {
    chunks: Receiver<Vec<u8>>,
    current: std::vec::IntoIter<Sample>,
}

impl Iterator for PcmSource {
    type Item = Sample;

    fn next(&mut self) -> Option<Sample> {
        loop {
            if let Some(sample) = self.current.next() {
                return Some(sample);
            }
            self.current = decode(&self.chunks.recv().ok()?);
        }
    }
}

impl Source for PcmSource {
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> ChannelCount {
        const { ChannelCount::new(2).unwrap() }
    }

    fn sample_rate(&self) -> SampleRate {
        const { SampleRate::new(RATE).unwrap() }
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

// Picks a frame size with the same shape as the window
fn frame_size(area: Rect) -> io::Result<(u32, u32)> {
    let size = window_size()?;
    let width = u32::from(area.width) * u32::from(size.width / size.columns.max(1));
    let height = u32::from(area.height) * u32::from(size.height / size.rows.max(1));
    let scale = (MAX_WIDTH as f32 / width.max(1) as f32).min(1.0);
    // Video filters prefer even sizes
    let even = |v: u32| ((v as f32 * scale) as u32 & !1).max(2);
    Ok((even(width), even(height)))
}

fn shm_name(serial: u64) -> String {
    format!("bankai-{}-{serial}", std::process::id())
}

// Writes the pixels to shared memory and tells kitty only the name
fn send_frame(rgb: &[u8], width: u32, height: u32, area: Rect, serial: u64) -> io::Result<()> {
    let name = shm_name(serial);
    // create_new refuses existing files, and 0600 keeps other users out
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(Path::new("/dev/shm").join(&name))?;
    file.write_all(rgb)?;

    let payload = STANDARD.encode(format!("/{name}"));
    let mut out = io::stdout().lock();
    queue!(out, MoveTo(area.x, area.y))?;
    // z=-1 keeps the video underneath the katana
    write!(
        out,
        "\x1b_Ga=T,t=s,f=24,s={width},v={height},i=3,p=1,z=-1,c={},r={},C=1,q=2;{payload}\x1b\\",
        area.width, area.height
    )?;
    out.flush()
}

// Asks Mango to toggle full screen for the focused window, which is us
fn toggle_fullscreen() {
    // Newer and older mmsg use different syntax
    for args in [["dispatch", "togglefullscreen"], ["-d", "togglefullscreen"]] {
        let done = Command::new("mmsg")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
        if done {
            break;
        }
    }
}

fn clock(time: Duration) -> String {
    let secs = time.as_secs();
    format!("{:02}:{:02}", secs / 60, secs % 60)
}

fn handle_key(key: KeyEvent, player: &Player, position: Duration) -> Option<Control> {
    let held = KeyModifiers::CONTROL | KeyModifiers::SHIFT;
    match key.code {
        KeyCode::Char('h' | 'H') if key.modifiers.contains(held) => Some(Control::ToggleBlade),
        KeyCode::Char('f') => Some(Control::Fullscreen),
        KeyCode::Char('q') | KeyCode::Esc => Some(Control::Leave(Action::Quit)),
        KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            Some(Control::Leave(Action::Quit))
        }
        KeyCode::Char('n') => Some(Control::Leave(Action::Next)),
        KeyCode::Char('p') => Some(Control::Leave(Action::Previous)),
        KeyCode::Right => Some(Control::Seek(position + SEEK_STEP)),
        KeyCode::Left => Some(Control::Seek(position.saturating_sub(SEEK_STEP))),
        KeyCode::Char(' ') => {
            toggle(player);
            None
        }
        KeyCode::Up => {
            player.set_volume((player.volume() + 0.05).min(1.0));
            None
        }
        KeyCode::Down => {
            player.set_volume((player.volume() - 0.05).max(0.0));
            None
        }
        _ => None,
    }
}

fn toggle(player: &Player) {
    if player.is_paused() {
        player.play();
    } else {
        player.pause();
    }
}

fn handle_media(event: MediaControlEvent, player: &Player, position: Duration) -> Option<Control> {
    match event {
        MediaControlEvent::Play => player.play(),
        MediaControlEvent::Pause | MediaControlEvent::Stop => player.pause(),
        MediaControlEvent::Toggle => toggle(player),
        MediaControlEvent::Next => return Some(Control::Leave(Action::Next)),
        MediaControlEvent::Previous => return Some(Control::Leave(Action::Previous)),
        MediaControlEvent::Quit => return Some(Control::Leave(Action::Quit)),
        MediaControlEvent::Seek(SeekDirection::Forward) => {
            return Some(Control::Seek(position + SEEK_STEP));
        }
        MediaControlEvent::Seek(SeekDirection::Backward) => {
            return Some(Control::Seek(position.saturating_sub(SEEK_STEP)));
        }
        MediaControlEvent::SetPosition(target) => return Some(Control::Seek(target.0)),
        _ => {}
    }
    None
}

pub fn run(
    terminal: &mut DefaultTerminal,
    session: &mut Session,
    path: &Path,
    info: &Info,
    paused: bool,
) -> io::Result<Action> {
    let mut blade = Blade::new();
    if !blade.enabled {
        return Err(io::Error::other("video needs the kitty terminal"));
    }
    if let Some(media) = session.media.as_mut() {
        media.announce(&crate::display_title(path), "video", Some(info.duration));
    }

    let (mut start, mut paused, mut serial) = (Duration::ZERO, paused, 0u64);
    let _background = BlackBackground::new()?;
    terminal.clear()?;

    // Each pass starts fresh decoders, which is how seeking and resizing work
    let action = 'restart: loop {
        let size = terminal.size()?;
        let screen = Rect::new(0, 0, size.width, size.height);
        let (width, height) = frame_size(screen)?;
        // Four rows at the very bottom: the sword, then the time under its handle
        let strip = Rect::new(
            screen.width.min(2),
            screen.height.saturating_sub(4),
            screen.width.saturating_sub(4),
            screen.height.min(4),
        );

        let mut command = ffmpeg(path, start);
        command.arg("-vf").arg(video_filter(info, width, height));
        command.args([
            "-an", "-sn", "-pix_fmt", "rgb24", "-f", "rawvideo", "pipe:1",
        ]);
        let (_video, video_out) = spawn(command)?;

        let mut command = if info.has_audio {
            let mut command = ffmpeg(path, start);
            command.args(["-vn", "-sn"]);
            command
        } else {
            // Silence gives a silent video the same clock as any other
            let mut command = Command::new("ffmpeg");
            command
                .args(["-v", "quiet", "-nostdin", "-f", "lavfi"])
                .args(["-i", "anullsrc=r=48000:cl=stereo", "-t"])
                .arg(format!(
                    "{:.3}",
                    info.duration.saturating_sub(start).as_secs_f64()
                ));
            command
        };
        command.args(["-ac", "2", "-ar"]).arg(RATE.to_string());
        command.args(["-f", "f32le", "pipe:1"]);
        let (_audio, audio_out) = spawn(command)?;

        let frames = read_chunks(video_out, width as usize * height as usize * 3, 3);
        let chunks = read_chunks(audio_out, 8192, 64);
        // Wait for the first sound here so the audio thread never has to
        let first = chunks
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| io::Error::other("ffmpeg produced no audio"))?;

        let player = Player::connect_new(session.device.mixer());
        player.set_volume(session.volume);
        if paused {
            player.pause();
        }
        player.append(PcmSource {
            chunks,
            current: decode(&first),
        });

        let mut next_frame = 0u64;
        loop {
            if player.empty() {
                break 'restart Action::Finished;
            }
            let played = player.get_pos();
            let position = start + played;

            // Audio is the clock, so late frames are dropped to stay in sync
            let due = (played.as_secs_f64() * f64::from(FPS)) as u64;
            let mut latest = None;
            while next_frame <= due {
                let Ok(frame) = frames.try_recv() else { break };
                latest = Some(frame);
                next_frame += 1;
            }
            if let Some(frame) = latest {
                serial += 1;
                send_frame(&frame, width, height, screen, serial)?;
            }

            if !session.hide_blade {
                let ratio = (position.as_secs_f64() / info.duration.as_secs_f64()).min(1.0);
                blade.set_label(format!("{} / {}", clock(position), clock(info.duration)));
                blade.show(strip, HILT_COLS, ratio, player.is_paused())?;
            }

            let mut control = None;
            if let Some(media) = session.media.as_mut() {
                media.update(player.is_paused(), position);
                if let Some(event) = media.next_event() {
                    control = handle_media(event, &player, position);
                }
            }
            if event::poll(Duration::from_millis(8))? {
                match event::read()? {
                    Event::Key(key) if key.kind == KeyEventKind::Press => {
                        control = handle_key(key, &player, position);
                    }
                    Event::Resize(..) => control = Some(Control::Seek(position)),
                    _ => {}
                }
            }

            session.volume = player.volume();
            match control {
                Some(Control::Leave(action)) => break 'restart action,
                Some(Control::Seek(target)) => {
                    // Stop just short of the end so there is still something to play
                    start = target.min(info.duration.saturating_sub(Duration::from_secs(1)));
                    paused = player.is_paused();
                    terminal.clear()?;
                    blade.reset();
                    continue 'restart;
                }
                Some(Control::ToggleBlade) => {
                    session.hide_blade = !session.hide_blade;
                    blade.clear()?;
                }
                // The resize that follows rebuilds the picture at the new size
                Some(Control::Fullscreen) => toggle_fullscreen(),
                None => {}
            }
        }
    };

    // Remove the images and any frame kitty hasn't collected
    let mut out = io::stdout().lock();
    out.write_all(b"\x1b_Ga=d,d=I,i=3,q=2\x1b\\")?;
    out.flush()?;
    let _ = fs::remove_file(Path::new("/dev/shm").join(shm_name(serial)));
    blade.clear()?;
    terminal.clear()?;
    Ok(action)
}
