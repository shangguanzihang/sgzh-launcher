//! The haptics to a DualSense on Bluetooth, which Windows gives no audio
//! endpoint, as a PS5 sends them to a wireless pad: with the launcher's
//! DualSense Haptics, unless `LARP_DS_BT_HAPTICS=0`.
//!
//! Over Bluetooth the pad takes its actuators' samples in HID output report
//! 0x32: 32 stereo frames of signed 8-bit samples at 3 kHz, one report each
//! 32/3000 s (10.67 ms), as a PS5 sends them to a wireless pad. The layout,
//! as SAxense (Egor Vorontsov, <https://apps.sdore.me/SAxense>) found it and
//! DSZ and godot-dualsense-native describe it, written here from those
//! descriptions ([`report`]):
//!
//! - 0: the id; 1: a sequence number in the high nibble (the pad does not
//!   hold to it: SDL's 0x31 always sends 0);
//! - 2..11: packet 0x11 (0x91: id 0x11 with a length byte; 7 bytes): 0xFE
//!   (input reports keep flowing, no microphone), four zeros, 0xFF, and a
//!   count of these reports;
//! - 11..77: packet 0x12 (0x92; 64 bytes): the samples, left and right
//!   interleaved;
//! - 138..142: the CRC-32 of 0xA2 (the Bluetooth HID output header) and
//!   bytes 0..138, as SDL seals its 0x31.
//!
//! The samples are the USB stream's ([`Band`]: low-passed below 1.5 kHz at
//! 48 kHz) at every 16th frame, which is what the pad reads of the USB
//! stream, rounded to 8 bits. A thread of ours sends them through a writer
//! from the pad's link (`super::super::link`; on SDL a handle of its own,
//! `SDL_hid_open_path`, where `SDL_hid_write` pads them to the longest
//! report, as Windows wants), between the transport's 0x31 reports, which
//! they leave as they are: these 0x32 reports carry no effects. They go
//! only while there is something to feel and for [`HOLD`] after; while
//! they do, they drive the actuators ([`streaming`]: the effects clear
//! "disable audio haptics"), with the title's motor levels added as tones
//! ([`super::rumble`]), else the pad's rumble emulation plays the motor
//! bytes. A pad on USB keeps the USB haptics.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use super::super::super::lock;
use super::super::{Link, PADS, RELEASING, Writer, active, crc32, logging, motors, settings};
use super::rumble::Tones;
use super::{Band, PLAYING, RING, stats};

/// The report's id and size.
const ID: u8 = 0x32;
const SIZE: usize = 142;
/// 3 kHz frames per report, and mixer (48 kHz) frames per 3 kHz frame.
const FRAMES: usize = 32;
const STEP: usize = 16;
/// Mixer frames per report.
const IN: usize = FRAMES * STEP;
/// One report's time: 32 frames at 3 kHz.
const PERIOD: Duration = Duration::from_nanos(10_666_667);
/// Reports start once this much is queued (21 ms: a report's frames and as
/// many again for the mixer's bursts), and again after the queue ran dry.
const PRIME: usize = 2 * IN;
/// More than this queued (43 ms: the mixer's clock ahead of ours) goes back
/// to [`PRIME`], the oldest frames dropped.
const MOST: usize = 4 * IN;
/// Reports go on this long after the last sample that is not 0.
const HOLD: Duration = Duration::from_millis(500);
/// Writes failing in a row for about half a second: the pad is gone, or
/// takes no more; tried again after [`FAILED_PAUSE`].
const FAILURES: u32 = 48;
const FAILED: &str = "writes to the pad failed";
const FAILED_PAUSE: Duration = Duration::from_secs(10);
/// `LARP_DS_LOG`: the stream's numbers this often.
const LOG_EVERY: Duration = Duration::from_secs(10);

/// The launcher's DualSense Haptics on, and not `LARP_DS_BT_HAPTICS=0`.
pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        settings::get().haptics && !std::env::var("LARP_DS_BT_HAPTICS").is_ok_and(|v| off(&v))
    })
}

/// `0`, `off`, `false` or `no`.
fn off(v: &str) -> bool {
    ["0", "off", "false", "no"]
        .iter()
        .any(|o| v.trim().eq_ignore_ascii_case(o))
}

