# Releases and updates

## Tags, versions and channels

One release tag names the firmware, Keybard and Keybard Overlay. Tags are `v` or `x` plus dotted numbers only.

| Tag | Kind | Channel | App version | Installers |
| --- | --- | --- | --- | --- |
| `v4.7` | Full release | Stable | `4.7.0` | NSIS and MSI |
| `x4.7` | Prerelease | Unstable | `4.7.0-x` | NSIS |
| `x4.7.1` | Prerelease | Unstable | `4.7.1-x` | NSIS |

The updater compares semantic versions. `-x` is a prerelease mark, so a prerelease sorts just below the full release with the same numbers and above every lower one:

```
4.6.0-x  <  4.6.0  <  4.6.1-x  <  4.6.1  <  4.7.0-x  <  4.7.0
 x4.6       v4.6      x4.6.1      v4.6.1     x4.7       v4.7
```

`crates/core/src/version.rs` is the one place that maps tags to versions (`cargo run -p keybard-overlay-core --example semver -- v4.7`). A tag with more than three numbers has no version and can't be released.

MSI versions can't carry `-x`, which is why prereleases ship the NSIS installer only. The updater uses the NSIS installer on every channel.

## Build a release

```sh
python scripts/release.py --tag v4.7 --keybard <keybard checkout> --out <folder>
```

It stages the web build, builds and signs the program and installers, and writes into the folder:

| File | What it is |
| --- | --- |
| `Keybard Overlay_4.7.0_x64-setup.exe` | The NSIS installer; also what the updater downloads |
| `Keybard Overlay_4.7.0_x64-setup.exe.sig` | Its update signature |
| `Keybard Overlay_4.7.0_x64_en-US.msi` | The MSI (full releases only) |
| `stable.json` or `unstable.json` | The channel's update feed for this release |
| `SHA256SUMS.txt` | Checksums of the above |

Nothing is uploaded. Paranoid mode gets a Start menu entry of its own, "Keybard Overlay Paranoid", which starts the same program with `--paranoid`.

## Update feeds

Each channel has one static JSON file, in the format Tauri's updater reads:

| Channel | Feed | Written on |
| --- | --- | --- |
| Stable | `https://keybard.svalboard.com/overlay/stable.json` | each `v` tag |
| Unstable | `https://next.keybard.svalboard.com/overlay/unstable.json` | each `x` tag |

An Unstable install reads both feeds and takes the newer release, so a full release replaces its prerelease without the bleeding-edge site having to be deployed again. A Stable install reads the Stable feed only and never sees a prerelease.

The feed's `url` points at the installer among the GitHub release's files, so the download comes from GitHub. The updater refuses anything not signed with the updater key, whatever served it.

A user picks the channel in the tray menu under Updates; it starts as the channel of the release they installed. Nothing installs without a click: a check only adds a line to the menu. The first check is a minute after start, then daily.

**Paranoid mode has no updater** and makes no request. Development builds (no release tag) have none either.

## What the release workflow has to do

Not done here: this repository publishes nothing, and the workflows in `svalboard/keybard` are untouched. For this app to ship, `keybard-overlay-release.yml` would, on a Windows runner:

1. Build Keybard (`build:svalboard`, `build:paranoid`) as today.
2. Run `scripts/release.py --tag <tag>` with the updater key and the signing certificate from secrets.
3. Attach the installers, the `.sig` and `SHA256SUMS.txt` to the release (draft for `v`, prerelease for `x`), as today.
4. Publish the feed: `stable.json` into the stable site's `overlay/` folder with the `v` deploy, `unstable.json` into the bleeding-edge site's with the `x` deploy. For a `v` tag this must wait until a person publishes the draft release, or the feed would offer an installer nobody can download yet.

Keybard's own `HOST_RELEASE_TAG` and its download links would then point at the installer.

## Where the feeds live is a decision

The two sites above are used because they are the only hosts the app already trusts, and both are deployed by the same tags. The alternative is a fixed GitHub release whose files the workflow replaces (`.../releases/download/overlay-feed/stable.json`): no site deploy involved, but it needs a tag that isn't a release tag. The feed addresses are two constants in `src/update.rs`.
