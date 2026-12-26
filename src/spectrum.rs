use std::collections::VecDeque;
use std::ops::Range;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rodio::source::SeekError;
use rodio::{ChannelCount, Sample, SampleRate, Source};
use rustfft::num_complex::Complex;
use rustfft::{Fft, FftPlanner};

const FFT_SIZE: usize = 2048;

pub type Samples = Arc<Mutex<VecDeque<Sample>>>;

pub fn shared_buffer() -> Samples {
    Arc::new(Mutex::new(VecDeque::with_capacity(FFT_SIZE)))
}
// the tap
pub struct Tap<S> {
    inner: S,
    shared: Samples,
    sum: Sample,
    count: u16,
}

impl<S: Source> Tap<S> {
    pub fn new(inner: S, shared: Samples) -> Self {
        Self {
            inner,
            shared,
            sum: 0.0,
            count: 0,
        }
    }
}

impl<S: Source> Iterator for Tap<S> {
    type Item = Sample;

    fn next(&mut self) -> Option<Sample> {
        let sample = self.inner.next()?;
        self.sum += sample;
        self.count += 1;

        if self.count >= self.inner.channels().get() {
            // try_lock so the audio thread never waits on the screen
            if let Ok(mut buffer) = self.shared.try_lock() {
                if buffer.len() == FFT_SIZE {
                    buffer.pop_front();
                }
                buffer.push_back(self.sum / f32::from(self.count));
            }
            self.sum = 0.0;
            self.count = 0;
        }
        Some(sample)
    }
}

impl<S: Source> Source for Tap<S> {
    fn current_span_len(&self) -> Option<usize> {
        self.inner.current_span_len()
    }

    fn channels(&self) -> ChannelCount {
        self.inner.channels()
    }

    fn sample_rate(&self) -> SampleRate {
        self.inner.sample_rate()
    }

    fn total_duration(&self) -> Option<Duration> {
        self.inner.total_duration()
    }

    fn try_seek(&mut self, position: Duration) -> Result<(), SeekError> {
        self.inner.try_seek(position)
    }
}
// analyzer
pub struct Analyzer {
    samples: Samples,
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    buffer: Vec<Complex<f32>>,
    levels: Vec<f32>,
    sample_rate: f32,
}

impl Analyzer {
    pub fn new(samples: Samples, sample_rate: u32) -> Self {
        let step = std::f32::consts::TAU / (FFT_SIZE - 1) as f32;
        Self {
            samples,
            fft: FftPlanner::new().plan_fft_forward(FFT_SIZE),
            window: (0..FFT_SIZE)
                .map(|i| 0.5 - 0.5 * (step * i as f32).cos())
                .collect(),
            buffer: Vec::with_capacity(FFT_SIZE),
            levels: Vec::new(),
            sample_rate: sample_rate as f32,
        }
    }

    pub fn levels(&mut self, bars: usize, playing: bool) -> &[f32] {
        self.levels.resize(bars, 0.0);
        self.buffer.clear();
        if playing {
            if let Ok(samples) = self.samples.lock() {
                let windowed = samples.iter().zip(&self.window);
                self.buffer
                    .extend(windowed.map(|(s, w)| Complex::new(s * w, 0.0)));
            }
        }
        self.buffer.resize(FFT_SIZE, Complex::default());
        self.fft.process(&mut self.buffer);

        for (i, level) in self.levels.iter_mut().enumerate() {
            let peak = self.buffer[bin_range(i, bars, self.sample_rate)]
                .iter()
                .map(|c| c.norm())
                .fold(0.0, f32::max);
            let decibels = 20.0 * (peak / (FFT_SIZE as f32 / 4.0)).log10();
            let target = ((decibels + 60.0) / 60.0).clamp(0.0, 1.0);
            *level = target.max(*level * 0.85);
        }
        &self.levels
    }
}

fn bin_range(index: usize, bars: usize, sample_rate: f32) -> Range<usize> {
    let top = (sample_rate / 2.0).min(16_000.0);
    let edge = |i: usize| 40.0 * (top / 40.0).powf(i as f32 / bars as f32);
    let bin = |frequency: f32| (frequency * FFT_SIZE as f32 / sample_rate) as usize;

    let start = bin(edge(index)).clamp(1, FFT_SIZE / 2 - 1);
    let end = bin(edge(index + 1)).clamp(start + 1, FFT_SIZE / 2);
    start..end
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bins_stay_in_bounds() {
        for i in 0..100 {
            let range = bin_range(i, 100, 44_100.0);
            assert!(!range.is_empty() && range.end <= FFT_SIZE / 2);
        }
    }
}
