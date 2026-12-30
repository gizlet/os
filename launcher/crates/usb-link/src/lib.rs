//! The USB port towards a computer or a console: the computer's network ([`usb_relay`]) and the handheld
//! as a gamepad ([`usb_gamepad`]).

gizlet_base::same_target!();

pub mod usb_gamepad;
#[cfg(unix)]
pub mod usb_relay;
