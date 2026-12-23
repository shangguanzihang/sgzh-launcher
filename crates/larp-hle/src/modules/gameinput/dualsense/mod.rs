//! The DualSense as the title's PS5 build drives it.
//!
//! Ported from DualSense PS5 Parity by Chris346logo
//! (<https://github.com/Chris346logo/dualsense-ps5-parity>, commit
//! `e70d8a8`, GPL-3.0-or-later), written for CNF's larp. Whether a DualSense
//! gets it (`super::ps5_effects`) and who drives the pad
//! (`super::dualsense_through_sdl`: SDL so far, while the HID reader's own
//! DualSense support, `super::playstation`, stands aside) are decided outside
//! this module. The transport plugs in at [`link`], and the rest of this
//! module does not know which one carries the pad.
//!
//! The Xbox build keeps the PS5 build's pad code for everything the
//! DualSense does; what it lacks are the last steps to the pad. This module
//! puts them back, each as the PS5 build does it with the same title data:
//!
//! - adaptive triggers and the light bar: the effect objects the title
//!   builds (its pad class's apply, read here), encoded as the PS5's pad
//!   library encodes them (`trigger`), and the R2 notch the PS5 build adds
//!   in vehicles (`notch`);
//! - the Adaptive Speed Limiter: the PS5 build's gate that has the title
//!   hold the road's speed while R2 rests at the notch (`limiter`);
//! - rumble: the PS5 build's motor levels (`rumble`), sent as the bytes it
//!   hands `scePadSetVibration` and played by the pad's own rumble
//!   emulation; while the haptics drive the actuators, when the pad does
//!   not play those bytes, added to the haptics as that emulation plays
//!   them (`haptics::rumble`);
//! - haptics: the title's `PadHaptics` submix at the PS5 build's gain, on
//!   the pad's actuators over USB audio or, over Bluetooth, in the pad's
//!   haptics reports, band-limited as the PS5 sends it to the pad
//!   (`haptics`), with the car's engine haptics set from the PS5 build's
//!   settings objects (`vehicle`);
//! - the speaker: the PS5 build's `Pad` mix group, which the sounds made for
//!   the pad's speaker (the phone's sounds, the police radio) go to, on the
//!   pad's speaker over the same USB audio (`speaker`).
//!
//! `LARP_DS_LOG=1` logs four times a second what went to the pad and how the
//! title set the haptic levels (`watch`); `LARP_DS_RECORD=1` records the
//! title's effects with the reports built from them, for replay on another
//! transport (`record`), and the haptics (`haptics`).
//!
//! The hooks are placed once, before the title runs ([`install`]), and act
//! only while a DualSense is open ([`active`]); with any other pad the
//! title runs as it was. `LARP_DUALSENSE=0` leaves everything out.
//!
//! The reports go through the transport that has the pad ([`link`]):
//! [`Output`] builds the 47 bytes that USB and Bluetooth reports share
//! (SDL's `DS5EffectsState_t`) and hands them to the transport's send
//! ([`Output::send`]; SDL's is `SDL_SendGamepadEffect`). On the way out of
//! the process [`release`] writes the release report through the pad's
//! [`Link`].

mod haptics;
mod limiter;
mod link;
mod notch;
mod record;
mod rumble;
mod settings;
mod speaker;
mod trigger;
mod vehicle;
mod watch;

pub(super) use link::{Link, PadId, Writer};

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::lock;

/// The bytes of an output report both transports share, after the report
/// id (USB) or the id and two header bytes (Bluetooth).
pub(super) const EFFECTS: usize = 47;

/// One trigger's 11 effect bytes, as the pad takes them.
type Trigger = [u8; 11];

/// The light bar while the title has set no colour, or has reset it (a
/// type 2 effect, `scePadResetLightBar` on the PS5): off, as the title on a
/// PS5 leaves it until it sets one (the player LED stays as SDL lit it).
/// SDL lights it in the player's colour when it opens the pad; the first
/// report puts it out.
const LIGHTBAR_OFF: [u8; 3] = [0, 0, 0];
/// The light bar on the way out of the process: the first player's colour
/// (SDL's), as the console's own when a game closes.
const LIGHTBAR_SYSTEM: [u8; 3] = [0, 0, 0x40];

/// `LARP_DUALSENSE=0` (or `off`) leaves the pad to SDL as any other: the
/// HID reader's switch, read the same way (`super::playstation::mode`).
fn enabled() -> bool {
    super::playstation::mode() != super::playstation::Mode::Off
}

/// `LARP_DS_LOG=1`: what went to the pad, four times a second
/// (`haptics::trace`).
fn logging() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_DS_LOG").is_ok_and(|v| v.trim() == "1"))
}

