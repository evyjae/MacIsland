# MacIsland

A lightweight, native Dynamic Island for macOS built in Rust using AppKit and Core Animation. Designed to stay ultra-small (~500 KB) and run smoothly even on older Intel Macs (macOS 10.15 Catalina and later).

## Features

- **Compact & Expanded Pill Modes:** Floating black Apple-style pill that stays visible across all apps and Spaces.
- **Hover-to-Expand & Click Toggle:** Smoothly expands on hover with a short grace delay before collapsing.
- **Live Clock & Date:** Compact clock in the collapsed pill; full time, date, and battery status in the expanded view.
- **Spotify & Apple Music Integration:** Displays current track, artist, live progress bar, animated 4-bar equalizer, Spotify album artwork, and Previous / Play-Pause / Next controls.
- **System HUD:** Live battery percentage/charging indicator and an automatic Volume/Mute HUD inside the collapsed pill.
- **Menu Bar Controls:** Quick access to Toggle Expand, Show/Hide Island, and Quit (`⌘Q`) without taking up Dock space.

## Requirements

- macOS 10.15 (Catalina) or newer
- Rust toolchain (`cargo`, `rustc`) if building from source

## Install from Release

1. Download `MacIsland-1.0.dmg` from the [Releases](../../releases) page.
2. Open the `.dmg` and drag **MacIsland** into your **Applications** folder.
3. Launch **MacIsland** from Applications or Spotlight.
4. When prompted, allow **Automation** access for Spotify / Music so playback controls and progress sync work.

## Build from Source

```zsh
git clone [https://github.com/](https://github.com/)<your-username>/macisland.git
cd macisland
cargo run --release
