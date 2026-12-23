//! The title's motor levels as tones on the actuators, while the haptics
//! drive them.
//!
//! The pad takes its actuators' input from one source at a time: the audio
//! haptics, or its rumble emulation of the motor bytes ("disable audio
//! haptics", `0x02`: see `super::super::with_source`). While our haptics
//! stream plays, the motor bytes are not felt. The PS5 build sends its motor
//! levels all the same (`scePadSetVibration` in its pad update, PS5 eboot
//! `0x84123b0`, whether or not its haptics play), so they are played here as
//! the pad's rumble emulation plays them, added to the haptics: the heavy
//! motor as a 60 Hz sine on the left actuator, the light one as a 120 Hz
//! sine on the right, each in proportion to its level, at most
//! [`GAIN`] of full scale. The tones and the gain are the ones skuza-oss/vodka
//! #3451 measured for its Bluetooth mix (`bt_mix.rs`: the pad's rumble
//! emulation plays 60 and 120 Hz at every motor speed, plain sines).
//!
//! The frames are made at the mixer's 48 kHz, ahead of [`super::Band`],
//! which passes both tones whole, for the USB stream and the Bluetooth one
//! (`super::bluetooth`) alike.

use std::f32::consts::TAU;

/// Frames per second.
const RATE: f32 = 48_000.0;
/// The heavy motor's tone; the light one's is twice it.
const HEAVY_HZ: f32 = 60.0;
/// A motor at full level, as a share of full scale.
pub(in super::super) const GAIN: f32 = 0.65;
/// A level goes from silence to full in this many frames (5.3 ms, a mixer
/// frame): no click when a motor starts, stops or changes.
const RAMP: f32 = 256.0;
/// After the tones stop, frames still sent so [`super::Band`] plays out its
/// tail (its 385 taps).
const TAIL: usize = 400;

/// The tones' state between frames.
pub(in super::super) struct Tones {
    phase: f32,
    /// The levels now (heavy, light), as shares of full scale.
    levels: [f32; 2],
    /// Frames sent since both levels reached 0.
    quiet: usize,
}

impl Default for Tones {
    /// Stopped: no tone and no tail.
    fn default() -> Tones {
        Tones {
            phase: 0.0,
            levels: [0.0; 2],
            quiet: TAIL,
        }
    }
}

impl Tones {
    /// The levels to reach for the motor levels (heavy, light; 0..65535).
    pub(in super::super) fn target((heavy, light): (u16, u16)) -> [f32; 2] {
        [heavy, light].map(|m| f32::from(m) * (GAIN / f32::from(u16::MAX)))
    }

    /// Whether there is something to send for `target`: a tone, or the
    /// filter's tail after one.
    pub(in super::super) fn sounding(&self, target: [f32; 2]) -> bool {
        target.iter().chain(&self.levels).any(|&l| l > 0.0) || self.quiet < TAIL
    }

    /// The next frame's tones (left, right), moving the levels towards
    /// `target`.
    pub(in super::super) fn next(&mut self, target: [f32; 2]) -> [f32; 2] {
        const STEP: f32 = GAIN / RAMP;
        for (level, &goal) in self.levels.iter_mut().zip(&target) {
            *level += (goal - *level).clamp(-STEP, STEP);
            if *level < 1e-6 {
                *level = 0.0;
            }
        }
        let frame = [
            self.phase.sin() * self.levels[0],
            (2.0 * self.phase).sin() * self.levels[1],
        ];
        self.phase = (self.phase + TAU * HEAVY_HZ / RATE) % TAU;
        self.quiet = if self.levels == [0.0; 2] {
            self.quiet.saturating_add(1)
        } else {
            0
        };
        frame
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The amplitude at `hz` of `samples` (one channel, at 48 kHz).
    fn amplitude(samples: &[f32], hz: f64) -> f64 {
        let (mut x, mut y) = (0.0, 0.0);
        for (i, &v) in samples.iter().enumerate() {
            let (sin, cos) = (std::f64::consts::TAU * hz * i as f64 / f64::from(RATE)).sin_cos();
            x += f64::from(v) * cos;
            y += f64::from(v) * sin;
        }
        2.0 * x.hypot(y) / samples.len() as f64
    }

    #[test]
    fn heavy_left_at_60_hz_and_light_right_at_120() {
        let mut tones = Tones::default();
        let target = Tones::target((0x8000, 0x4000));
        for _ in 0..RAMP as usize {
            tones.next(target);
        }
        // A whole number of 60 Hz cycles: 1 s.
        let frames: Vec<[f32; 2]> = (0..48_000).map(|_| tones.next(target)).collect();
        let left: Vec<f32> = frames.iter().map(|f| f[0]).collect();
        let right: Vec<f32> = frames.iter().map(|f| f[1]).collect();
        let heavy = f64::from(GAIN) * 0x8000 as f64 / 65535.0;
        let light = f64::from(GAIN) * 0x4000 as f64 / 65535.0;
        for (channel, hz, expected) in [
            (&left, 60.0, heavy),
            (&left, 120.0, 0.0),
            (&right, 120.0, light),
            (&right, 60.0, 0.0),
            (&left, 180.0, 0.0),
        ] {
            let actual = amplitude(channel, hz);
            assert!(
                (actual - expected).abs() < 0.002,
                "{hz} Hz: {actual} against {expected}"
            );
        }
    }

    #[test]
    fn levels_ramp_and_the_tail_ends() {
        let mut tones = Tones::default();
        assert!(!tones.sounding([0.0; 2]), "stopped: nothing to send");
        let full = Tones::target((u16::MAX, u16::MAX));
        assert!(tones.sounding(full));
        // No jump: one frame moves a level by a ramp's step at most.
        let first = tones.next(full);
        assert!(first.iter().all(|s| s.abs() <= GAIN / RAMP + 1e-6));
        for _ in 0..RAMP as usize {
            tones.next(full);
        }
        assert_eq!(tones.levels, [GAIN; 2]);
        // Stopped: down over a ramp, then the tail, then nothing.
        let mut sent = 0;
        while tones.sounding([0.0; 2]) {
            let f = tones.next([0.0; 2]);
            if sent > RAMP as usize {
                assert_eq!(f, [0.0; 2]);
            }
            sent += 1;
            assert!(sent < 10_000);
        }
        // A ramp (its last step may round to 0 a frame early), then the tail.
        assert!(
            (RAMP as usize + TAIL - 1..=RAMP as usize + TAIL).contains(&sent),
            "{sent}"
        );
    }

    #[test]
    fn silent_motors_make_silence() {
        let mut tones = Tones::default();
        for _ in 0..1000 {
            assert_eq!(tones.next(Tones::target((0, 0))), [0.0; 2]);
        }
    }
}