/// DualSenses open, on whichever transport ([`opened`]).
static OPEN: AtomicU32 = AtomicU32::new(0);
/// Set on the way out: nothing more goes to the pad but the release.
static RELEASING: AtomicBool = AtomicBool::new(false);

/// Whether the PS5 build's behaviour is on: a DualSense is open.
pub(crate) fn active() -> bool {
    OPEN.load(Ordering::Relaxed) > 0 && !RELEASING.load(Ordering::Relaxed)
}

/// The PS5 menu's Adaptive Speed Limiter (+0x27c of its settings), which
/// both the R2 notch and the limiter ask: on while a DualSense is open,
/// unless `LARP_DS_SPEED_LIMITER=0` (as turning it off in that menu).
pub(crate) fn limiter_setting() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    active() && *ON.get_or_init(|| std::env::var("LARP_DS_SPEED_LIMITER").map_or(true, |v| v.trim() != "0"))
}

/// What the title asked of the pad last: each trigger's effect (`[0; 11]`
/// for none) and the light bar (`None` until it sets one, or after it
/// resets it: off).
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(super) struct Title {
    pub(super) left: Trigger,
    pub(super) right: Trigger,
    pub(super) lightbar: Option<[u8; 3]>,
}

static TITLE: Mutex<Title> = Mutex::new(Title {
    left: [0; 11],
    right: [0; 11],
    lightbar: None,
});

/// The title image, once the hooks are placed.
static BASE: AtomicUsize = AtomicUsize::new(0);

/// Places the hooks in the title image at `base` (the build whose hash is
/// `blake3_hex`), before the title runs.
pub fn install(blake3_hex: &str, base: usize) {
    if !enabled() {
        tracing::info!("DualSense: off (LARP_DUALSENSE=0)");
        return;
    }
    if blake3_hex != crate::mouselook::BUILD {
        tracing::info!("DualSense: no hooks for this build; the pad works as any other");
        return;
    }
    BASE.store(base, Ordering::Release);
    // SAFETY (every call): the image of `BUILD` at `base`, before the title
    // runs; each placement compares the bytes it replaces first.
    let placed = [
        ("trigger effects and light bar", unsafe { install_apply(base) }),
        ("R2 notch", unsafe { notch::install(base) }),
        ("adaptive speed limiter", unsafe { limiter::install(base) }),
        ("PS5 motor levels", unsafe { rumble::install(base) }),
        ("haptics", unsafe { haptics::install(base) }),
        ("speaker", unsafe { speaker::install(base) }),
        ("engine haptics settings", unsafe { vehicle::install(base) }),
    ];
    for (what, result) in placed {
        match result {
            Ok(()) => tracing::info!("DualSense: {what}: as on the PS5 while a DualSense is connected"),
            Err(e) => tracing::warn!("DualSense: {what}: not placed: {e}"),
        }
    }
    tracing::info!("DualSense: {}", settings::get());
    record::start(&settings::get());
    install_console_handler();
    if logging() {
        // SAFETY: as the placements above.
        unsafe { watch::install(base) };
        let _ = std::thread::Builder::new().name("dualsense trace".into()).spawn(|| loop {
            std::thread::sleep(Duration::from_millis(250));
            if active() {
                haptics::trace();
            }
        });
    }
}

/// The title's pad class apply (`0x140c16250`) and the slot of its table
/// that holds it.
const APPLY: usize = 0xc1_6250;
const APPLY_SLOT: usize = 0x65f_1cf0;
static APPLY_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

/// Points the pad class's apply slot at [`apply`].
///
/// # Safety
/// As [`install`]'s calls.
unsafe fn install_apply(base: usize) -> Result<(), String> {
    APPLY_ORIGINAL.store(base + APPLY, Ordering::Release);
    let hook = apply as *const () as usize;
    // SAFETY: the caller's; the slot holds the apply (compared first).
    unsafe {
        larp_loader::patch(
            base + APPLY_SLOT,
            &(base + APPLY).to_le_bytes(),
            &hook.to_le_bytes(),
        )
    }
    .map_err(|e| e.to_string())
}

/// In place of the pad class's apply: the title's own apply, then the
/// trigger and light bar effects of the list it was given are kept for the
/// pad. The list is `{ pointer to objects, count }`.
unsafe extern "system" fn apply(pad: *mut c_void, list: *const c_void) -> u8 {
    notch::set_pad(pad as usize);
    // SAFETY: the apply the slot held, with its arguments.
    let original: unsafe extern "system" fn(*mut c_void, *const c_void) -> u8 =
        unsafe { std::mem::transmute(APPLY_ORIGINAL.load(Ordering::Acquire)) };
    let result = unsafe { original(pad, list) };
    if active() {
        // SAFETY: the title's list; `capture` checks what it follows.
        unsafe { capture(list) };
    }
    result
}

