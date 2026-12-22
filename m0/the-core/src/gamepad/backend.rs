//! The gamepad as an input backend, so that what it does takes the same road
//! as a mouse and a keyboard: [`crate::input`] decides about the lock screen,
//! system dialogs, grabs, shortcuts and idle time.

use std::path::PathBuf;
use std::sync::Arc;

use smithay::backend::input::{
    Axis, AxisRelativeDirection, AxisSource, ButtonState, Device, DeviceCapability, Event,
    InputBackend, KeyState, KeyboardKeyEvent, Keycode, PointerAxisEvent, PointerButtonEvent,
    PointerMotionEvent, UnusedEvent,
};

/// The start of every gamepad's device id. libinput's are kernel names.
pub const ID_PREFIX: &str = "gamepad:";

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PadDevice(pub Arc<str>);

impl Device for PadDevice {
    fn id(&self) -> String {
        self.0.to_string()
    }
    fn name(&self) -> String {
        "Game controller".into()
    }
    fn has_capability(&self, capability: DeviceCapability) -> bool {
        matches!(
            capability,
            DeviceCapability::Keyboard | DeviceCapability::Pointer
        )
    }
    fn usb_id(&self) -> Option<(u32, u32)> {
        None
    }
    fn syspath(&self) -> Option<PathBuf> {
        None
    }
}

/// One event, with `what` the part that differs.
#[derive(Debug, Clone)]
pub struct PadEvent<T> {
    pub device: PadDevice,
    pub usec: u64,
    pub what: T,
}

#[derive(Debug, Clone, Copy)]
pub struct Key {
    /// An evdev code.
    pub code: u32,
    pub pressed: bool,
}
#[derive(Debug, Clone, Copy)]
pub struct Button {
    pub code: u32,
    pub pressed: bool,
}
#[derive(Debug, Clone, Copy)]
pub struct Motion(pub f64, pub f64);
#[derive(Debug, Clone, Copy)]
pub struct Scroll {
    pub x: f64,
    pub y: f64,
    pub finger: bool,
    /// The scroll is over. Both amounts are zero.
    pub end: bool,
}

#[derive(Debug)]
pub struct PadBackend;

impl<T> Event<PadBackend> for PadEvent<T> {
    fn time(&self) -> u64 {
        self.usec
    }
    fn device(&self) -> PadDevice {
        self.device.clone()
    }
}

impl KeyboardKeyEvent<PadBackend> for PadEvent<Key> {
    fn key_code(&self) -> Keycode {
        // xkb counts from 8.
        (self.what.code + 8).into()
    }
    fn state(&self) -> KeyState {
        if self.what.pressed {
            KeyState::Pressed
        } else {
            KeyState::Released
        }
    }
    fn count(&self) -> u32 {
        1
    }
}

impl PointerButtonEvent<PadBackend> for PadEvent<Button> {
    fn button_code(&self) -> u32 {
        self.what.code
    }
    fn state(&self) -> ButtonState {
        if self.what.pressed {
            ButtonState::Pressed
        } else {
            ButtonState::Released
        }
    }
}

impl PointerMotionEvent<PadBackend> for PadEvent<Motion> {
    fn delta_x(&self) -> f64 {
        self.what.0
    }
    fn delta_y(&self) -> f64 {
        self.what.1
    }
    fn delta_x_unaccel(&self) -> f64 {
        self.what.0
    }
    fn delta_y_unaccel(&self) -> f64 {
        self.what.1
    }
}

impl PointerAxisEvent<PadBackend> for PadEvent<Scroll> {
    fn amount(&self, axis: Axis) -> Option<f64> {
        let v = match axis {
            Axis::Horizontal => self.what.x,
            Axis::Vertical => self.what.y,
        };
        (self.what.end || v != 0.0).then_some(v)
    }
    fn amount_v120(&self, _axis: Axis) -> Option<f64> {
        None
    }
    fn source(&self) -> AxisSource {
        if self.what.finger {
            AxisSource::Finger
        } else {
            AxisSource::Continuous
        }
    }
    fn relative_direction(&self, _axis: Axis) -> AxisRelativeDirection {
        AxisRelativeDirection::Identical
    }
}

impl InputBackend for PadBackend {
    type Device = PadDevice;
    type KeyboardKeyEvent = PadEvent<Key>;
    type PointerAxisEvent = PadEvent<Scroll>;
    type PointerButtonEvent = PadEvent<Button>;
    type PointerMotionEvent = PadEvent<Motion>;
    type PointerMotionAbsoluteEvent = UnusedEvent;
    type GestureSwipeBeginEvent = UnusedEvent;
    type GestureSwipeUpdateEvent = UnusedEvent;
    type GestureSwipeEndEvent = UnusedEvent;
    type GesturePinchBeginEvent = UnusedEvent;
    type GesturePinchUpdateEvent = UnusedEvent;
    type GesturePinchEndEvent = UnusedEvent;
    type GestureHoldBeginEvent = UnusedEvent;
    type GestureHoldEndEvent = UnusedEvent;
    type TouchDownEvent = UnusedEvent;
    type TouchUpEvent = UnusedEvent;
    type TouchMotionEvent = UnusedEvent;
    type TouchCancelEvent = UnusedEvent;
    type TouchFrameEvent = UnusedEvent;
    type TabletToolAxisEvent = UnusedEvent;
    type TabletToolProximityEvent = UnusedEvent;
    type TabletToolTipEvent = UnusedEvent;
    type TabletToolButtonEvent = UnusedEvent;
    type SwitchToggleEvent = UnusedEvent;
    type SpecialEvent = ();
}
