//! Prints the app version for a release tag (`v4.7` -> `4.7.0`, `x4.7` -> `4.7.0-x`) and its
//! channel, for the release script. Exits 1 for anything that is not a release tag.

use keybard_overlay_core::version::{Channel, channel_of, semver_for_tag};

fn main() {
    let tag = std::env::args().nth(1).unwrap_or_default();
    match (semver_for_tag(&tag), channel_of(&tag)) {
        (Ok(version), Some(channel)) => {
            let channel = match channel {
                Channel::Stable => "stable",
                Channel::Unstable => "unstable",
            };
            println!("{version} {channel}");
        }
        _ => {
            eprintln!("{tag:?} is not a release tag (v or x plus up to three dotted numbers)");
            std::process::exit(1);
        }
    }
}