/// A pad is open for the stream: the mixer hook copies frames for it.
static LISTENING: AtomicBool = AtomicBool::new(false);
/// Reports are going to the pad: the haptics drive its actuators.
static STREAMING: AtomicBool = AtomicBool::new(false);

pub(super) fn listening() -> bool {
    LISTENING.load(Ordering::Relaxed)
}

/// Whether the haptics reach the pad over Bluetooth now.
pub(super) fn streaming() -> bool {
    STREAMING.load(Ordering::Acquire)
}

/// Whether the haptics go to an open pad over Bluetooth: they are on here and
/// a DualSense is open on Bluetooth, so the pad's USB audio is not needed.
pub(super) fn serving() -> bool {
    enabled() && bluetooth_pad().is_some()
}

/// The stream's thread: waits for a DualSense on Bluetooth while no USB
/// haptics play, and streams to it.
pub(super) fn run() {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
    };
    // SAFETY: this thread of ours. Its reports keep time (10.67 ms).
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
    tracing::info!("DualSense: haptics over Bluetooth: on (LARP_DS_BT_HAPTICS=0 turns them off)");
    let mut refused: Option<u64> = None;
    loop {
        if RELEASING.load(Ordering::Acquire) {
            return;
        }
        let mut pause = Duration::from_secs(1);
        if active()
            && !PLAYING.load(Ordering::Acquire)
            && let Some((pad, link)) = bluetooth_pad()
        {
            match link.open() {
                None => {
                    if refused != Some(pad) {
                        tracing::warn!(
                            "DualSense: haptics over Bluetooth: the pad did not open; trying again every second"
                        );
                        refused = Some(pad);
                    }
                }
                Some(mut writer) => {
                    refused = None;
                    let end = stream(writer.as_mut(), pad);
                    // The writer closes here.
                    drop(writer);
                    tracing::info!("DualSense: haptics over Bluetooth: stopped ({end})");
                    if end == FAILED {
                        pause = FAILED_PAUSE;
                    }
                }
            }
        }
        std::thread::sleep(pause);
    }
}

/// An open DualSense on Bluetooth: its number and link.
fn bluetooth_pad() -> Option<(u64, Arc<dyn Link>)> {
    lock(&PADS)
        .iter()
        .find(|pad| pad.bluetooth)
        .map(|pad| (pad.id, Arc::clone(&pad.link)))
}

/// Streams through `writer` to the open pad numbered `pad` until it goes,
/// the USB haptics play or the process ends; why it ended.
fn stream(writer: &mut dyn Writer, pad: u64) -> &'static str {
    LISTENING.store(true, Ordering::Release);
    lock(&RING).clear();
    tracing::info!(
        "DualSense: haptics over Bluetooth: streaming to the pad (report 0x32, 3 kHz, 8-bit) while there is something to feel"
    );
    let mut stream = Stream::new();
    let mut numbers = Numbers::default();
    let mut logged = Instant::now();
    let mut failing = 0u32;
    let mut deadline = Instant::now();
    let end = loop {
        deadline += PERIOD;
        let now = Instant::now();
        if let Some(wait) = deadline.checked_duration_since(now) {
            std::thread::sleep(wait);
        } else if now - deadline > PERIOD {
            // Behind by more than a report: from now on (the queue's
            // [`MOST`] drops what piled up).
            numbers.late += 1;
            deadline = now;
        }
        if RELEASING.load(Ordering::Acquire) || !active() {
            break "the pad is no longer in use";
        }
        if PLAYING.load(Ordering::Acquire) {
            break "the USB haptics play";
        }
        if !lock(&PADS)
            .iter()
            .any(|open| open.bluetooth && open.id == pad)
        {
            break "the pad went";
        }
        if logging() && logged.elapsed() >= LOG_EVERY {
            numbers.underruns = std::mem::take(&mut stream.underruns);
            numbers.log();
            numbers = Numbers::default();
            logged = Instant::now();
        }
        let dropped = stream.take(&mut lock(&RING));
        stats::DROPPED.fetch_add(dropped as u64, Ordering::Relaxed);
        let report = stream.report(Instant::now(), Tones::target(motors()));
        let Some(report) = report else {
            STREAMING.store(false, Ordering::Release);
            continue;
        };
        if !STREAMING.swap(true, Ordering::AcqRel) {
            stats::STARTS.fetch_add(1, Ordering::Relaxed);
        }
        if !writer.write(&report) {
            numbers.failed += 1;
            failing += 1;
            if failing >= FAILURES {
                break FAILED;
            }
        } else {
            failing = 0;
            numbers.reports += 1;
            stats::PLAYED.fetch_add(IN as u64, Ordering::Relaxed);
        }
    };
    if logging() {
        numbers.underruns = stream.underruns;
        numbers.log();
    }
    LISTENING.store(false, Ordering::Release);
    STREAMING.store(false, Ordering::Release);
    end
}