/// Reads the effect objects in `list`. Each starts with its table (in the
/// image), whose second entry returns its kind; its target is at +8, its
/// values from +0x10. Targets: 0 and 1 the motors (rumble, which reaches
/// the pad already), 2 L2, 3 R2, 4 the light bar ([`take`]). The title
/// sends an effect when it changes: a trigger keeps its effect until the
/// next.
///
/// # Safety
/// `list` is null or the list the title passed its apply.
unsafe fn capture(list: *const c_void) {
    /// The image's mapped size (`SizeOfImage`), for checking pointers.
    const IMAGE_SIZE: usize = 0xb06_c200;
    let base = BASE.load(Ordering::Acquire);
    if list.is_null() || base == 0 {
        return;
    }
    let in_image = |address: usize| (base..base + IMAGE_SIZE).contains(&address);
    // SAFETY: the list's layout; the objects and their tables are checked
    // before each read through them.
    unsafe {
        let objects = std::ptr::read_unaligned(list.cast::<*const *const u8>());
        let count = std::ptr::read_unaligned(list.cast::<u8>().add(8).cast::<u32>());
        if objects.is_null() || count == 0 || count > 64 {
            return;
        }
        // Held for the whole list, so that a report is built from all of it
        // or none of it, and recorded after it (`record`).
        let mut title = lock(&TITLE);
        for index in 0..count as usize {
            let object = std::ptr::read_unaligned(objects.add(index));
            if object.is_null() {
                continue;
            }
            let table = std::ptr::read_unaligned(object.cast::<usize>());
            if !in_image(table) {
                continue;
            }
            let getter = std::ptr::read_unaligned((table as *const usize).add(1));
            if !in_image(getter) {
                continue;
            }
            let kind: unsafe extern "system" fn(*const u8) -> i32 = std::mem::transmute(getter);
            let kind = kind(object);
            let target = std::ptr::read_unaligned(object.add(8).cast::<u32>());
            let values = std::ptr::read_unaligned(object.add(0x10).cast::<[u8; 16]>());
            if (2..=4).contains(&target) {
                record::effect(target, kind, &values);
                take(&mut title, target, kind, &values);
            }
        }
    }
}

/// What one effect object of the title's (its target, kind and values, as
/// [`capture`] reads them) makes of `title`: 2 L2, 3 R2, 4 the light bar.
/// Anything else leaves it as it is. A recording replays through here too
/// (`record`).
fn take(title: &mut Title, target: u32, kind: i32, values: &[u8; 16]) {
    match target {
        2 | 3 => {
            let Some(effect) = trigger::decode(kind, values) else {
                return;
            };
            // One the PS5's pad library would refuse leaves the trigger as
            // it was, as there.
            let Some(bytes) = trigger::encode(effect) else {
                return;
            };
            // A release is no effect: the report sends the pad its release
            // once (`resolve`).
            let bytes = if bytes[0] == 0x05 { [0; 11] } else { bytes };
            if target == 2 {
                title.left = bytes;
            } else {
                title.right = bytes;
            }
        }
        4 => match kind {
            1 => title.lightbar = Some([values[0], values[1], values[2]]),
            2 => title.lightbar = None,
            _ => {}
        },
        _ => {}
    }
}

/// A motor level (0..=65535) as the PS5 build hands it to
/// `scePadSetVibration`: `(level * 0xff01) >> 24`, the level / 257 rounded
/// down.
fn motor_byte(level: u16) -> u8 {
    ((u32::from(level) * 0xff01) >> 24) as u8
}

/// The triggers to send after `sent`: a trigger whose effect ended gets the
/// pad's release (`0x05`) once, then nothing.
fn resolve(sent: Trigger, wanted: Trigger) -> Trigger {
    if wanted[0] != 0 {
        wanted
    } else if sent[0] != 0 && sent[0] != 0x05 {
        trigger::OFF
    } else {
        [0; 11]
    }
}

