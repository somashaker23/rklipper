//! `rklipper-app` — D-Bus service and (optional) GTK4 popup for rklipper.

pub mod dbus_service;

#[cfg(feature = "gui")]
pub mod popup;

#[cfg(feature = "x11")]
pub mod x11_native;
