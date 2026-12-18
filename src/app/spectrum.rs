//! The music visualiser: bars of the spectrum of the music being played.
//!
//! The media engine plays the sound but gives no access to it, so the file is
//! decoded once more, on a thread of its own, by a Media Foundation source reader.
//! The spectrum is computed [`FPS`] times a second of the music and kept; the
//! player then shows the part at its position. Decoding runs far ahead of the
//! playback (an MP3 decodes hundreds of times faster than it plays), and seeking
//! needs nothing more: the frames of the whole file end up known.

use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Instant;

/// Bars of the spectrum, from the bass on the left to the treble on the right.
pub(super) const BANDS: usize = 40;
/// Spectrum frames per second of music.
const FPS: f64 = 30.0;
/// Samples the spectrum is computed over: ~93 ms at 44.1 kHz, enough to tell
/// the bass notes apart.
const WINDOW: usize = 4096;
/// The frequencies the bars cover, Hz.
const LOW_HZ: f32 = 40.0;
const HIGH_HZ: f32 = 16_000.0;
/// Levels below the floor show no bar, the ceiling and above a full one, dB.
const FLOOR_DB: f32 = -60.0;
const CEIL_DB: f32 = -16.0;

/// The spectrum of one file, filled in by the decoding thread.
#[derive(Default)]
pub(super) struct Spectrum {
    frames: Mutex<Vec<[u8; BANDS]>>,
    stop: AtomicBool,
}

impl Spectrum {
    /// The bars (0…1) at `seconds` of the music; `None` where it is not decoded yet.
    pub(super) fn at(&self, seconds: f64) -> Option<[f32; BANDS]> {
        let frames = self.frames.lock().unwrap_or_else(|e| e.into_inner());
        let f = seconds.max(0.0) * FPS;
        let i = f as usize;
        let a = frames.get(i)?;
        let b = frames.get(i + 1).unwrap_or(a);
        let t = (f - i as f64) as f32;
        Some(std::array::from_fn(|k| (f32::from(a[k]) * (1.0 - t) + f32::from(b[k]) * t) / 255.0))
    }

    /// Tell the decoding thread to give up.
    pub(super) fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    fn append(&self, new: &mut Vec<[u8; BANDS]>) {
        if !new.is_empty() {
            self.frames.lock().unwrap_or_else(|e| e.into_inner()).append(new);
        }
    }
}

/// Turns a stream of mono samples into spectrum frames.
struct Analyzer {
    /// Samples since the start of the file.
    total: u64,
    /// The next frame to compute.
    next: u64,
    /// Samples between frames (fractional: 44 100 / 30 = 1 470).
    hop: f64,
    /// The last [`WINDOW`] samples, a ring.
    ring: Vec<f32>,
    window: Vec<f32>,
    /// Turns a window's magnitude into an amplitude of 1 for a full-scale sine.
    norm: f32,
    /// Per bar: its range of FFT bins (fractional) and a tilt, dB.
    bands: Vec<(f32, f32, f32)>,
    twiddles: Vec<(f32, f32)>,
    buf: Vec<(f32, f32)>,
}