/// The 47 bytes for the motors (heavy, light), the triggers to send, the
/// light bar and the pad's audio (`speaker`).
fn effects(heavy: u8, light: u8, left: Trigger, right: Trigger, lightbar: [u8; 3], audio: speaker::Audio) -> [u8; EFFECTS] {
    let mut e = [0u8; EFFECTS];
    // Compatible vibration: the motor bytes, zero included (it stops).
    // "Disable audio haptics" (0x02) stays clear for the USB audio haptics,
    // which then drive the actuators ([`with_source`] sets it while none
    // play).
    e[0] = 0x01;
    // Motor power reduction, at none (byte 36: rumble in the low bits,
    // triggers in the high ones): the PS5's "Strong".
    e[1] = 0x40;
    e[2] = light;
    e[3] = heavy;
    if right[0] != 0 {
        e[0] |= 0x04;
        e[10..21].copy_from_slice(&right);
    }
    if left[0] != 0 {
        e[0] |= 0x08;
        e[21..32].copy_from_slice(&left);
    }
    // Every report sets the light bar, so SDL's colour never shows.
    e[1] |= 0x04;
    e[44..47].copy_from_slice(&lightbar);
    speaker::set_report(&mut e, audio);
    e
}

/// The actuators' source: the haptics (the PS5's, on the pad's USB audio or
/// in its Bluetooth reports) while they play, the motor levels added to
/// them as tones (`haptics::rumble`); else the rumble emulation ("disable
/// audio haptics", 0x02, as SDL and the HID reader send it): with the
/// haptics off, or with neither the pad's audio device nor the Bluetooth
/// stream. With 0x02 clear the pad plays none of the motor bytes, haptics
/// audio or not.
fn with_source(mut e: [u8; EFFECTS], haptics: bool) -> [u8; EFFECTS] {
    if !haptics {
        e[0] |= 0x02;
    }
    e
}

/// What one report carries, to send another only when it changes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Sent {
    heavy: u8,
    light: u8,
    audio: speaker::Audio,
    title: Title,
    /// Whether the haptics play on the actuators (see [`with_source`]): the
    /// launcher's DualSense Haptics on and the pad's USB audio playing.
    haptics: bool,
}

/// What a block is built from besides the settings: the title's motor
/// levels (heavy, light; 0..65535) as the transport hands them over, whether
/// the haptics reach the pad ([`haptics::playing`]), the speaker's audio
/// (`speaker`), and the title's trigger and light bar effects. A recording
/// keeps them (`record`).
#[derive(Clone, Copy, Debug)]
struct Input {
    levels: (u16, u16),
    playing: bool,
    audio: speaker::Audio,
    title: Title,
}

/// The reports for one open DualSense.
pub(super) struct Output {
    /// The pad's number ([`opened`]), for the recording.
    pad: u64,
    sent: Option<Sent>,
    /// What is waiting for the transport's answer ([`Output::hand_over`]).
    pending: Option<Sent>,
    /// After a refusal, when to try again.
    retry: Option<Instant>,
}

impl Output {
    /// The reports for the DualSense [`opened`] numbered `pad`.
    pub(super) fn new(pad: PadId) -> Output {
        Output {
            pad: pad.0,
            sent: None,
            pending: None,
            retry: None,
        }
    }

    /// Builds the block for the title's motor levels (heavy, light; 0..65535,
    /// after the in-game strength) and its trigger and light bar effects,
    /// when it differs from the last one sent, and hands it to `deliver`: the
    /// transport's send, which frames it its own way ([`report`] frames it as
    /// SDL does). `None` when there was nothing to send, else whether
    /// `deliver` took it. After a refusal the next try waits a second (SDL
    /// waits in a refused send, and its thread that sends also reads the
    /// pads).
    pub(super) fn send(
        &mut self,
        levels: (u16, u16),
        deliver: impl FnOnce(&[u8; EFFECTS]) -> bool,
    ) -> Option<bool> {
        let block = self.next(levels)?;
        Some(self.hand_over(&block, deliver))
    }

    /// The block for `levels` and what the title and the pad have now, when
    /// there is one to send.
    fn next(&mut self, (heavy, light): (u16, u16)) -> Option<[u8; EFFECTS]> {
        let settings = settings::get();
        let releasing = RELEASING.load(Ordering::Acquire);
        let levels = if settings.haptics && !releasing {
            (u32::from(heavy) << 16) | u32::from(light)
        } else {
            0
        };
        MOTORS.store(levels, Ordering::Relaxed);
        if releasing || self.retry.is_some_and(|at| Instant::now() < at) {
            return None;
        }
        let playing = haptics::playing();
        let audio = speaker::audio(
            self.sent.map_or(speaker::Audio::Untouched, |s| s.audio),
            false,
        );
        // Held while the block is built and recorded: the title's effects
        // come before or after it, whole (`capture`).
        let title = lock(&TITLE);
        let input = Input {
            levels: (heavy, light),
            playing,
            audio,
            title: *title,
        };
        let block = self.build(&settings, input)?;
        record::output(self.pad, &input, &block);
        drop(title);
        if logging() {
            stats::sent(motor_byte(heavy), motor_byte(light));
        }
        Some(block)
    }

