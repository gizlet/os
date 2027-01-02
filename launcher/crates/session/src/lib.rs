//! What runs on the screen: starting and ending apps, handing the screen over, the overlays above them,
//! and what a running app may ask root for.

gizlet_base::same_target!();

pub mod broker;
pub mod confirm;
pub mod handoff;
pub mod hold_select;
#[cfg(unix)]
pub mod host_broker;
pub mod launch;
pub mod splash;
pub mod supervise;
#[cfg(unix)]
pub mod system_ui;
pub mod uinput_broker;
