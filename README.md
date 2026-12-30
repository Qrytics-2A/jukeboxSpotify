# Jukebox

A Minecraft jukebox that sits on your desktop and opens by itself when Spotify does.

## Download

**Release status** — Version 1.0.14 is under Microsoft Defender review. Do not install that version. Windows builds now use native media APIs. Publication of the next installer is pending security review.

When available, download an installer from [GitHub Releases](https://github.com/Qrytics-2A/jukeboxSpotify/releases/latest).

| Platform | File | Installation |
|---|---|---|
| Windows x64 | Jukebox-Setup.exe | Open the installer and follow its prompts. |
| Mac with Apple silicon | Jukebox.dmg | Open the disk image and drag Jukebox into Applications. |

The installers are unsigned. If security software blocks a file, leave it blocked and report the version and detection name. Each new release includes SHA256SUMS.txt to check download integrity.

On a Mac, the first time it runs it asks whether Jukebox may control Spotify. Click **OK**: that's how it sees what's playing. It has no Dock icon; look for it in the menu bar, and for the jukebox on your screen whenever Spotify is open.

## What it is

There is no window, background or panel. It is a transparent, always-on-top overlay that contains only the jukebox block, so it looks like one was placed on your screen. Everything around the block is click-through.

- Open **Settings → Appearance** beside the jukebox to preview a preset or paste a six-digit hex color. Adjust tint, brightness, side shading and note size (25–250%). **Save** applies the finish on this device. **Back** discards edits. **Reset** followed by **Save** restores oak.
- Drag either menu by its title. Double-click the title to restore automatic placement.
- Left-click a pet for a random interaction. Three times out of four the cat purrs, the wolf wags or the parrot flaps. Otherwise the cat eats fish, the wolf eats steak or the parrot eats a cookie. Pet sounds follow the click sound settings.
- In **Appearance → Pets**, press **Test disc change** or **Test walk** to replay animations in the miniature without changing Spotify playback. With no pets selected the miniature shows all three. Use the arrows to preview a variant. Select Cat, Wolf, or Parrot in any combination and press **Save**. Swap the cat and wolf, pick the wolf collar color or move the parrot to the other side of the lid. Ground pets walk to new positions. The parrot dances during playback and flies during record changes. When there is room, the cat and wolf chase it around the box. Otherwise they watch from their seats. Reduced motion keeps all three still.
- **Click volume** controls only the jukebox sound effects. Enable **Click sounds** and press **Test** to hear the selected level.
- **Click** the block to play or pause. **Drag** it to move it. It remembers where you left it.
- **Hover** the box to see the song, drawn like the game's floating "Now playing" text. Hovering the buttons doesn't show it.
- Two wooden **buttons** on the right face are previous and next. Hover to reveal the **volume slider** on the left face. If Windows has no local Spotify audio session, the dimmed knob marks the midpoint. Drag it to choose a level for the next local playback. Closing Spotify clears that choice. You can also **scroll** on the box once a level is known. All three are drawn on the cube's faces so they follow its perspective.
- While a song plays the block thumps and notes rise off the lid, bigger when the volume is higher.
- When the song changes, the record pops out of the box, hovers and spins, slides away as the next one slides in from the right, and drops into the slot.
- It lives in the menu bar / system tray (quit, start at login, reset position, show without Spotify).
- On Windows, look under **Show hidden icons** near the clock. Left-click Jukebox to restore it or right-click for the menu. **Show jukebox even when Spotify is closed** persists across restarts. **Start at login** launches the tray app in the background.

## How it talks to Spotify
Spotify's own mini-player can't be modified, so this mirrors the real desktop app. No login, API keys or Premium.

| OS | Source | Notes |
|---|---|---|
| macOS | Spotify's AppleScript interface | Asks once for Automation permission. Reads track, art, position and volume; controls play, skip and volume. |
| Windows | Windows media session and Core Audio (Rust) | Track, play state and play/pause/skip. The slider and scroll wheel control Spotify’s local Windows audio session when available. |

The OS is detected at launch. `JUKEBOX_MOCK=1` fakes Spotify for working on the skin.

## Develop
```
npm install
npm run dev:mock   # fake Spotify
npm run dev        # real Spotify
npm run check
npm run icons      # regenerate the app and tray icons from the pixel art
npm run dist:mac   # or dist:win — builds the installer into release/
```
Needs Node 22+. If Electron's binary is missing after `npm install`, run `node node_modules/electron/install.js`.

### Rust version (Tauri)
A rewrite of the desktop side in Rust lives in `src-tauri/` on the `rust-tauri` branch. The Svelte UI, the pixel art and
the fonts are the same files; only the window, tray, Spotify access and settings are Rust. The installers above are
this Rust build.
```
npm install
npm run tauri:dev:mock   # fake Spotify
npm run tauri:dev        # real Spotify
npm run tauri:build      # .dmg and/or -setup.exe under src-tauri/target/release/bundle/
```
Needs Node 22+ and a Rust toolchain ([rustup](https://rustup.rs)). It saves its settings, position and log in the same
folder as the Electron build, so the two can be swapped without losing them.

The Tauri Windows provider uses the Windows media session and Core Audio APIs directly. The legacy Electron version uses a bundled script subject to local PowerShell policy. CI builds both platforms (`.github/workflows/tauri-mac.yml` and `tauri-win.yml`),
and tagged releases ship these Rust installers (see Releasing).

### Releasing
After security review, push a version tag matching package.json, such as `v1.0.15`. Keep Cargo.toml and both lockfiles in sync. The Release workflow tests both platforms before publishing either installer. Pushes to main and manual runs test the source. For a manual packaging check, select **Build installer artifacts after testing**. Only a version tag publishes a release.

[GitHub Releases](https://github.com/Qrytics-2A/jukeboxSpotify/releases) includes Jukebox-Setup.exe for Windows, Jukebox.dmg for macOS and SHA256SUMS.txt for verification. Use the installer for your platform, not the source archive.

## Layout
- `electron/main.mjs` — tray, transparent click-through window, show/hide with Spotify
- `electron/spotify/` — `mac.mjs`, `win.mjs` + `win-bridge.ps1`, `mock.mjs`
- `src-tauri/` — the Rust version: `src/lib.rs` (tray, window, prefs, drag), `src/spotify/` (`mac.rs`, `win.rs`, `mock.rs`), `src/bridge.ts` connects the UI to it
- `src/App.svelte` — the jukebox (all UI)
- `src/pixels.ts` — generated pixel art, no image files: the cube, the music discs (13 colour schemes × 10 designs, picked per song) and the controls
- `scripts/make-icons.mjs` — draws the app and tray icons from that same pixel art

Derived from the jukebox in [portfolioSite](https://github.com/Qrytics/portfolioSite).

## Companion artwork

The local sprite sheet uses the supplied Mojang Bedrock samples (11 adult cats, 9 tame wolves and 5 parrots). The Rust example reads the resource pack models, textures and animation channels and renders the frames offline. From src-tauri, run `cargo run --example companions -- PATH_TO_RESOURCE_PACK` to regenerate the sheet. The app does not need the pack at runtime. The renderer uses the 16-unit vertical block edge, the adult cat scale of 0.8, and the projected camera angle to size the companions. Near desktop boundaries, pets may share one side or use a smaller pose to stay visible.