    /// The block for `input` under `settings` when it differs from the last
    /// one sent: the part of [`Output::next`] that reads nothing else, which
    /// a recording replays (`record`).
    fn build(&mut self, settings: &settings::Settings, input: Input) -> Option<[u8; EFFECTS]> {
        let (heavy, light) = input.levels;
        let now = Sent {
            heavy: motor_byte(heavy),
            light: motor_byte(light),
            audio: input.audio,
            // The in-game Vibration & Haptics Strength, at 0 included,
            // leaves the triggers as they are, as on the PS5, where they
            // have options of their own (Adaptive Triggers Resistance and
            // Vibration, settings +0x210/+0x211): the title builds its
            // trigger effects at every strength (`super::Feedback` notes
            // it), and neither the PS5 build's pad apply (`0x1685c30`) nor
            // its pad update (`0x84123b0`, `scePadSetTriggerEffect`) looks
            // at the strength. The HID reader stops them at 0; here the
            // launcher's Adaptive Triggers switch does.
            title: settings.title(input.title),
            haptics: settings.haptics && input.playing,
        };
        if self.sent == Some(now) {
            return None;
        }
        let before = self.sent.map(|s| s.title).unwrap_or_default();
        self.pending = Some(now);
        let block = effects(
            now.heavy,
            now.light,
            resolve(before.left, now.title.left),
            resolve(before.right, now.title.right),
            now.title.lightbar.unwrap_or(LIGHTBAR_OFF),
            now.audio,
        );
        Some(with_source(block, now.haptics))
    }

    /// Hands `block` to `deliver`; on a refusal it is built again in a
    /// second.
    fn hand_over(
        &mut self,
        block: &[u8; EFFECTS],
        deliver: impl FnOnce(&[u8; EFFECTS]) -> bool,
    ) -> bool {
        if deliver(block) {
            self.sent = self.pending.take().or(self.sent);
            self.retry = None;
            true
        } else {
            record::refused(self.pad);
            self.pending = None;
            self.retry = Some(Instant::now() + Duration::from_secs(1));
            false
        }
    }
}

/// The title's motor levels (heavy in the high 16 bits, light in the low),
/// as the last report was built for them; 0 with the launcher's DualSense
/// Haptics off. The haptics play them while they drive the actuators
/// (`haptics::rumble`).
static MOTORS: AtomicU32 = AtomicU32::new(0);

/// The title's motor levels (heavy, light; 0..65535) for the haptics to play:
/// none while no DualSense gets the PS5 build's reports.
pub(super) fn motors() -> (u16, u16) {
    if !active() {
        return (0, 0);
    }
    let levels = MOTORS.load(Ordering::Relaxed);
    ((levels >> 16) as u16, levels as u16)
}

/// An open DualSense with a [`Link`] for the module's own writes: its
/// number ([`PadId`]), that link, and whether it is on Bluetooth.
struct Pad {
    id: u64,
    link: Arc<dyn Link>,
    bluetooth: bool,
}

static PADS: Mutex<Vec<Pad>> = Mutex::new(Vec::new());
/// The number the next [`opened`] gives.
static NEXT_PAD: AtomicU64 = AtomicU64::new(1);

/// A transport opened a DualSense: `link` for the module's own writes
/// (`None` when it has none), and whether it is on Bluetooth. From now on
/// the hooks act; the haptics player starts with the first. The number
/// returned goes to [`closed`] when the pad goes.
pub(super) fn opened(link: Option<Arc<dyn Link>>, bluetooth: bool) -> PadId {
    let id = NEXT_PAD.fetch_add(1, Ordering::Relaxed);
    record::opened(id, bluetooth);
    if let Some(link) = link {
        lock(&PADS).push(Pad {
            id,
            link,
            bluetooth,
        });
    }
    if enabled() && OPEN.fetch_add(1, Ordering::AcqRel) == 0 {
        tracing::info!(bluetooth, "DualSense: connected; the PS5 build's triggers, light bar, rumble and haptics");
        // The pad's USB audio carries the haptics and the speaker: started
        // for either.
        if settings::get().haptics || speaker::installed() {
            haptics::start();
        }
    }
    PadId(id)
}

/// A transport closed the DualSense [`opened`] numbered `pad`.
pub(super) fn closed(pad: PadId) {
    record::closed(pad.0);
    lock(&PADS).retain(|open| open.id != pad.0);
    let was = OPEN.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1));
    if was == Ok(1) {
        MOTORS.store(0, Ordering::Relaxed);
        tracing::info!("DualSense: disconnected; the title's Xbox behaviour until one connects again");
    }
}