impl Analyzer {
    fn new(rate: u32) -> Self {
        let rate = rate.max(8000) as f32;
        let window: Vec<f32> = (0..WINDOW)
            .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / WINDOW as f32).cos())
            .collect();
        let norm = 2.0 / window.iter().sum::<f32>();
        let bin = |hz: f32| hz * WINDOW as f32 / rate;
        let high = HIGH_HZ.min(rate * 0.45);
        let bands = (0..BANDS)
            .map(|k| {
                let hz = |k: f32| LOW_HZ * (high / LOW_HZ).powf(k / BANDS as f32);
                let (lo, hi) = (hz(k as f32), hz(k as f32 + 1.0));
                // music has less energy up high: +3 dB an octave around 1 kHz keeps
                // the treble bars from looking dead
                let tilt = 3.0 * ((lo * hi).sqrt() / 1000.0).log2();
                (bin(lo), bin(hi), tilt)
            })
            .collect();
        let twiddles = (0..WINDOW / 2)
            .map(|i| {
                let a = -std::f32::consts::TAU * i as f32 / WINDOW as f32;
                (a.cos(), a.sin())
            })
            .collect();
        Self {
            total: 0,
            next: 0,
            hop: f64::from(rate) / FPS,
            ring: vec![0.0; WINDOW],
            window,
            norm,
            bands,
            twiddles,
            buf: vec![(0.0, 0.0); WINDOW],
        }
    }

    /// Feed samples; the frames they complete go to `out`.
    fn push(&mut self, samples: &[f32], out: &mut Vec<[u8; BANDS]>) {
        for &s in samples {
            self.ring[(self.total % WINDOW as u64) as usize] = if s.is_finite() { s } else { 0.0 };
            self.total += 1;
            // frame n is centred at its moment, n / FPS seconds
            if self.total >= (self.next as f64 * self.hop) as u64 + WINDOW as u64 / 2 {
                out.push(self.frame());
                self.next += 1;
            }
        }
    }

    /// The rest of the frames once the file has ended.
    fn finish(&mut self, out: &mut Vec<[u8; BANDS]>) {
        let silence = [0.0; WINDOW / 2];
        self.push(&silence, out);
    }

    fn frame(&mut self) -> [u8; BANDS] {
        let start = (self.total % WINDOW as u64) as usize;
        for i in 0..WINDOW {
            self.buf[i] = (self.ring[(start + i) % WINDOW] * self.window[i], 0.0);
        }
        fft(&mut self.buf, &self.twiddles);
        let mag = |i: usize| {
            let (re, im) = self.buf[i.min(WINDOW / 2)];
            (re * re + im * im).sqrt() * self.norm
        };
        std::array::from_fn(|k| {
            let (lo, hi, tilt) = self.bands[k];
            let amp = if hi - lo < 1.0 {
                // narrower than a bin (the bass): read between the bins
                let c = (lo + hi) / 2.0;
                let i = c as usize;
                let t = c - i as f32;
                mag(i) * (1.0 - t) + mag(i + 1) * t
            } else {
                (lo.ceil() as usize..=hi.floor() as usize).map(mag).fold(0.0, f32::max)
            };
            let db = 20.0 * amp.max(1e-9).log10() + tilt;
            (((db - FLOOR_DB) / (CEIL_DB - FLOOR_DB)).clamp(0.0, 1.0) * 255.0).round() as u8
        })
    }
}

/// In-place radix-2 FFT; `data.len()` is a power of two, `twiddles` its first half
/// of e^(−2πik/n).
fn fft(data: &mut [(f32, f32)], twiddles: &[(f32, f32)]) {
    let n = data.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            data.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let step = n / len;
        for start in (0..n).step_by(len) {
            for k in 0..len / 2 {
                let (wr, wi) = twiddles[k * step];
                let (ar, ai) = data[start + k];
                let (br, bi) = data[start + k + len / 2];
                let (tr, ti) = (br * wr - bi * wi, br * wi + bi * wr);
                data[start + k] = (ar + tr, ai + ti);
                data[start + k + len / 2] = (ar - tr, ai - ti);
            }
        }
        len <<= 1;
    }
}

/// Decode `file` and fill `spectrum`, until the end or [`Spectrum::stop`].
/// Errors only mean no visualiser: the player reports its own.
pub(super) fn analyse(file: &std::path::Path, spectrum: &Spectrum) {
    #[cfg(windows)]
    decode::run(file, spectrum);
    #[cfg(not(windows))]
    let _ = (file, spectrum);
}

#[cfg(windows)]
mod decode {
    use super::{Analyzer, Spectrum};
    use std::path::Path;
    use windows::core::HSTRING;
    use windows::Win32::Media::MediaFoundation::*;
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

    pub(super) fn run(file: &Path, spectrum: &Spectrum) {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            if MFStartup(MF_VERSION, MFSTARTUP_FULL).is_ok() {
                let _ = decode(file, spectrum);
                let _ = MFShutdown();
            }
            CoUninitialize();
        }
    }

    unsafe fn decode(file: &Path, spectrum: &Spectrum) -> windows::core::Result<()> {
        unsafe {
            let reader = MFCreateSourceReaderFromURL(&HSTRING::from(file.as_os_str()), None)?;
            let stream = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
            reader.SetStreamSelection(stream, true)?;
            let wanted = MFCreateMediaType()?;
            wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            wanted.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_Float)?;
            reader.SetCurrentMediaType(stream, None, &wanted)?;
            let actual = reader.GetCurrentMediaType(stream)?;
            let rate = actual.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)?;
            let channels = actual.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)?.max(1) as usize;
            let mut analyzer = Analyzer::new(rate);
            let mut mono = Vec::new();
            let mut frames = Vec::new();
            while !spectrum.stopped() {
                let mut flags = 0u32;
                let mut sample = None;
                reader.ReadSample(stream, 0, None, Some(&mut flags), None, Some(&mut sample))?;
                if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                    break;
                }
                let Some(sample) = sample else { continue };
                let buffer = sample.ConvertToContiguousBuffer()?;
                let mut data = std::ptr::null_mut();
                let mut len = 0u32;
                buffer.Lock(&mut data, None, Some(&mut len))?;
                let floats = std::slice::from_raw_parts(data as *const f32, len as usize / 4);
                mono.clear();
                mono.extend(floats.chunks_exact(channels).map(|c| c.iter().sum::<f32>() / channels as f32));
                buffer.Unlock()?;
                analyzer.push(&mono, &mut frames);
                spectrum.append(&mut frames);
            }
            analyzer.finish(&mut frames);
            spectrum.append(&mut frames);
            Ok(())
        }
    }
}