/// `LARP_DS_LOG`: what the stream did since the last line.
#[derive(Default)]
struct Numbers {
    reports: u64,
    failed: u64,
    late: u64,
    underruns: u64,
}

impl Numbers {
    fn log(&self) {
        if self.reports + self.failed + self.late + self.underruns > 0 {
            tracing::info!(
                reports = self.reports,
                failed = self.failed,
                late = self.late,
                underruns = self.underruns,
                "DualSense: haptics over Bluetooth"
            );
        }
    }
}

/// The stream between reports.
struct Stream {
    band: Band,
    /// The title's motor levels, as the pad's rumble emulation plays them.
    tones: Tones,
    /// The next report's mixer frames.
    input: [[f32; 2]; IN],
    /// Whether enough was queued to take frames (see [`PRIME`]).
    primed: bool,
    /// When the last sample that is not 0 was made.
    sound: Option<Instant>,
    sequence: u8,
    counter: u8,
    /// Reports' frames the queue lacked (each a gap) since the last log.
    underruns: u64,
}

impl Stream {
    fn new() -> Stream {
        Stream {
            band: Band::new(),
            tones: Tones::default(),
            input: [[0.0; 2]; IN],
            primed: false,
            sound: None,
            sequence: 0,
            counter: 0,
            underruns: 0,
        }
    }

    /// Takes the next report's frames from `queue` (the mixer's), silence for
    /// those it lacks; the frames dropped from it.
    fn take(&mut self, queue: &mut VecDeque<[f32; 2]>) -> usize {
        let mut dropped = 0;
        if queue.len() > MOST {
            dropped = queue.len() - PRIME;
            queue.drain(..dropped);
        }
        if !self.primed && queue.len() >= PRIME {
            self.primed = true;
        }
        let n = if self.primed { queue.len().min(IN) } else { 0 };
        if self.primed && n < IN {
            self.primed = false;
            self.underruns += 1;
        }
        let frames = queue.drain(..n).chain(std::iter::repeat([0.0; 2]));
        for (slot, frame) in self.input.iter_mut().zip(frames) {
            *slot = frame;
        }
        dropped
    }

    /// The report for the frames taken and the tones for the motor levels
    /// `target` ([`Tones::target`]), at `now`, when one goes: while there
    /// is something to feel, and for [`HOLD`] after.
    fn report(&mut self, now: Instant, target: [f32; 2]) -> Option<[u8; SIZE]> {
        if self.tones.sounding(target) {
            for frame in &mut self.input {
                let tone = self.tones.next(target);
                *frame = [frame[0] + tone[0], frame[1] + tone[1]];
            }
        }
        let samples = samples(&mut self.band, &self.input);
        if samples.iter().any(|&s| s != 0) {
            self.sound = Some(now);
        }
        if !self
            .sound
            .is_some_and(|at| now.saturating_duration_since(at) < HOLD)
        {
            return None;
        }
        self.sequence = (self.sequence + 1) & 0x0f;
        self.counter = self.counter.wrapping_add(1);
        Some(report(self.sequence, self.counter, &samples))
    }
}

/// One report's samples: [`Band`]'s output at every [`STEP`]th frame of
/// `input`, rounded to 8 bits, left and right interleaved.
fn samples(band: &mut Band, input: &[[f32; 2]; IN]) -> [i8; 2 * FRAMES] {
    let mut out = [0i8; 2 * FRAMES];
    for (pair, frames) in out.chunks_exact_mut(2).zip(input.chunks_exact(STEP)) {
        let (&last, rest) = frames.split_last().expect("STEP frames");
        for &frame in rest {
            band.feed(frame);
        }
        let [left, right] = band.push(last);
        pair[0] = quantize(left);
        pair[1] = quantize(right);
    }
    out
}