/// Releases the triggers and stops the motors of every open DualSense,
/// written through each pad's [`Link`] (the transport's own writes may not
/// run again): on the way out of the process, from any thread. Once.
pub fn release() {
    if RELEASING.swap(true, Ordering::AcqRel) || OPEN.load(Ordering::Acquire) == 0 {
        return;
    }
    if lock(&PADS).is_empty() {
        return;
    }
    // A report the transport is writing now goes before ours.
    std::thread::sleep(Duration::from_millis(20));
    // The speaker's output path back to the pad's own, if it played.
    let block = effects(0, 0, trigger::OFF, trigger::OFF, LIGHTBAR_SYSTEM, speaker::audio(speaker::Audio::Untouched, true));
    for pad in lock(&PADS).iter() {
        if let Some(mut writer) = pad.link.open() {
            writer.write(&report(&block, pad.bluetooth));
        }
    }
}

/// The output report around `block`: USB 0x02 (48 bytes), or Bluetooth
/// 0x31 (78 bytes, with its CRC), as SDL frames them; also for a transport
/// that writes the pad's reports itself ([`link`]).
pub(super) fn report(block: &[u8; EFFECTS], bluetooth: bool) -> Vec<u8> {
    if !bluetooth {
        let mut r = vec![0x02];
        r.extend_from_slice(block);
        return r;
    }
    let mut r = vec![0u8; 78];
    r[0] = 0x31;
    r[2] = 0x10;
    r[3..3 + EFFECTS].copy_from_slice(block);
    let crc = crc32(&[&[0xa2], &r[..74]]);
    r[74..].copy_from_slice(&crc.to_le_bytes());
    r
}

