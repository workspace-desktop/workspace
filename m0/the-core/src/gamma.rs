//! Night light's colour on a DRM screen: each CRTC's gamma ramp.
//!
//! The Core prefers the atomic `GAMMA_LUT` CRTC property and falls back to
//! the legacy gamma ioctl on a driver without it. A value of `NEUTRAL_K`
//! clears `GAMMA_LUT` (blob 0, the driver's own linear ramp) or loads a
//! linear legacy ramp.
//!
//! Smithay 0.7 cannot add a property to the commits its `DrmCompositor`
//! makes. Wait for every flip on the GPU before changing its ramps.
//! A separate NONBLOCK commit could leave the next Smithay flip facing
//! EBUSY. Requesting a flip event would make Smithay count a colour change
//! as a frame. Wait for the commit here and limit the fade rate instead.
//!
//! Leave neutral screens alone unless setup found a nonzero LUT blob.
//! Remember an installed ramp across modesets until we clear it.
//!
//! Other gamma users: the Core is the DRM master while the session runs, so
//! no other process can set a ramp then. Workspace offers no
//! wlr-gamma-control, so tools like gammastep and wlsunset find nothing to
//! drive. If that protocol is added, the rule is: a client's ramp replaces
//! night light on its output while the client holds the control, and night
//! light comes back when the client lets go. Night light never blends with
//! another ramp.

use std::io;

/// How a CRTC takes a ramp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GammaCaps {
    /// The atomic `GAMMA_LUT` property (`prop` is its id) with `size` entries.
    Atomic { prop: u32, size: u32 },
    /// The legacy gamma ioctl with `size` entries.
    Legacy { size: u32 },
    /// No gamma on this CRTC (some virtual GPUs).
    None,
}

/// What a device must do for night light. The real one is
/// [`DrmGamma`]; the tests use a fake.
pub trait GammaDevice {
    /// Create a `GAMMA_LUT` blob from `drm_color_lut` entries.
    fn create_lut(&self, lut: &[[u16; 4]]) -> io::Result<u32>;
    /// Drop this process's reference to a blob. A CRTC that uses it keeps
    /// its own reference.
    fn destroy_blob(&self, id: u32) -> io::Result<()>;
    /// One blocking atomic commit setting each (crtc, prop) to a blob id
    /// (0 clears it). No modeset is allowed.
    fn commit_luts(&self, sets: &[(u32, u32, u32)]) -> io::Result<()>;
    /// The legacy gamma ioctl.
    fn set_legacy(&self, crtc: u32, r: &[u16], g: &[u16], b: &[u16]) -> io::Result<()>;
}

/// The ramp for `kelvin` as `drm_color_lut` entries (red, green, blue,
/// reserved).
pub fn color_lut(kelvin: u32, size: usize) -> Vec<[u16; 4]> {
    let [r, g, b] = crate::nightlight::ramp(kelvin, size);
    (0..size).map(|i| [r[i], g[i], b[i], 0]).collect()
}

/// Night light's state belongs to the surface, even if a new monitor
/// takes over the same CRTC.
#[derive(Debug)]
pub struct GammaSlot {
    pub caps: GammaCaps,
    /// This screen takes no warm ramp. It may still have one to clear.
    refused: bool,
    applied: Option<u32>,
    failures: u8,
    busy: u8,
    separate: bool,
    deferred: Option<u32>,
}

impl GammaSlot {
    pub fn new(caps: GammaCaps) -> Self {
        Self {
            caps,
            refused: false,
            applied: Some(crate::nightlight::NEUTRAL_K),
            failures: 0,
            busy: 0,
            separate: false,
            deferred: None,
        }
    }

    fn from_lut(caps: GammaCaps, blob: u64) -> Self {
        let mut slot = Self::new(caps);
        if blob != 0 {
            slot.applied = None;
        }
        slot
    }

    /// The screen may still show the warm ramp of an earlier session.
    fn from_ramp(size: u32, red: &[u16], blue: &[u16]) -> Self {
        let warm = blue.last() < red.last();
        Self::from_lut(GammaCaps::Legacy { size }, u64::from(warm))
    }