/// A sample (-1..1) as the pad's signed 8 bits, rounded to the nearest.
fn quantize(x: f32) -> i8 {
    (x.clamp(-1.0, 1.0) * 127.0).round() as i8
}

/// Report 0x32 (see the module's notes).
fn report(sequence: u8, counter: u8, samples: &[i8; 2 * FRAMES]) -> [u8; SIZE] {
    /// A packet header: its id, and 0x80 for "a length byte follows".
    const SIZED: u8 = 0x80;
    let mut r = [0u8; SIZE];
    r[0] = ID;
    r[1] = (sequence & 0x0f) << 4;
    r[2..11].copy_from_slice(&[SIZED | 0x11, 7, 0xfe, 0, 0, 0, 0, 0xff, counter]);
    r[11] = SIZED | 0x12;
    r[12] = (2 * FRAMES) as u8;
    for (byte, &sample) in r[13..13 + 2 * FRAMES].iter_mut().zip(samples) {
        *byte = sample as u8;
    }
    let crc = crc32(&[&[0xa2], &r[..SIZE - 4]]);
    r[SIZE - 4..].copy_from_slice(&crc.to_le_bytes());
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_layout() {
        let samples: [i8; 64] = std::array::from_fn(|i| i as i8 - 32);
        let r = report(5, 200, &samples);
        assert_eq!(r.len(), 142);
        assert_eq!(r[..2], [0x32, 0x50]);
        assert_eq!(r[2..11], [0x91, 0x07, 0xfe, 0, 0, 0, 0, 0xff, 200]);
        assert_eq!(r[11..13], [0x92, 0x40]);
        // Left then right, as two's complement bytes.
        assert_eq!((r[13], r[14], r[76]), (0xe0, 0xe1, 31));
        assert!(r[77..138].iter().all(|&b| b == 0));
        let crc = u32::from_le_bytes(r[138..].try_into().unwrap());
        assert_eq!(crc, crc32(&[&[0xa2], &r[..138]]));
        // The CRC of 0xA2 alone: SAxense's starting register, inverted.
        assert_eq!(crc32(&[&[0xa2]]), 0xeada_2d49);
        // The sequence keeps to its nibble.
        assert_eq!(report(0x1f, 0, &samples)[1], 0xf0);
    }

    #[test]
    fn quantized_symmetric_and_clamped() {
        assert_eq!(quantize(0.0), 0);
        assert_eq!(quantize(1.0), 127);
        assert_eq!(quantize(-1.0), -127);
        assert_eq!(quantize(50.0), 127);
        assert_eq!(quantize(-50.0), -127);
        assert_eq!(quantize(0.5 / 127.0 - 1e-4), 0);
        assert_eq!(quantize(1.5 / 127.0), 2);
        assert_eq!(quantize(f32::NAN), 0);
    }

    /// The peak of what the pad gets (in 8-bit steps) for a tone at `hz`
    /// of amplitude 0.5, after the filter's start.
    fn peak(hz: f32) -> i32 {
        let mut band = Band::new();
        let mut input = [[0f32; 2]; IN];
        let mut peak = 0;
        for block in 0..40 {
            for (i, frame) in input.iter_mut().enumerate() {
                let t = (block * IN + i) as f32 / 48_000.0;
                *frame = [0.5 * (2.0 * std::f32::consts::PI * hz * t).sin(); 2];
            }
            let out = samples(&mut band, &input);
            if block >= 4 {
                peak = out.iter().fold(peak, |m, &s| m.max(i32::from(s).abs()));
            }
        }
        peak
    }

    #[test]
    fn three_khz_samples_of_the_band() {
        // 0.5 is 63.5 steps; the band passes these whole. (Tones whose
        // 3 kHz samples walk across the peak: 1 kHz, a third of 3 kHz,
        // would be sampled at three fixed phases.)
        for hz in [50.0, 150.0, 400.0, 700.0] {
            let p = peak(hz);
            assert!((62..=64).contains(&p), "{hz} Hz: peak {p}");
        }
        // Above 1.5 kHz the 3 kHz samples would fold it back: it is gone.
        for hz in [1700.0, 2500.0, 6000.0] {
            let p = peak(hz);
            assert!(p <= 1, "{hz} Hz folds back at {p}");
        }
    }

    #[test]
    fn primes_holds_and_stops() {
        let start = Instant::now();
        let at = |n: u32| start + PERIOD * n;
        let mut stream = Stream::new();
        let mut queue: VecDeque<[f32; 2]> = VecDeque::new();
        // Less than PRIME queued: nothing taken, nothing sent.
        queue.extend(std::iter::repeat_n([0.5; 2], IN));
        stream.take(&mut queue);
        assert_eq!(queue.len(), IN);
        assert!(stream.report(at(0), [0.0; 2]).is_none());
        // Enough: a report's frames go; something to feel, so a report.
        queue.extend(std::iter::repeat_n([0.5; 2], IN));
        stream.take(&mut queue);
        assert_eq!(queue.len(), IN);
        let first = stream.report(at(1), [0.0; 2]).expect("a report");
        assert_eq!(first[..2], [0x32, 0x10]);
        assert_eq!(first[10], 1);
        // Silence from here (the filter's tail first): reports go on for
        // HOLD after the last sound, then stop.
        let mut last = None;
        for n in 2..200 {
            queue.extend(std::iter::repeat_n([0.0; 2], IN));
            stream.take(&mut queue);
            if stream.report(at(n), [0.0; 2]).is_some() {
                last = Some(n);
            }
        }
        // From the first report: the sound reaches into the next block (the
        // filter's tail), then HOLD.
        let last = last.expect("the tail and the hold");
        let held = at(last) - at(1);
        assert!(held >= HOLD && held < HOLD + PERIOD * 4, "{held:?}");
        assert_eq!(stream.underruns, 0);
    }

    #[test]
    fn the_motors_alone_stream_as_tones() {
        let start = Instant::now();
        let mut stream = Stream::new();
        let mut queue: VecDeque<[f32; 2]> = VecDeque::new();
        // No haptics and no rumble: nothing goes.
        stream.take(&mut queue);
        assert!(stream.report(start, [0.0; 2]).is_none());
        // The heavy motor at full: reports go, its tone on the left only.
        let full = Tones::target((u16::MAX, 0));
        let mut left = 0;
        for n in 1..20 {
            stream.take(&mut queue);
            let r = stream
                .report(start + PERIOD * n, full)
                .expect("a report for the motor");
            let samples = &r[13..13 + 2 * FRAMES];
            left = samples
                .chunks_exact(2)
                .fold(left, |m, p| m.max(i32::from(p[0] as i8).abs()));
            assert!(
                samples.chunks_exact(2).all(|p| p[1] == 0),
                "the light motor is still"
            );
        }
        // 0.65 of full scale is 82.55 steps; the 3 kHz samples of a 60 Hz
        // sine come within a step of its peak.
        assert!((81..=83).contains(&left), "peak {left}");
    }

    #[test]
    fn a_dry_queue_is_a_gap_and_a_full_one_is_cut() {
        let mut stream = Stream::new();
        let mut queue: VecDeque<[f32; 2]> = std::iter::repeat_n([0.25; 2], 5 * IN).collect();
        // Over MOST: back to PRIME, then a report's frames taken.
        assert_eq!(stream.take(&mut queue), 5 * IN - PRIME);
        assert_eq!(queue.len(), PRIME - IN);
        // Half a report left: taken, the rest silence, and primed again later.
        queue.truncate(IN / 2);
        stream.take(&mut queue);
        assert!(queue.is_empty());
        assert_eq!(stream.underruns, 1);
        assert_eq!(stream.input[IN / 2 - 1], [0.25; 2]);
        assert_eq!(stream.input[IN / 2], [0.0; 2]);
        queue.extend(std::iter::repeat_n([0.25; 2], IN));
        stream.take(&mut queue);
        assert_eq!(queue.len(), IN, "waits for PRIME again");
    }
}
