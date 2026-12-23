//! `LARP_DS_RECORD=1`: what the title asked of the pad and the effects
//! blocks built from it, to `dualsense_effects.txt` in the working folder.
//! Replayed ([`replay`], in the tests), a recording must give the same
//! blocks byte for byte, so the trigger, light bar and motor logic can be
//! checked on another transport: each block is the 47 bytes that USB and
//! Bluetooth reports share, before the transport frames it. The haptics are
//! recorded on their own (`super::haptics`).
//!
//! One line per event, in the order they happened. The title's effects and
//! the blocks built from them are written under [`super::TITLE`]'s lock, so
//! a block follows every effect it was built from.
//!
//! - `# ...`: a comment; the first says what wrote the file.
//! - `s <triggers> <haptics> <light bar>`: the launcher's settings
//!   (`strong`, `medium`, `weak` or `off`; `1` or `0`; `title` or `rrggbb`).
//! - `c <ms> <pad> <bluetooth>`: a DualSense opened (`1` on Bluetooth).
//! - `f <ms> <target> <kind> <values>`: an effect object of the title's: its
//!   target (2 L2, 3 R2, 4 the light bar), its kind, its 16 value bytes.
//! - `o <ms> <pad> <heavy> <light> <playing> <audio> <block>`: a block built
//!   for a pad: the motor levels it was given (0..65535), whether the haptics
//!   reached the pad (`1` or `0`), the speaker's audio (`u` untouched, `s`
//!   speaker, `r` restored), and the 47 bytes.
//! - `r <ms> <pad>`: the transport refused that pad's last block.
//! - `d <ms> <pad>`: the pad closed.
//!
//! Times are milliseconds from the start of the recording; bytes are hex.

use std::fmt::Write as _;
use std::io::{LineWriter, Write as _};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use super::settings::{Lightbar, Settings};
use super::speaker::Audio;
use super::{EFFECTS, Input, lock};

const NAME: &str = "dualsense_effects.txt";
/// Lines written at most: about an hour of driving, some 50 MB.
const MAX_LINES: u32 = 400_000;

struct Recording {
    file: LineWriter<std::fs::File>,
    start: Instant,
    lines: u32,
}

static RECORDING: Mutex<Option<Recording>> = Mutex::new(None);

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_DS_RECORD").is_ok_and(|v| v.trim() == "1"))
}

/// Starts the recording with this run's settings, if it is on.
pub(super) fn start(settings: &Settings) {
    if !on() {
        return;
    }
    let made = std::fs::File::create(NAME).and_then(|file| {
        let mut file = LineWriter::new(file);
        writeln!(file, "# VODKA DualSense effects recording, format 1")?;
        file.write_all(settings_line(settings).as_bytes())?;
        Ok(file)
    });
    match made {
        Ok(file) => {
            *lock(&RECORDING) = Some(Recording {
                file,
                start: Instant::now(),
                lines: 2,
            });
            tracing::info!(
                "DualSense: recording the title's pad effects and the blocks built from them to {NAME}"
            );
        }
        Err(e) => tracing::warn!("DualSense: no effects recording ({NAME}: {e})"),
    }
}

/// Writes the line `line` makes of the time, while the recording runs.
fn write(line: impl FnOnce(u64) -> String) {
    if !on() {
        return;
    }
    let mut recording = lock(&RECORDING);
    let Some(r) = recording.as_mut() else {
        return;
    };
    let ms = r.start.elapsed().as_millis() as u64;
    r.lines += 1;
    if r.file.write_all(line(ms).as_bytes()).is_err() || r.lines >= MAX_LINES {
        let _ = r.file.flush();
        tracing::info!(
            lines = r.lines,
            "DualSense: effects recording done ({NAME})"
        );
        *recording = None;
    }
}

pub(super) fn opened(pad: u64, bluetooth: bool) {
    write(|ms| format!("c {ms} {pad} {}\n", u8::from(bluetooth)));
}

pub(super) fn closed(pad: u64) {
    write(|ms| format!("d {ms} {pad}\n"));
}

pub(super) fn effect(target: u32, kind: i32, values: &[u8; 16]) {
    write(|ms| effect_line(ms, target, kind, values));
}

pub(super) fn output(pad: u64, input: &Input, block: &[u8; EFFECTS]) {
    write(|ms| output_line(ms, pad, input, block));
}

pub(super) fn refused(pad: u64) {
    write(|ms| format!("r {ms} {pad}\n"));
}

