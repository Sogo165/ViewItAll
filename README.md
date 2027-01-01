<p align="center">
  <img src="assets/viewitall.png" alt="ViewItAll logo" width="128">
</p>

# ViewItAll — Photos & Videos in One Fast Player

[![License: MIT](https://img.shields.io/badge/License-MIT-38BDF8.svg)](LICENSE)
[![Platform: Windows | macOS | Linux](https://img.shields.io/badge/Platform-Windows%20%7C%20macOS%20%7C%20Linux-0EA5E9.svg)](https://github.com/Sogo165/ViewItAll/releases)

An **open-source** photo viewer and video player for Windows (native Win32 + Direct3D 11 + `libmpv`), with a Photos-style library, lossless trimming, and a sleek dark UI with rounded glass chrome.

| System | Front-end | Package |
|---|---|---|
| Windows x64 | Native Win32 + Direct3D 11 (very light) | `.msi` / portable `.zip` |
| macOS 15+ Apple Silicon | egui + OpenGL | `.dmg` |
| Linux x64 | egui + OpenGL | `.deb` |

### Lightweight (Windows, native Win32 + D3D11)
- **`viewitall.exe` size:** ~3.5 MB (no Electron, no WebView, no OpenGL/CUDA overhead)
- **Instant startup:** the window opens in ~60 ms (`libmpv` is loaded lazily when a video is opened)
- **Idle RAM:** ~4.6 MB private working set
- **1080p 8 Mbps playback:** ~90 MB private working set, **~0.4% CPU** with zero-copy `d3d11va` direct flip (no stutter)

---

## Install on Windows
1. Open the **[Releases](https://github.com/Sogo165/ViewItAll/releases/latest)** page.
2. Download **`ViewItAll-<version>-x64.msi`** and double-click it.
3. The installer adds `viewitall.exe`, `libmpv-2.dll`, `ffmpeg.exe`/`ffprobe.exe` (for lossless trimming), and the built-in Windows Explorer video thumbnail provider (`viewitall_thumb.dll`), creates Start menu and desktop shortcuts, and registers **ViewItAll** under **Windows Settings → Apps → Default apps** and in the *Open with* menu.
4. To make ViewItAll your default player, choose **`Video` → `Set as Default Player...`** in the app (it opens ViewItAll's page in Windows Default Apps). You can also toggle Windows Explorer thumbnails anytime under **`Video` → `Explorer Video Thumbnails`**.

**Portable version:** download `ViewItAll-<version>-portable.zip`, extract it anywhere and run `viewitall.exe` (it includes `libmpv-2.dll`, `viewitall_thumb.dll`, `ffmpeg.exe` and `ffprobe.exe`).

## Install on macOS (Apple Silicon)
1. Download **`ViewItAll-<version>-macos-arm64.dmg`** from [Releases](https://github.com/Sogo165/ViewItAll/releases/latest), open it and drag **ViewItAll** to **Applications**. `libmpv` is included.
2. The app isn't notarized by Apple yet, so the first launch is blocked. Open **System Settings → Privacy & Security** and click **Open Anyway**, or run this in Terminal:
   ```sh
   xattr -dr com.apple.quarantine /Applications/ViewItAll.app
   ```
3. For trimming, install FFmpeg: `brew install ffmpeg`.

## Install on Linux (Ubuntu, Debian, Mint)
```sh
sudo apt install ./viewitall_<version>_amd64.deb
```
`libmpv` is installed automatically from your distribution; FFmpeg (for trimming) is recommended.

> **About lossless trimming:** The Windows installer and portable ZIP include `ffmpeg.exe` and `ffprobe.exe`, so trimming works out of the box. If you prefer your own build, put `ffmpeg.exe` and `ffprobe.exe` next to `viewitall.exe` (or have them on `PATH`). On macOS and Linux install FFmpeg (`brew install ffmpeg` / `sudo apt install ffmpeg`).

---

## Features
- **One folder playlist for photos and videos:** browse images and videos together with `←` / `→`, so you never lose your place when a folder mixes both.
- **Photos-style library (Favorites & albums):** star files as Favorites and organize them into albums right inside the app.
- **Image viewer and editor**: PNG, JPG, BMP, WebP, TIFF and ICO (GIFs play as animations). Zoom and pan, **crop** with aspect ratios, rotate, flip, grayscale, 50% resize, undo, then save as PNG/JPG/WebP/BMP. Rotate/flip can be saved automatically. The original file doesn't change unless you overwrite it when saving.
- **Clean fullscreen for photos (like Windows Photos)**: photos are shown on a pure black canvas (windowed and fullscreen); `F` / `F11` / double-click makes the photo fill the whole screen; the bars and cursor disappear after a moment of inactivity and come back on mouse move. In fullscreen you can zoom with the mouse wheel, drag to pan, switch photos with `←` / `→` or the side arrows, and leave with `Esc`. Videos behave the same way: full-bleed playback, controls and cursor auto-hide, single click pauses, double-click or `Esc` leaves fullscreen.
- **Video rotate & flip:** rotate the video 90° or mirror it on the fly.
- **Plays almost anything (`libmpv`)**: MP4, MKV, AVI, MOV, WebM, FLV, WMV, TS/M2TS, HEVC/H.265, AV1, VP9, FLAC, Opus, `.srt`/`.ass` subtitles (including styled anime subs), 4K/HDR and stream URLs.
- **Windows Explorer video thumbnails**: bundles a native Rust `IThumbnailProvider` (`viewitall_thumb.dll`) powered by `libmpv`, so `.mov` (including ProRes/QTRLE), `.mkv` (including 10-bit/OBS), `.webm`, `.flv`, `.avi`, `.ts`, `.m2ts`, and more show video thumbnails right inside File Explorer.
- **Hardware decoding (`d3d11va` zero-copy)**: Direct3D 11 direct flip keeps CPU very low (~0.4%) and memory small, without stutter.
- **Lossless trim (`-c copy`)**:
  - Interactive timeline with draggable **In (`B`)** and **Out (`N`)** handles and live frame preview.
  - Default **Lossless Copy (`-c copy`)** mode: instant, no re-encode, **original bitrate, resolution, codecs, audio, subtitles and MKV fonts kept**.
  - Optional **Frame Accurate** mode: cuts between keyframes while keeping the source resolution and matching its bitrate.
  - **Trim loop preview (`L`)** and an automatic resolution/bitrate check of the result with `ffprobe`.
- **Loop video**: the loop button next to the playback controls (or `L`) repeats the video without a gap. The choice is remembered, so every video you open loops until you turn it off.
- **Music mode**: open any audio file and ViewItAll switches to a clean square album-cover view with the track title, artist and album. Covers are read from embedded artwork or looked up online (iTunes Search API, with Deezer as fallback, using the file tags or an `Artist - Title` filename) and cached locally; tracks without a recognizable cover get a placeholder. Playback continues automatically to the next audio file in the folder and wraps around at the end (turn off **Auto-play next song** in Settings to stop after each track), with smooth fade-in/fade-out transitions, and the dock offers Prev / Play / Next, **Shuffle** and **Stop**.
- **Hardware media keys**: Play/Pause, Stop, Next and Prev on the keyboard work while media is loaded (the keys are passed through to other apps when ViewItAll has nothing open).
- **Animated GIFs**: loop automatically without stopping, and the dock shows a **Stop** button that pauses at the start.
- **Auto-update from GitHub Releases**:
  - Checks for a new release in the background at startup (or manually via **`Help` → `Check GitHub for Updates`** on Windows).
  - When there is one, you get the changelog. Windows downloads and installs the new `.msi` for you; macOS and Linux open the download page.
- **Modern dark UI**: Windows 11 style rounded glass cards, muted mauve accent, a soft glowing backdrop, translucent top-right volume OSD, smooth hover-reveal filmstrip thumbnails, a centered Play/Pause dock with ±10 s seek buttons, and a closable `List` (playlist) and `Info` dock.
- **Settings (`Ctrl+,` or `File` → `Settings…`)**: customize the look and behavior — accent color, panel opacity, ambient backdrop glow, default library layout (Tiles / Details), video loop / playlist wrap, shuffle music, auto-play next song, auto-hide controls during playback, loop trim preview, always on top, remembering window size/position, startup update checks, and Explorer video thumbnails. Everything defaults to the stock look and can be reset in one click.

---

## Keyboard shortcuts
| Key | Action |
|---|---|
| `Space` | Play / Pause |
| `←` / `→` | Previous / next photo or video in the folder |
| `Right Ctrl + ←` / `→` | Seek back / forward 10 s in the current video |
| `Shift` / `Alt` / `Ctrl` + `←` / `→` | Seek ±3 s / ±10 s / ±60 s (`Ctrl+Alt` = ±5 min) |
| On-screen ±10 s buttons | Seek back / forward 10 s |
| `,` / `.` or `PgUp` / `PgDn` | Previous / next frame |
| `B` / `I` | Set trim In |
| `N` / `O` | Set trim Out |
| `L` | Loop the video (with the trim bar open: loop the In-Out range; in music mode: wrap playlist) |
| Media keys | Play/Pause, Stop, Next, Prev (while media is loaded) |
| `Ctrl+E` | Save a lossless trim |
| `T` | Show / hide the trim bar |
| `↑` / `↓` / Scroll | Volume +5% / -5% |
| `M` | Mute / unmute |
| `[` / `]` / `Backspace` | Speed -0.25x / +0.25x / reset to 1.0x |
| `F` / `F11` / double-click | Fullscreen |
| `P` / `Tab` | Playlist panel / Info panel |
| `S` / `Z` / `X` | Toggle subtitles / subtitle delay -0.1 s / +0.1 s |
| `R` | Rotate the video 90° |
| `F12` | PNG snapshot (lossless) |
| `Ctrl+O` / `Ctrl+U` | Open a file / open a stream URL |
| `Ctrl+,` | Open Settings |
| `Ctrl+C` | Copy the photo to clipboard / copy the video path |
| `Ctrl+T` | Always on top |
| `Ctrl+Q` | Quit |

### When viewing an image
| Key | Action |
|---|---|
| `←` / `→` / `Space` | Previous / next item |
| `C`, then `Enter` / `Esc` | Crop mode, apply / cancel |
| `R` / `Shift+R` | Rotate right / left |
| `H` / `V` | Flip horizontally / vertically |
| `0` / `1` | Fit window / 100% |
| Scroll, drag | Zoom, pan |
| `Ctrl+Z` / `Ctrl+S` | Undo / save |

### In the library (Favorites & albums)
| Key | Action |
|---|---|
| `↑` / `↓` / `←` / `→` | Move selection |
| `Enter` | Open selected item |
| `Esc` | Close library |
| `Ctrl+C` | Copy selected media to clipboard / path |

On macOS, use `Cmd` instead of `Ctrl`.

---

## Build from source
Requirements: **stable Rust (`x86_64-pc-windows-msvc`)** and Visual Studio C++ Build Tools.

```powershell
# 1. Download libmpv-2.dll and FFmpeg into libs/
powershell -ExecutionPolicy Bypass -File .\scripts\fetch-libmpv.ps1
powershell -ExecutionPolicy Bypass -File .\scripts\fetch-ffmpeg.ps1

# 2. Run the app (release mode)
cargo run --release

# 3. Build the Windows installer (output: dist/ViewItAll-<version>-x64.msi)
powershell -ExecutionPolicy Bypass -File .\scripts\build-msi.ps1
```

**macOS (Apple Silicon)**, needs the Xcode Command Line Tools:
```sh
brew install meson ninja pkgconf ffmpeg libass libplacebo little-cms2 dylibbundler
bash packaging/macos/build-dmg.sh        # output in dist/
# or for a quick try: brew install mpv && cargo run --release
```

**Linux**:
```sh
sudo apt install libmpv-dev libssl-dev pkg-config
cargo run --release
bash packaging/linux/build-deb.sh        # output in dist/
```

The macOS/Linux front-end also runs on Windows: `cargo run --features egui-ui`.

## Publishing a release (auto-update for users)
1. Bump `version` in `Cargo.toml` (and `thumb-provider/Cargo.toml`).
2. Commit and push a new tag:
   ```powershell
   git commit -am "Release v0.4.4"
   git tag v0.4.4
   git push origin main --tags
   ```
3. GitHub Actions (`.github/workflows/release.yml`) builds the `.msi`, `.dmg` and `.deb` and publishes them to GitHub Releases. To try a build without releasing, run the workflow manually (*Run workflow*) and download the files from *Artifacts*.
4. Everyone on an older ViewItAll gets an **update notification** when they open the app.

---

## License and third parties
ViewItAll's source code is released under the **MIT** license (see [LICENSE](LICENSE)).

The macOS package bundles `libmpv` (built from mpv's official source) along with FFmpeg libraries from Homebrew (GPL). The `.deb` package uses your distribution's libraries.  
The Windows MSI and portable ZIP bundle `libmpv-2.dll` from [mpv](https://mpv.io) / [shinchiro/mpv-winbuild-cmake](https://github.com/shinchiro/mpv-winbuild-cmake) (LGPL/GPL) and `ffmpeg.exe`/`ffprobe.exe` from [FFmpeg](https://ffmpeg.org) (GPLv3). See [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt) for details.