/// What the bars show now: they follow the music with a quick rise and a slower
/// fall, and a cap over each bar marks its recent peak.
pub(super) struct Bars {
    levels: [f32; BANDS],
    peaks: [f32; BANDS],
    last: Option<Instant>,
}

impl Default for Bars {
    fn default() -> Self {
        Self { levels: [0.0; BANDS], peaks: [0.0; BANDS], last: None }
    }
}

impl Bars {
    /// Move towards `target` (silence when `None`). True while anything still moves.
    pub(super) fn step(&mut self, target: Option<[f32; BANDS]>) -> bool {
        let now = Instant::now();
        let dt = self.last.map_or(0.0, |t| now.duration_since(t).as_secs_f32()).min(0.1);
        self.last = Some(now);
        let target = target.unwrap_or([0.0; BANDS]);
        let rise = 1.0 - (-dt * 28.0).exp();
        let fall = 1.0 - (-dt * 7.0).exp();
        let mut moving = false;
        for k in 0..BANDS {
            let l = &mut self.levels[k];
            *l += (target[k] - *l) * if target[k] > *l { rise } else { fall };
            let p = &mut self.peaks[k];
            *p = if *l >= *p { *l } else { (*p - dt * 0.45).max(*l) };
            moving |= *l > 0.002 || *p > 0.002 || target[k] > 0.0;
        }
        moving
    }

    /// The loudness of the bass, 0…1: the glow behind the bars pulses with it.
    fn bass(&self) -> f32 {
        self.levels[..BANDS / 6].iter().sum::<f32>() / (BANDS / 6) as f32
    }