fn settings_line(settings: &Settings) -> String {
    let lightbar = match settings.lightbar {
        Lightbar::Title => "title".to_owned(),
        Lightbar::Held(colour) => hex(&colour),
    };
    format!(
        "s {} {} {lightbar}\n",
        settings.triggers.name(),
        u8::from(settings.haptics)
    )
}

fn effect_line(ms: u64, target: u32, kind: i32, values: &[u8; 16]) -> String {
    format!("f {ms} {target} {kind} {}\n", hex(values))
}

fn output_line(ms: u64, pad: u64, input: &Input, block: &[u8; EFFECTS]) -> String {
    let audio = match input.audio {
        Audio::Untouched => 'u',
        Audio::Speaker => 's',
        Audio::Restored => 'r',
    };
    let (heavy, light) = input.levels;
    format!(
        "o {ms} {pad} {heavy} {light} {} {audio} {}\n",
        u8::from(input.playing),
        hex(block)
    )
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

#[cfg(test)]
fn unhex<const N: usize>(text: &str) -> Option<[u8; N]> {
    if text.len() != 2 * N {
        return None;
    }
    let mut out = [0u8; N];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(text.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

/// Replays a recording through the module's own logic ([`super::take`] for
/// the title's effects, [`super::Output`] for the blocks), from the settings
/// it names, and checks every block against the recorded one. Each block
/// goes to `deliver` with its pad's transport (`true` on Bluetooth), as a
/// transport's send gets it; a refusal the recording shows is replayed as
/// one. The number of blocks, or the first that differs.
#[cfg(test)]
pub(super) fn replay(
    text: &str,
    mut deliver: impl FnMut(bool, &[u8; EFFECTS]),
) -> Result<usize, String> {
    use super::super::ps5_trigger::Intensity;
    use super::{Output, PadId, Title};

    let lines: Vec<(usize, Vec<&str>)> = text
        .lines()
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty() && !l.starts_with('#'))
        .map(|(n, l)| (n + 1, l.split_ascii_whitespace().collect()))
        .collect();
    let mut settings = Settings::PS5;
    let mut title = Title::default();
    // Each open pad: its transport and its reports.
    let mut pads: Vec<(u64, bool, Output)> = Vec::new();
    let mut blocks = 0;
    for (i, (n, words)) in lines.iter().enumerate() {
        let bad = || format!("line {n}: {}", words.join(" "));
        let word = |k: usize| words.get(k).copied().ok_or_else(bad);
        let number = |k: usize| word(k)?.parse::<u64>().map_err(|_| bad());
        match words[0] {
            "s" => {
                settings.triggers = Intensity::parse(Some(word(1)?));
                settings.haptics = word(2)? == "1";
                settings.lightbar = match word(3)? {
                    "title" => Lightbar::Title,
                    colour => Lightbar::Held(unhex(colour).ok_or_else(bad)?),
                };
            }
            "c" => {
                let pad = number(2)?;
                pads.retain(|p| p.0 != pad);
                pads.push((pad, word(3)? == "1", Output::new(PadId(pad))));
            }
            "d" => {
                let pad = number(2)?;
                pads.retain(|p| p.0 != pad);
            }
            "f" => {
                let target = number(2)? as u32;
                let kind = word(3)?.parse::<i32>().map_err(|_| bad())?;
                let values = unhex::<16>(word(4)?).ok_or_else(bad)?;
                super::take(&mut title, target, kind, &values);
            }
            "o" => {
                let pad = number(2)?;
                let input = Input {
                    levels: (number(3)? as u16, number(4)? as u16),
                    playing: word(5)? == "1",
                    audio: match word(6)? {
                        "u" => Audio::Untouched,
                        "s" => Audio::Speaker,
                        "r" => Audio::Restored,
                        _ => return Err(bad()),
                    },
                    title,
                };
                let recorded = unhex::<EFFECTS>(word(7)?).ok_or_else(bad)?;
                let Some((_, bluetooth, output)) = pads.iter_mut().find(|p| p.0 == pad) else {
                    return Err(format!("{}: no pad {pad} open", bad()));
                };
                let Some(built) = output.build(&settings, input) else {
                    return Err(format!("{}: nothing built, a block recorded", bad()));
                };
                if built != recorded {
                    return Err(format!("{}: built {}", bad(), hex(&built)));
                }
                // The recording's next line for this pad says whether the
                // transport took it.
                let refused = lines[i + 1..]
                    .iter()
                    .map(|(_, w)| w)
                    .find(|w| matches!(w[0], "o" | "r" | "d") && w.get(2) == Some(&words[2]))
                    .is_some_and(|w| w[0] == "r");
                let bluetooth = *bluetooth;
                output.hand_over(&built, |block| {
                    deliver(bluetooth, block);
                    !refused
                });
                // The retry waits a second of the game's time, not the
                // replay's: the next recorded block says when it came.
                output.retry = None;
                blocks += 1;
            }
            "r" => {}
            _ => return Err(bad()),
        }
    }
    Ok(blocks)
}

#[cfg(test)]
mod tests {
    use super::super::link::Writer;
    use super::super::{Output, PadId, Title, report, speaker, take};
    use super::*;

    /// A transport that writes the pad's reports itself, as the HID reader
    /// would: what it wrote.
    #[derive(Default)]
    struct Wrote(Vec<Vec<u8>>);

    impl Writer for Wrote {
        fn write(&mut self, report: &[u8]) -> bool {
            self.0.push(report.to_vec());
            true
        }
    }

    /// The effects block inside a report, its CRC checked on Bluetooth.
    fn block_of(report: &[u8]) -> [u8; EFFECTS] {
        match (report[0], report.len()) {
            (0x02, 48) => report[1..].try_into().unwrap(),
            (0x31, 78) => {
                let crc = super::super::crc32(&[&[0xa2], &report[..74]]);
                assert_eq!(u32::from_le_bytes(report[74..].try_into().unwrap()), crc);
                report[3..3 + EFFECTS].try_into().unwrap()
            }
            other => panic!("not an output report: {other:?}"),
        }
    }

    /// A short session as the recorder writes it: a pad opens on USB, the
    /// title aims (L2), fires a pistol (R2), sets the light bar and
    /// rumbles, the transport refuses a block once; the pad reconnects over
    /// Bluetooth and the same happens again (the aim, already set, makes no
    /// block there). The blocks are the module's own, as when it recorded
    /// them.
    fn session() -> String {
        let values = |hex: &str| {
            let mut v = [0u8; 16];
            for (i, b) in v.iter_mut().enumerate().take(hex.len() / 2) {
                *b = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap();
            }
            v
        };
        // (target, kind, values): on-foot aim, a pistol, a colour, a release.
        let aim = (2, 7, "0101010101010101020100");
        let pistol = (3, 4, "0206020000000000000000");
        let colour = (4, 1, "ff2000");
        let release = (3, 3, "0000000000000001000000");
        let steps: [(&[(u32, i32, &str)], (u16, u16), bool); 6] = [
            (&[], (0, 0), false),
            (&[aim], (0, 0), false),
            (&[pistol, colour], (0x8000, 0x4000), false),
            (&[], (0xffff, 0x8000), true),
            (&[], (0, 0), false),
            (&[release], (0, 0), false),
        ];
        let mut text = String::from("# test\n");
        text += &settings_line(&Settings::PS5);
        let mut ms = 0;
        let mut title = Title::default();
        for (pad, bluetooth) in [(1u64, false), (2, true)] {
            text += &format!("c {ms} {pad} {}\n", u8::from(bluetooth));
            let mut output = Output::new(PadId(pad));
            for (effects, levels, refuse) in steps {
                for &(target, kind, hex) in effects {
                    let v = values(hex);
                    text += &effect_line(ms, target, kind, &v);
                    take(&mut title, target, kind, &v);
                }
                let input = Input {
                    levels,
                    playing: bluetooth,
                    audio: speaker::Audio::Untouched,
                    title,
                };
                // As the recorder: a line for each block built.
                if let Some(block) = output.build(&Settings::PS5, input) {
                    text += &output_line(ms, pad, &input, &block);
                    output.hand_over(&block, |_| !refuse);
                    output.retry = None;
                    if refuse {
                        text += &format!("r {ms} {pad}\n");
                    }
                }
                ms += 16;
            }
            text += &format!("d {ms} {pad}\n");
        }
        text
    }

    #[test]
    fn a_recording_replays_to_the_same_blocks_on_either_transport() {
        let text = session();
        // SDL's way: the block as `SDL_SendGamepadEffect` takes it.
        let mut sdl = Vec::new();
        let n = replay(&text, |_, block| sdl.push(*block)).unwrap();
        assert_eq!(n, text.lines().filter(|l| l.starts_with("o ")).count());
        assert_eq!(n, 11);
        // A transport that writes the reports itself, through a `Writer`.
        let mut wrote = Wrote::default();
        replay(&text, |bluetooth, block| {
            wrote.write(&report(block, bluetooth));
        })
        .unwrap();
        let raw: Vec<_> = wrote.0.iter().map(|r| block_of(r)).collect();
        assert_eq!(raw, sdl);
        assert_eq!(wrote.0[0][0], 0x02);
        assert_eq!(wrote.0[6][0], 0x31);
        // After the reconnect the title's state goes to the pad again: the
        // aim on L2 and the light bar's colour.
        assert_eq!(sdl[6][0] & 0x08, 0x08);
        assert_eq!(sdl[6][21..32], sdl[1][21..32]);
        assert_eq!(sdl[6][44..47], [0xff, 0x20, 0x00]);
    }

    #[test]
    fn a_block_that_differs_fails_the_replay() {
        let text = session();
        let line = text.lines().position(|l| l.starts_with("o ")).unwrap();
        let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
        // The light bar's red, the block's byte 44, last but two.
        let l = &mut lines[line];
        let at = l.len() - 6;
        l.replace_range(at..at + 2, "7f");
        let err = replay(&lines.join("\n"), |_, _| {}).unwrap_err();
        assert!(err.starts_with(&format!("line {}:", line + 1)), "{err}");
    }

    #[test]
    fn the_replay_takes_the_recorded_settings() {
        assert_eq!(settings_line(&Settings::PS5), "s strong 1 title\n");
        let held = Settings {
            triggers: super::super::super::ps5_trigger::Intensity::Weak,
            haptics: false,
            lightbar: Lightbar::Held([0x12, 0x34, 0x56]),
        };
        assert_eq!(settings_line(&held), "s weak 0 123456\n");
        // A block built with the light bar held: the replay builds the same
        // only if it reads the setting back.
        let input = Input {
            levels: (0, 0),
            playing: true,
            audio: speaker::Audio::Untouched,
            title: Title::default(),
        };
        let block = Output::new(PadId(1)).build(&held, input).unwrap();
        assert_eq!(block[44..47], [0x12, 0x34, 0x56]);
        let text = settings_line(&held) + "c 0 1 0\n" + &output_line(0, 1, &input, &block);
        assert_eq!(replay(&text, |_, _| {}), Ok(1));
        let ps5 = text.replacen("s weak 0 123456", "s strong 1 title", 1);
        assert!(replay(&ps5, |_, _| {}).is_err());
    }

    /// Replays `text` twice, once into SDL's send and once through a raw
    /// [`Writer`] with each pad's framing, and checks both carry the same
    /// blocks. The number of blocks.
    fn both_ways(name: &str, text: &str) -> usize {
        let mut sdl = Vec::new();
        let n = replay(text, |_, block| sdl.push(*block)).unwrap_or_else(|e| panic!("{name}: {e}"));
        let mut wrote = Wrote::default();
        replay(text, |bluetooth, block| {
            wrote.write(&report(block, bluetooth));
        })
        .unwrap();
        assert_eq!(
            wrote.0.iter().map(|r| block_of(r)).collect::<Vec<_>>(),
            sdl,
            "{name}"
        );
        n
    }

    /// Two recordings of real play (`record/`): over Bluetooth with the
    /// controller turned off and on mid-game, and over USB with Vibration &
    /// Haptics Strength at 0 for a while, then the cable pulled and the
    /// controller back over Bluetooth. Every block rebuilds byte for byte.
    #[test]
    fn the_recorded_runs_replay() {
        let runs = [
            (
                "bluetooth-reconnect",
                include_str!("record/bluetooth-reconnect.txt"),
                195,
            ),
            (
                "usb-then-bluetooth",
                include_str!("record/usb-then-bluetooth.txt"),
                99,
            ),
        ];
        for (name, text, blocks) in runs {
            assert_eq!(both_ways(name, text), blocks, "{name}");
        }
    }

    /// `LARP_DS_REPLAY=<path>`: replays a recording a run made (both ways,
    /// as above). `cargo test ... replays_a_recording -- --ignored`.
    #[test]
    #[ignore = "needs LARP_DS_REPLAY, a recording's path"]
    fn replays_a_recording() {
        let path = std::env::var("LARP_DS_REPLAY").expect("LARP_DS_REPLAY");
        let text = std::fs::read_to_string(&path).unwrap();
        let n = both_ways(&path, &text);
        eprintln!("{path}: {n} blocks, the same on both");
    }
}
