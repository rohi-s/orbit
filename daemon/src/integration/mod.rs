//! Outward integrations: things Orbit drives that are not the phone.
//!
//! Kept separate from `plugin/` on purpose. A plugin is a *peer-facing* feature with a
//! declared cost and a link requirement (§4.4); these are local or LAN services with
//! neither. Mixing them would mean either giving HyperHDR a fake `PluginCost` or weakening
//! the rule that every plugin must report one.

pub mod btaudio;
pub mod btscan;
pub mod calibration;
pub mod desktop_notify;
pub mod esp;
pub mod greeter;
pub mod http;
pub mod hyperhdr;
pub mod keylight;
pub mod phone_control;
pub mod stealth;
pub mod light;
pub mod wled;
