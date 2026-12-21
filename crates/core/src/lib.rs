//! Keybard Overlay's portable logic: a port of `companion/overlay-host/keybard_host`
//! in svalboard/keybard. Nothing here touches a window system; the app crate and
//! `keybard-overlay-platform` supply the OS pieces through the traits defined here.

pub mod app_rules;
pub mod hid;
pub mod site_rules;

// Device layer (port of keybard_host/device/).
pub mod board_layout;
pub mod geometry;
pub mod model;
pub mod protocol;
pub mod schedule;
pub mod worker;

// State, server and start-up rules.
pub mod build_info;
pub mod handoff;
pub mod server;
pub mod state;

// Which board is shown, and the OS-facing logic that needs no OS to test.
pub mod backdrop;
pub mod boards;
pub mod browser;
pub mod gnome;
pub mod host;
pub mod host_pointing;
pub mod keyboard_layout;
pub mod layout_math;
pub mod log;
pub mod menus;
pub mod modifiers;
pub mod ontop;
pub mod page_health;
pub mod version;
pub mod watchdog;
pub mod zip;