    pub fn invalidate(&mut self) {
        let neutral = self.applied == Some(crate::nightlight::NEUTRAL_K);
        *self = Self {
            refused: self.refused,
            ..Self::new(self.caps)
        };
        if !neutral {
            self.applied = None;
        }
    }

    pub fn needs_update(&self, want: u32) -> bool {
        self.caps != GammaCaps::None
            && (!self.refused || want >= crate::nightlight::NEUTRAL_K)
            && self.applied != Some(want)
            && self.deferred != Some(want)
    }

    fn record(&mut self, crtc: u32, want: u32, result: &io::Result<()>, outcome: &mut Outcome) {
        let Err(error) = result else {
            self.invalidate();
            self.applied = Some(want);
            outcome.committed = true;
            return;
        };
        match error.raw_os_error() {
            Some(libc::EACCES | libc::EPERM) => {
                outcome.lost_master = true;
                return;
            }
            Some(libc::EBUSY | libc::EINTR | libc::EAGAIN) => {
                self.busy += 1;
                if self.busy >= 5 {
                    // Stop waking a still desktop. A new temperature or modeset
                    // gets a fresh chance without marking the driver unsupported.
                    self.deferred = Some(want);
                    self.busy = 0;
                    return;
                }
            }
            Some(libc::ENOSYS | libc::EOPNOTSUPP) => self.failures = 3,
            _ => self.failures += 1,
        }
        if self.failures >= 3 {
            self.failures = 0;
            if want >= crate::nightlight::NEUTRAL_K {
                // Not even the normal colors. A modeset tries once more.
                self.deferred = Some(want);
            }
            if !std::mem::replace(&mut self.refused, true) {
                tracing::warn!(crtc, %error, "night light: this screen refuses gamma ramps");
                outcome.support_changed = true;
            }
        } else {
            outcome.retry = true;
        }
    }
}

#[derive(Default)]
pub struct Outcome {
    pub retry: bool,
    pub more: bool,
    pub committed: bool,
    pub lost_master: bool,
    pub support_changed: bool,
}

/// The bus reports null until a screen exists and false if all refuse gamma.
pub fn supported<'a>(screens: impl Iterator<Item = &'a GammaSlot>) -> Option<bool> {
    screens
        .map(|s| s.caps != GammaCaps::None && !s.refused)
        .reduce(|a, b| a || b)
}

/// A single event-loop turn owns every borrowed slot until the ioctl returns.
pub fn apply<'a>(
    dev: &dyn GammaDevice,
    active: bool,
    screens: impl Iterator<Item = (u32, &'a mut GammaSlot, bool)>,
    want: u32,
) -> Outcome {
    let mut out = Outcome::default();
    if !active {
        return out;
    }
    // Even an unchanged CRTC can block the device-wide lock on amdgpu.
    let mut ready = Vec::new();
    for (crtc, slot, pending) in screens {
        if pending {
            return out;
        }
        if slot.needs_update(want) {
            ready.push((crtc, slot));
        }
    }
    let mut sets = Vec::new();
    let mut slots = Vec::new();
    let mut blobs = Vec::new();
    let mut single = false;
    for (crtc, slot) in ready {
        // Submit one legacy ramp, one rejected batch member, or one atomic batch.
        if single
            || (!sets.is_empty()
                && (slot.separate || matches!(slot.caps, GammaCaps::Legacy { .. })))
        {
            out.more = true;
            continue;
        }
        slot.deferred = None;
        match slot.caps {
            GammaCaps::Atomic { prop, size } => {
                let blob = if want >= crate::nightlight::NEUTRAL_K {
                    0
                } else if let Some(&(_, id)) = blobs.iter().find(|(n, _)| *n == size) {
                    id
                } else {
                    match dev.create_lut(&color_lut(want, size as usize)) {
                        Ok(id) => {
                            blobs.push((size, id));
                            id
                        }
                        Err(e) => {
                            slot.record(crtc, want, &Err(e), &mut out);
                            if out.lost_master {
                                break;
                            }
                            continue;
                        }
                    }
                };
                single = slot.separate;
                sets.push((crtc, prop, blob));
                slots.push(slot);
            }
            GammaCaps::Legacy { size } => {
                single = true;
                let [r, g, b] = crate::nightlight::ramp(want, size as usize);
                slot.record(crtc, want, &dev.set_legacy(crtc, &r, &g, &b), &mut out);
                if out.lost_master {
                    break;
                }
            }
            GammaCaps::None => {}
        }
    }
    if !out.lost_master && !sets.is_empty() {
        let result = dev.commit_luts(&sets);
        // Isolate a bad CRTC only for a rejected batch. Never fan out a
        // busy commit or a loss of DRM master into more ioctls.
        let split = sets.len() > 1
            && matches!(
                result.as_ref().err().and_then(io::Error::raw_os_error),
                Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP)
            );
        for (set, slot) in sets.iter().zip(slots) {
            if split {
                slot.separate = true;
                out.more = true;
            } else {
                slot.record(set.0, want, &result, &mut out);
            }
        }
    }
    for (_, id) in blobs {
        let _ = dev.destroy_blob(id);
    }
    out
}

