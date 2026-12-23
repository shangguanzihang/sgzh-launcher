//! Where a transport plugs in: what carries a DualSense's reports to it.
//! SDL carries them on the SDL route (`super::super::sdl`); nothing else in
//! this module knows which transport it is, so another one, such as the
//! HID reader (`super::super::playstation`), can carry them the same way:
//!
//! - when a DualSense connects, [`super::opened`] with its [`Link`] and
//!   whether it is on Bluetooth; when it goes, [`super::closed`] with the
//!   [`PadId`] that returned;
//! - while it is open, an [`super::Output`] for it, and on each pass
//!   [`super::Output::send`] with the pad's motor levels and the transport's
//!   send, which gets each effects block (the 47 bytes that USB and
//!   Bluetooth output reports share) to frame its own way
//!   ([`super::report`] frames one as SDL does);
//! - the module's own writes go through [`Link::open`]: the release on the
//!   way out of the process ([`super::release`]) and the haptics over
//!   Bluetooth (report 0x32, `super::haptics::bluetooth`). On SDL each
//!   writer is a handle of its own; a transport that writes the pad's
//!   reports itself can hand out writers on its own handle instead, so that
//!   one writer sends them all.
//!
//! The title hooks ([`super::install`]) and the haptics on the pad's USB
//! audio need no transport.

/// What carries one DualSense's reports.
pub(crate) trait Link: Send + Sync {
    /// A writer for one of the module's own threads; `None` when the pad
    /// would not open.
    fn open(&self) -> Option<Box<dyn Writer>>;
}

/// Writes whole output reports (report id first) to one pad, from one
/// thread at a time; whatever it holds is closed when it is dropped.
pub(crate) trait Writer: Send {
    /// Writes `report`; `false` when the write failed.
    fn write(&mut self, report: &[u8]) -> bool;
}

/// An open DualSense, as [`super::opened`] numbered it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct PadId(pub(super) u64);