/// CRC-32 (IEEE) over `parts` in order.
fn crc32(parts: &[&[u8]]) -> u32 {
    let mut crc = !0u32;
    for &byte in parts.iter().flat_map(|p| p.iter()) {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

/// Closing the console window ends the process without the title's exit:
/// the pad is released there too.
fn install_console_handler() {
    use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
    unsafe extern "system" fn on_ctrl(kind: u32) -> i32 {
        // Ctrl+C, Ctrl+Break, the window closed.
        if kind <= 2 {
            release();
        }
        0
    }
    // SAFETY: a handler for the life of the process.
    unsafe { SetConsoleCtrlHandler(Some(on_ctrl), 1) };
}

/// `LARP_DS_LOG`: what went to the pad, summed up per trace line.
mod stats {
    use std::sync::atomic::{AtomicU32, Ordering};

    static REPORTS: AtomicU32 = AtomicU32::new(0);
    static MOTORS: AtomicU32 = AtomicU32::new(0);

    pub(super) fn sent(heavy: u8, light: u8) {
        REPORTS.fetch_add(1, Ordering::Relaxed);
        let _ = MOTORS.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |m| {
            Some((m >> 8).max(u32::from(heavy)) << 8 | (m & 0xff).max(u32::from(light)))
        });
    }

    /// Reports sent and the highest motor bytes (heavy, light) since the
    /// last call.
    pub(super) fn take() -> (u32, u8, u8) {
        let m = MOTORS.swap(0, Ordering::Relaxed);
        (REPORTS.swap(0, Ordering::Relaxed), (m >> 8) as u8, m as u8)
    }
}

#[cfg(test)]
mod tests {
    use super::trigger::{Trigger, decode, encode};
    use super::*;

    #[test]
    fn motor_bytes_are_the_ps5s() {
        assert_eq!(motor_byte(0), 0);
        assert_eq!(motor_byte(0x8000), 127);
        assert_eq!(motor_byte(u16::MAX), 255);
        assert_eq!(motor_byte(256), 0);
        assert_eq!(motor_byte(257), 1);
        assert_eq!(motor_byte(514), 2);
    }

    #[test]
    fn effects_layout() {
        let weapon = [0x25, 0x44, 0, 7, 0, 0, 0, 0, 0, 0, 0];
        let e = effects(200, 100, [0; 11], weapon, [1, 2, 3], speaker::Audio::Untouched);
        assert_eq!(e[0], 0x01 | 0x04);
        assert_eq!(e[1], 0x40 | 0x04);
        assert_eq!((e[2], e[3]), (100, 200));
        assert_eq!(e[10..21], weapon);
        assert_eq!(e[21..32], [0; 11]);
        assert_eq!(e[36], 0);
        assert_eq!(e[38], 0);
        assert_eq!(e[44..47], [1, 2, 3]);
        let quiet = effects(0, 0, [0; 11], [0; 11], LIGHTBAR_OFF, speaker::Audio::Untouched);
        assert_eq!(quiet[..2], [0x01, 0x40 | 0x04]);
        assert!(quiet[2..].iter().all(|&b| b == 0));
    }

    #[test]
    fn rumble_drives_the_actuators_only_with_the_haptics_off() {
        let e = effects(200, 100, [0; 11], [0; 11], [1, 2, 3], speaker::Audio::Untouched);
        assert_eq!(with_source(e, true), e);
        let rumble = with_source(e, false);
        assert_eq!(rumble[0], 0x01 | 0x02);
        assert_eq!(rumble[1..], e[1..]);
    }

    #[test]
    fn the_speaker_plays_with_the_haptics_off() {
        // The launcher's DualSense Haptics off: the rumble drives the
        // actuators (0x02), and the speaker's audio fields stay as they are.
        let e = effects(200, 100, [0; 11], [0; 11], [1, 2, 3], speaker::Audio::Speaker);
        let rumble = with_source(e, false);
        assert_eq!(rumble[0], e[0] | 0x02);
        assert_eq!(rumble[1..], e[1..]);
        assert_eq!(rumble[0] & 0x80, 0x80);
        assert_eq!(rumble[7] & 0x30, 0x30);
    }

    #[test]
    fn a_released_trigger_is_sent_off_once() {
        let weapon = [0x25, 0x44, 0, 7, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(resolve([0; 11], weapon), weapon);
        assert_eq!(resolve(weapon, [0; 11]), trigger::OFF);
        assert_eq!(resolve([0; 11], [0; 11]), [0; 11]);
        assert_eq!(resolve(trigger::OFF, [0; 11]), [0; 11]);
    }

    #[test]
    fn output_sends_changes_only() {
        let mut out = Output::new(PadId(0));
        let mut first = None;
        assert_eq!(
            out.send((0, 0), |b| {
                first = Some(*b);
                true
            }),
            Some(true)
        );
        // Every report sets the light bar (`effects`): 0x40 | 0x04. No
        // haptics audio plays here, so the rumble drives the actuators: 0x02.
        assert_eq!(
            first.expect("the first report")[..4],
            [0x01 | 0x02, 0x40 | 0x04, 0, 0]
        );
        assert_eq!(out.send((0, 0), |_| true), None);
        // 0x8000 is byte 127; 0x8001 is the same byte: no new report.
        assert_eq!(out.send((0x8000, 0), |_| true), Some(true));
        assert_eq!(out.send((0x8001, 0), |_| true), None);
        // Refused: not again within the second.
        assert_eq!(out.send((0, 0), |_| false), Some(false));
        assert_eq!(out.send((0, 0), |_| true), None);
    }

    #[test]
    fn reports_frame_as_sdl() {
        let block = effects(0, 0, trigger::OFF, trigger::OFF, LIGHTBAR_OFF, speaker::Audio::Untouched);
        let usb = report(&block, false);
        assert_eq!(usb.len(), 48);
        assert_eq!(usb[0], 0x02);
        assert_eq!(usb[1], 0x01 | 0x04 | 0x08);
        assert_eq!(usb[11], 0x05);
        assert_eq!(usb[22], 0x05);
        let bt = report(&block, true);
        assert_eq!(bt.len(), 78);
        assert_eq!(bt[..4], [0x31, 0x00, 0x10, 0x0d]);
        assert_eq!(u32::from_le_bytes(bt[74..].try_into().unwrap()), crc32(&[&[0xa2], &bt[..74]]));
        // The IEEE check value.
        assert_eq!(crc32(&[b"123456789"]), 0xcbf4_3926);
    }

    /// Every trigger effect the PS5 build set in the recording: (SCE mode, the
    /// pad object's 11 parameter bytes, +0x4a8 for L2 / +0x4e0 for R2).
    const PS5_EFFECTS: [(u32, &str); 26] = [
        (1, "0000000000000001000000"), (1, "0000000000000202010100"), (1, "0001000000000001000000"),
        (1, "0001000000000002010100"), (1, "0001000000020202010100"), (1, "0002000000000002010100"),
        (1, "0003000000000202010100"), (2, "0206020000000000000000"), (2, "0206020000000001000000"),
        (2, "0206020101010101010100"), (3, "0004030101010101010100"), (3, "00040a0101010101010100"),
        (3, "00040d0101010101010100"), (3, "00040f0101010101010100"), (4, "0000000000000001000000"),
        (4, "0000000000000002010100"), (4, "0000000000000202010100"), (4, "0000000000000203020200"),
        (4, "0000000000020202010100"), (4, "0000000000020302010100"), (4, "0000000000020303020200"),
        (4, "0000000002030302010100"), (4, "0000000203050503020200"), (4, "0101010101010101010100"),
        (4, "0101010101010101020100"), (4, "0101010101010102020100"),
    ];

    fn bytes(hex: &str) -> [u8; 16] {
        let mut v = [0u8; 16];
        for (i, b) in v.iter_mut().enumerate().take(hex.len() / 2) {
            *b = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap();
        }
        v
    }

    /// The title's effect kind for an SCE mode (the PS5 handler `0x1685c30`).
    fn kind(mode: u32) -> i32 {
        match mode {
            1 => 3,
            2 => 4,
            3 => 5,
            4 => 7,
            5 => 8,
            6 => 9,
            _ => unreachable!(),
        }
    }

    #[test]
    fn every_ps5_trigger_effect_decodes_to_its_own_parameters_and_encodes() {
        for (mode, hex) in PS5_EFFECTS {
            let v = bytes(hex);
            let effect = decode(kind(mode), &v).unwrap_or_else(|| panic!("mode {mode} {hex}: no effect"));
            let expected = match mode {
                1 => Trigger::Feedback { position: v[0], strength: v[1] },
                2 => Trigger::Weapon { start: v[0], end: v[1], strength: v[2] },
                3 => Trigger::Vibration { position: v[0], amplitude: v[1], frequency: v[2] },
                4 => Trigger::MultiFeedback(v[..10].try_into().unwrap()),
                _ => unreachable!(),
            };
            assert_eq!(effect, expected, "mode {mode} {hex}");
            // The PS5's pad library took every one of them: so must the encoder.
            assert!(encode(effect).is_some(), "mode {mode} {hex}: refused");
        }
    }

    #[test]
    fn the_ps5s_vehicle_and_weapon_effects_as_bytes() {
        let enc = |mode, hex| encode(decode(kind(mode), &bytes(hex)).unwrap()).unwrap();
        // R2 throttle notch: one bump in zone 7 at strength 1.
        assert_eq!(enc(4, "0000000000000001000000"), [0x21, 0x80, 0x00, 0, 0, 0, 0, 0, 0, 0, 0]);
        // L2 brake: zones 6-9 at 2, 3, 2, 2 (levels - 1 in 3 bits each).
        let b = enc(4, "0000000000000203020200");
        assert_eq!(b[..3], [0x21, 0xc0, 0x03]);
        let packed = u32::from_le_bytes(b[3..7].try_into().unwrap());
        assert_eq!(packed, (1 << 18) | (2 << 21) | (1 << 24) | (1 << 27));
        // On-foot aim (L2): zones 0-9 at 1, zone 8 at 2.
        let a = enc(4, "0101010101010101020100");
        assert_eq!(u16::from_le_bytes([a[1], a[2]]), 0x3ff);
        assert_eq!(u32::from_le_bytes(a[3..7].try_into().unwrap()), 1 << 24);
        // Pistol (R2): weapon from 2 to 6 at strength 2.
        assert_eq!(enc(2, "0206020000000000000000"), [0x25, 0x44, 0x00, 0x01, 0, 0, 0, 0, 0, 0, 0]);
        // Full auto (R2): vibration from zone 0, amplitude 4, at 13 Hz.
        let f = enc(3, "00040d0101010101010100");
        assert_eq!(f[..3], [0x26, 0xff, 0x03]);
        assert_eq!(u32::from_le_bytes(f[3..7].try_into().unwrap()), (0..10).map(|z| 3u32 << (3 * z)).sum::<u32>());
        assert_eq!(f[9], 13);
        // Feedback at strength 0 is the release.
        assert_eq!(enc(1, "0000000000000001000000"), trigger::OFF);
    }

    #[test]
    fn motor_levels_as_the_ps5_sends_them() {
        // The PS5's: (min(v, 1) * 65535 as u16) * 0xff01 >> 24, both motors
        // the same (its pad shakes). The recording's levels: 0.199 in vehicles,
        // 0.277, 0.379, 0.633 in crashes.
        let ps5 = |v: f32| ((((v.min(1.0) * 65535.0) as u32 & 0xffff) * 0xff01) >> 24) as u8;
        for v in [0.199f32, 0.277, 0.379, 0.633, 1.0, 0.0] {
            assert_eq!(motor_byte((v.min(1.0) * 65535.0) as u16), ps5(v), "{v}");
        }
        // What the 2.5 log shows the title asking in vehicles (bytes 50, 50).
        assert_eq!(ps5(0.199), 50);
    }
}