// --- the real device ----------------------------------------------------------------

use smithay::backend::drm::DrmDeviceFd;
use smithay::reexports::drm::control::{
    atomic::AtomicModeReq, crtc, property, AtomicCommitFlags, Device as _,
};
use std::num::NonZeroU32;

/// How `crtc` on `fd` takes a ramp. `atomic` is the device's mode.
pub fn probe(fd: &DrmDeviceFd, crtc: crtc::Handle, atomic: bool) -> GammaSlot {
    if atomic {
        if let Ok(props) = fd.get_properties(crtc) {
            let mut lut = None;
            let mut size = None;
            for (handle, value) in props.iter() {
                let Ok(info) = fd.get_property(*handle) else {
                    continue;
                };
                match info.name().to_bytes() {
                    b"GAMMA_LUT" => lut = Some((u32::from(*handle), *value)),
                    b"GAMMA_LUT_SIZE" => size = u32::try_from(*value).ok(),
                    _ => {}
                }
            }
            if let (Some((prop, blob)), Some(size)) = (lut, size) {
                if size >= 2 {
                    return GammaSlot::from_lut(GammaCaps::Atomic { prop, size }, blob);
                }
            }
        }
    }
    let size = fd.get_crtc(crtc).map_or(0, |info| info.gamma_length());
    if size < 2 {
        return GammaSlot::new(GammaCaps::None);
    }
    let [mut r, mut g, mut b] = [(); 3].map(|()| vec![0; size as usize]);
    // Without an answer the ramp counts as neutral.
    let _ = fd.get_gamma(crtc, &mut r, &mut g, &mut b);
    GammaSlot::from_ramp(size, &r, &b)
}

/// [`GammaDevice`] over a DRM device file.
pub struct DrmGamma<'a>(pub &'a DrmDeviceFd);