    /// Draw into `area`: bars mirrored around its middle line, the accent colour
    /// shading into violet towards the treble, a glow pulsing with the bass, and
    /// the music sign while it is quiet.
    pub(super) fn paint(&self, painter: &egui::Painter, area: Rect) {
        let accent = BLUE();
        let energy = self.levels.iter().sum::<f32>() / BANDS as f32;
        let c = area.center();
        let bass = self.bass();
        if bass > 0.01 {
            let r = area.height() * (0.25 + 0.35 * bass);
            for (i, alpha) in [(1.0, 0.05), (0.66, 0.06), (0.33, 0.08)] {
                painter.circle_filled(c, r * i, accent.gamma_multiply(alpha * bass.min(1.0) * 1.6));
            }
        }
        let quiet = (1.0 - energy * 6.0).clamp(0.0, 1.0);
        if quiet > 0.0 {
            let icon = Rect::from_center_size(c, vec2(64.0, 64.0));
            icons::glyph(painter, icon, Glyph::Music, accent.gamma_multiply(quiet));
        }
        let pad = 16.0;
        let slot = ((area.width() - 2.0 * pad) / BANDS as f32).clamp(3.0, 18.0);
        let bar_w = (slot * 0.62).max(2.0);
        let left = c.x - slot * BANDS as f32 / 2.0;
        let half = (area.height() / 2.0 - 10.0).max(4.0);
        let cap_color = mix(MUTED(), CARD(), 0.2);
        for k in 0..BANDS {
            let x = left + slot * (k as f32 + 0.5);
            let t = k as f32 / (BANDS - 1) as f32;
            let color = mix(accent, PURPLE, t * 0.75);
            let h = (self.levels[k] * half).max(1.5);
            let bar = Rect::from_center_size(pos2(x, c.y), vec2(bar_w, h * 2.0));
            painter.rect_filled(bar, rad(bar_w / 2.0), color);
            let peak = self.peaks[k] * half;
            if peak > h + 3.0 {
                for dir in [-1.0, 1.0] {
                    let y = c.y + dir * (peak + 1.0);
                    let cap = Rect::from_center_size(pos2(x, y), vec2(bar_w, 2.0));
                    painter.rect_filled(cap, rad(1.0), cap_color.gamma_multiply(0.8));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f32, rate: u32, seconds: f32, amp: f32) -> Vec<f32> {
        (0..(rate as f32 * seconds) as usize)
            .map(|i| amp * (std::f32::consts::TAU * hz * i as f32 / rate as f32).sin())
            .collect()
    }

    fn loudest(frame: &[u8; BANDS]) -> usize {
        (0..BANDS).max_by_key(|&k| frame[k]).unwrap()
    }

    #[test]
    fn a_tone_lights_its_own_bar() {
        for rate in [44_100, 48_000] {
            let mut a = Analyzer::new(rate);
            let mut frames = Vec::new();
            a.push(&tone(1000.0, rate, 1.0, 0.5), &mut frames);
            a.finish(&mut frames);
            assert_eq!(frames.len(), 31, "a frame every 1/30 s, both ends included");
            let frame = frames[15];
            // the band of 1 kHz on the log scale between LOW_HZ and HIGH_HZ
            let expected = ((1000.0f32 / LOW_HZ).ln() / (HIGH_HZ / LOW_HZ).ln() * BANDS as f32) as usize;
            assert_eq!(loudest(&frame), expected);
            assert!(frame[expected] > 200, "a loud tone fills the bar: {}", frame[expected]);
            assert!(frame[2] < 40 && frame[BANDS - 2] < 40, "far bars stay low: {frame:?}");
        }
    }

    #[test]
    fn bass_goes_left_treble_right() {
        let mut a = Analyzer::new(44_100);
        let mut low = Vec::new();
        a.push(&tone(60.0, 44_100, 0.5, 0.5), &mut low);
        let mut a = Analyzer::new(44_100);
        let mut high = Vec::new();
        a.push(&tone(8000.0, 44_100, 0.5, 0.5), &mut high);
        assert!(loudest(&low[10]) <= 3, "{:?}", low[10]);
        assert!(loudest(&high[10]) > BANDS - 8, "{:?}", high[10]);
    }

    #[test]
    fn silence_shows_nothing() {
        let mut a = Analyzer::new(44_100);
        let mut frames = Vec::new();
        a.push(&vec![0.0; 44_100], &mut frames);
        assert!(frames.iter().all(|f| f.iter().all(|&v| v == 0)));
    }

    #[test]
    fn frames_are_read_by_time() {
        let s = Spectrum::default();
        let mut frames = vec![[0u8; BANDS], [255u8; BANDS]];
        s.append(&mut frames);
        assert_eq!(s.at(0.0).unwrap()[0], 0.0);
        assert!((s.at(0.5 / FPS).unwrap()[0] - 0.5).abs() < 0.01, "between frames");
        assert_eq!(s.at(1.0 / FPS).unwrap()[0], 1.0);
        assert!(s.at(1.0).is_none(), "not decoded yet");
    }

    #[test]
    fn bars_settle_to_silence() {
        let mut bars = Bars::default();
        bars.levels = [1.0; BANDS];
        bars.peaks = [1.0; BANDS];
        for _ in 0..100 {
            bars.last = Some(Instant::now() - std::time::Duration::from_millis(50));
            bars.step(None);
        }
        assert!(!bars.step(None), "everything has fallen");
    }
}

/// Decodes a real file and prints how full the bars are, to tune [`FLOOR_DB`]
/// and [`CEIL_DB`]: `QUOKKA_TEST_MEDIA=song.mp3 cargo test spectrum_of_a_real_file -- --ignored --nocapture`
#[cfg(test)]
#[test]
#[ignore]
fn spectrum_of_a_real_file() {
    let file = std::path::PathBuf::from(std::env::var("QUOKKA_TEST_MEDIA").expect("QUOKKA_TEST_MEDIA"));
    let s = Spectrum::default();
    let started = Instant::now();
    analyse(&file, &s);
    let frames = s.frames.lock().unwrap();
    println!("{} frames ({:.0} s of music) in {:?}", frames.len(), frames.len() as f64 / FPS, started.elapsed());
    assert!(frames.len() as f64 > FPS * 5.0);
    let mean: Vec<u32> = (0..BANDS).map(|k| frames.iter().map(|f| u32::from(f[k])).sum::<u32>() / frames.len() as u32).collect();
    println!("mean per bar: {mean:?}");
    let full = frames.iter().flat_map(|f| f.iter()).filter(|&&v| v == 255).count();
    println!("bars at full height: {:.1} %", full as f64 * 100.0 / (frames.len() * BANDS) as f64);
}