impl GammaDevice for DrmGamma<'_> {
    fn create_lut(&self, lut: &[[u16; 4]]) -> io::Result<u32> {
        let mut bytes: Vec<u8> = lut
            .iter()
            .flat_map(|e| e.iter().flat_map(|v| v.to_ne_bytes()))
            .collect();
        use std::os::fd::AsFd;
        let blob = drm_ffi::mode::create_property_blob(self.0.as_fd(), &mut bytes)?;
        Ok(blob.blob_id)
    }

    fn destroy_blob(&self, id: u32) -> io::Result<()> {
        self.0.destroy_property_blob(u64::from(id))
    }

    fn commit_luts(&self, sets: &[(u32, u32, u32)]) -> io::Result<()> {
        let mut req = AtomicModeReq::new();
        for &(c, prop, blob) in sets {
            let (Some(c), Some(p)) = (NonZeroU32::new(c), NonZeroU32::new(prop)) else {
                continue;
            };
            req.add_raw_property(c, property::Handle::from(p), u64::from(blob));
        }
        self.0.atomic_commit(AtomicCommitFlags::empty(), req)
    }

    fn set_legacy(&self, c: u32, r: &[u16], g: &[u16], b: &[u16]) -> io::Result<()> {
        let crtc = NonZeroU32::new(c)
            .map(crtc::Handle::from)
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        self.0.set_gamma(crtc, r, g, b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default)]
    struct Fake {
        next_blob: RefCell<u32>,
        blobs: RefCell<Vec<(u32, usize, [u16; 4])>>,
        destroyed: RefCell<Vec<u32>>,
        commits: RefCell<Vec<Vec<(u32, u32, u32)>>>,
        legacy: RefCell<Vec<(u32, usize, u16)>>,
        legacy_error: Option<i32>,
        errors: RefCell<std::collections::VecDeque<i32>>,
    }

    impl GammaDevice for Fake {
        fn create_lut(&self, lut: &[[u16; 4]]) -> io::Result<u32> {
            let mut n = self.next_blob.borrow_mut();
            *n += 1;
            self.blobs
                .borrow_mut()
                .push((*n, lut.len(), *lut.last().unwrap()));
            Ok(*n)
        }
        fn destroy_blob(&self, id: u32) -> io::Result<()> {
            self.destroyed.borrow_mut().push(id);
            Ok(())
        }
        fn commit_luts(&self, sets: &[(u32, u32, u32)]) -> io::Result<()> {
            self.commits.borrow_mut().push(sets.to_vec());
            if let Some(e) = self.errors.borrow_mut().pop_front() {
                return Err(io::Error::from_raw_os_error(e));
            }
            Ok(())
        }
        fn set_legacy(&self, crtc: u32, r: &[u16], _g: &[u16], b: &[u16]) -> io::Result<()> {
            self.legacy
                .borrow_mut()
                .push((crtc, r.len(), *b.last().unwrap()));
            if let Some(e) = self.legacy_error {
                return Err(io::Error::from_raw_os_error(e));
            }
            Ok(())
        }
    }

    const A: GammaCaps = GammaCaps::Atomic {
        prop: 50,
        size: 4096,
    };

    fn send(dev: &Fake, slots: &mut [GammaSlot], k: u32) -> Outcome {
        apply(
            dev,
            true,
            slots
                .iter_mut()
                .enumerate()
                .map(|(i, slot)| (i as u32 + 1, slot, false)),
            k,
        )
    }

    #[test]
    fn atomic_screens_share_one_commit_and_blob() {
        let dev = Fake::default();
        let mut slots = [
            A,
            A,
            GammaCaps::Atomic {
                prop: 51,
                size: 256,
            },
        ]
        .map(GammaSlot::new);
        send(&dev, &mut slots, 4000);
        assert!(slots.iter().all(|s| s.applied == Some(4000)));
        let commits = dev.commits.borrow();
        assert_eq!(commits.len(), 1, "one vblank wait for every screen");
        assert_eq!(commits[0], vec![(1, 50, 1), (2, 50, 1), (3, 51, 2)]);
        let blobs = dev.blobs.borrow();
        assert_eq!(blobs.len(), 2, "one blob per LUT size");
        assert_eq!(blobs[0].1, 4096);
        // Red stays full, blue drops.
        assert_eq!(blobs[0].2[0], 65535);
        assert!(blobs[0].2[2] < 50000);
        assert_eq!(
            *dev.destroyed.borrow(),
            vec![1, 2],
            "the Core drops its blob references"
        );
    }

    #[test]
    fn stale_lut_is_cleared_once_even_when_off() {
        let dev = Fake::default();
        let mut slots = [GammaSlot::from_lut(A, 77)];
        for _ in 0..3 {
            slots[0].invalidate();
            send(&dev, &mut slots, crate::nightlight::NEUTRAL_K);
        }
        assert_eq!(dev.commits.borrow().len(), 1);
        assert!(dev.blobs.borrow().is_empty());
        assert_eq!(dev.commits.borrow()[0], vec![(1, 50, 0)]);
    }

    #[test]
    fn a_legacy_ramp_of_an_earlier_session_is_cleared() {
        use crate::nightlight::{ramp, NEUTRAL_K};
        for (left, sets) in [(4000, 1), (NEUTRAL_K, 0)] {
            let dev = Fake::default();
            let [r, _, b] = ramp(left, 256);
            let mut slots = [GammaSlot::from_ramp(256, &r, &b)];
            send(&dev, &mut slots, NEUTRAL_K);
            assert_eq!(dev.legacy.borrow().len(), sets);
        }
    }

    #[test]
    fn legacy_gets_a_full_ramp_and_none_is_skipped() {
        let dev = Fake::default();
        let mut slots = [GammaCaps::Legacy { size: 256 }, GammaCaps::None].map(GammaSlot::new);
        send(&dev, &mut slots, 3000);
        let legacy = dev.legacy.borrow();
        assert_eq!(legacy.len(), 1);
        assert_eq!(legacy[0].0, 1);
        assert_eq!(legacy[0].1, 256);
        assert!(legacy[0].2 < 40000);
        assert!(dev.commits.borrow().is_empty());
    }

    #[test]
    fn legacy_enosys_reports_unsupported_and_stops() {
        let dev = Fake {
            legacy_error: Some(libc::ENOSYS),
            ..Fake::default()
        };
        let mut slots = [GammaSlot::new(GammaCaps::Legacy { size: 256 })];
        assert_eq!(supported(std::iter::empty()), None);
        assert!(send(&dev, &mut slots, 4000).support_changed);
        assert_eq!(supported(slots.iter()), Some(false));
        send(&dev, &mut slots, 4200);
        assert_eq!(dev.legacy.borrow().len(), 1);
    }

    #[test]
    fn busy_waits_for_flip_then_uses_latest_temperature() {
        let dev = Fake::default();
        dev.errors.borrow_mut().push_back(libc::EBUSY);
        let mut slots = [A, A].map(GammaSlot::new);
        assert!(send(&dev, &mut slots, 4500).retry);
        assert_eq!(*dev.destroyed.borrow(), vec![1]);
        apply(&dev, true, slots.iter_mut().map(|s| (1, s, true)), 4300);
        assert_eq!(dev.commits.borrow().len(), 1);
        assert!(!send(&dev, &mut slots, 4000).retry);
        assert!(slots.iter().all(|s| s.applied == Some(4000)));
    }

    #[test]
    fn pause_and_loss_of_master_stop_all_commits_until_resume() {
        let dev = Fake::default();
        let mut slots = [A, A, GammaCaps::Legacy { size: 256 }].map(GammaSlot::new);
        apply(&dev, false, slots.iter_mut().map(|s| (1, s, false)), 4000);
        assert!(dev.blobs.borrow().is_empty() && dev.legacy.borrow().is_empty());
        dev.errors.borrow_mut().extend([libc::EINVAL, libc::EACCES]);
        assert!(send(&dev, &mut slots, 4000).more);
        assert!(send(&dev, &mut slots, 4000).lost_master);
        assert_eq!(dev.commits.borrow().len(), 2);
        slots.iter_mut().for_each(GammaSlot::invalidate);
        assert!(send(&dev, &mut slots, 4000).more);
        assert!(dev.legacy.borrow().is_empty());
        send(&dev, &mut slots, 4000);
        assert!(slots.iter().all(|s| s.applied == Some(4000)));
    }

    #[test]
    fn hotplug_mid_fade_and_modeset_reapply_the_current_step() {
        let dev = Fake::default();
        let mut slots = [A, A].map(GammaSlot::new);
        send(&dev, &mut slots, 5200);
        slots[0] = GammaSlot::new(A);
        send(&dev, &mut slots, 5200);
        assert_eq!(dev.commits.borrow()[1], [(1, 50, 2)]);
        send(&dev, &mut slots, 4000);
        send(&dev, &mut slots, 4000);
        slots[1].invalidate();
        send(&dev, &mut slots, 4000);
        assert_eq!(dev.commits.borrow()[3], [(2, 50, 4)]);
    }

    #[test]
    fn retries_stop_and_transient_errors_preserve_support() {
        for (errno, count) in [(libc::EBUSY, 5), (libc::EINVAL, 3), (libc::ENOSYS, 1)] {
            let dev = Fake::default();
            dev.errors.borrow_mut().extend([errno; 10]);
            let mut slots = [GammaSlot::new(A)];
            for i in 1..=count {
                let out = send(&dev, &mut slots, 4000);
                assert_eq!(out.retry, i < count);
                assert_eq!(out.support_changed, i == count && errno != libc::EBUSY);
            }
            send(&dev, &mut slots, 4000);
            assert_eq!(dev.commits.borrow().len(), count);
            assert_eq!(supported(slots.iter()), Some(errno == libc::EBUSY));
        }
    }

    #[test]
    fn one_refusal_does_not_disable_the_other_screen() {
        let dev = Fake::default();
        dev.errors.borrow_mut().extend([libc::EINVAL, libc::ENOSYS]);
        let mut slots = [A, A].map(GammaSlot::new);
        assert!(send(&dev, &mut slots, 4000).more);
        assert_eq!(dev.commits.borrow().len(), 1);
        assert!(send(&dev, &mut slots, 4000).support_changed);
        assert_eq!(dev.commits.borrow().len(), 2);
        assert!(send(&dev, &mut slots, 4000).committed);
        assert_eq!(dev.commits.borrow().len(), 3);
        assert!(slots[0].refused);
        assert_eq!(slots[1].applied, Some(4000));
        assert_eq!(supported(slots.iter()), Some(true));
        assert_eq!(*dev.destroyed.borrow(), vec![1, 2, 3]);
    }

    #[test]
    fn a_screen_that_refuses_a_new_ramp_still_clears_the_last_one() {
        use crate::nightlight::NEUTRAL_K;
        let dev = Fake::default();
        let mut slots = [GammaSlot::new(A)];
        assert!(send(&dev, &mut slots, 4000).committed);
        dev.errors.borrow_mut().extend([libc::ENOMEM; 3]);
        for _ in 0..3 {
            send(&dev, &mut slots, 4100);
        }
        assert_eq!(supported(slots.iter()), Some(false));
        assert!(!slots[0].needs_update(4200));
        assert!(send(&dev, &mut slots, NEUTRAL_K).committed);
        assert_eq!(dev.commits.borrow().last().unwrap(), &[(1, 50, 0)]);
        assert!(!slots[0].needs_update(NEUTRAL_K) && !slots[0].needs_update(4000));

        // If that fails as well it stops, until the next modeset.
        slots[0].applied = Some(4000);
        dev.errors.borrow_mut().extend([libc::EINVAL; 3]);
        for i in 1..=3 {
            assert_eq!(send(&dev, &mut slots, NEUTRAL_K).retry, i < 3);
        }
        assert!(!slots[0].needs_update(NEUTRAL_K));
        slots[0].invalidate();
        assert!(send(&dev, &mut slots, NEUTRAL_K).committed);
    }

    #[test]
    fn disabled_startup_hotplug_modeset_and_resume_leave_gamma_alone() {
        let dev = Fake::default();
        for _ in 0..2 {
            let mut slots = [
                GammaSlot::from_lut(A, 0),
                GammaSlot::new(GammaCaps::Legacy { size: 256 }),
            ];
            for _ in 0..3 {
                send(&dev, &mut slots, crate::nightlight::NEUTRAL_K);
                slots.iter_mut().for_each(GammaSlot::invalidate);
            }
        }
        assert!(dev.blobs.borrow().is_empty());
        assert!(dev.commits.borrow().is_empty());
        assert!(dev.legacy.borrow().is_empty());
    }

    #[test]
    fn another_crtc_blocks_the_whole_gpu_even_if_it_has_no_gamma() {
        let dev = Fake::default();
        let mut slots = [A, GammaCaps::None].map(GammaSlot::new);
        apply(
            &dev,
            true,
            slots
                .iter_mut()
                .enumerate()
                .map(|(i, s)| (i as u32 + 1, s, i == 1)),
            4000,
        );
        assert!(dev.blobs.borrow().is_empty());
        assert!(dev.commits.borrow().is_empty());
        assert!(send(&dev, &mut slots, 4000).committed);
        slots[0].invalidate();
        assert!(send(&dev, &mut slots, crate::nightlight::NEUTRAL_K).committed);
        assert_eq!(dev.commits.borrow()[1], [(1, 50, 0)]);
    }
}
