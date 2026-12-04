<div align="center">

<img src="docs/logo.png" width="420" alt="Open CD">

**Your music library as a shelf of CDs.**<br>
Pull a case off the shelf, open it, and the disc slides out and plays.

[![Windows](https://img.shields.io/badge/Windows-10%20%7C%2011-0078d4?style=for-the-badge&logo=windows&logoColor=white)](#download)
[![Linux](https://img.shields.io/badge/Linux-AppImage-f2b36b?style=for-the-badge&logo=linux&logoColor=white)](#download)
[![Jellyfin](https://img.shields.io/badge/Jellyfin-supported-00a4dc?style=for-the-badge&logo=jellyfin&logoColor=white)](#jellyfin)
[![License: MIT](https://img.shields.io/badge/license-MIT-2bbd6e?style=for-the-badge)](LICENSE)

### [🌐 Website](https://txkex.github.io/Open-CD/) &nbsp;·&nbsp; [⬇️ Download](https://github.com/txkex/Open-CD/releases) &nbsp;·&nbsp; [🐞 Report a problem](https://github.com/txkex/Open-CD/issues)

<br>

<img src="docs/img/showcase.webp" width="100%" alt="Opening a CD on the Open CD shelf">

</div>

<br>

## Features

<table>
<tr>
<td width="50%" valign="top">

### 💿 A shelf you can browse
Every album is a 3D CD case. Hover to pull one out, click to open it, drag to turn it over.

</td>
<td width="50%" valign="top">

### 📁 Your folders or Jellyfin
Point it at your music folders, connect a Jellyfin server, or both on one shelf.

</td>
</tr>
<tr>
<td valign="top">

### 🖼️ Real artwork
Covers, backs, booklets and disc prints from your files or found online, and you can set your own.

</td>
<td valign="top">

### 🎤 Synced lyrics
From `.lrc` files, your Jellyfin server or online.

</td>
</tr>
<tr>
<td valign="top">

### 🎚️ 10-band equalizer
With presets, a preamp and a visualizer.

</td>
<td valign="top">

### ⏯️ Made for listening
Crossfade, shuffle, repeat, a queue, a sleep timer and a mini player.

</td>
</tr>
</table>

## How it works

<table>
<tr>
<td width="33%" align="center"><img src="docs/img/shelf.jpg" alt="The shelf full of CD cases"><br><b>1. Fill the shelf</b><br>Choose your music folder or sign in to Jellyfin.</td>
<td width="33%" align="center"><img src="docs/img/hover.jpg" alt="A case pulled out of the shelf"><br><b>2. Pull one out</b><br>Hover over a spine and the case slides forward.</td>
<td width="33%" align="center"><img src="docs/img/open.jpg" alt="An open case with the disc out"><br><b>3. Press play</b><br>Click to open it. The disc slides out and plays.</td>
</tr>
</table>

## Download

Grab the latest build from the [Releases](https://github.com/txkex/Open-CD/releases) page:

- **Windows:** `OpenCD-<version>-portable.exe` runs without installing, or use `OpenCD-<version>-setup.exe` to install it. It needs Microsoft Edge WebView2, which comes with Windows 11 and up-to-date Windows 10. The app is not code-signed, so Windows SmartScreen may warn you the first time: choose *More info*, then *Run anyway*.
- **Linux:** `OpenCD-<version>-x86_64.AppImage`. Make it executable (`chmod +x OpenCD-*.AppImage`) and run it. On Ubuntu 22.04 and newer you may also need `sudo apt install libfuse2` (`libfuse2t64` on 24.04).

Your library, settings and caches are kept in `%APPDATA%\Open CD` on Windows and `~/.config/Open CD` on Linux.

## Using it

1. Click **Choose music folder** and pick the folder that holds your music. You can add more folders later in Settings. Or connect a Jellyfin server instead (see below).
2. Scroll the shelf, hover a case to see its cover, click to open it.
3. Press **Space** to play or pause, **←** / **→** for previous / next, **Esc** to close the case.
4. Right-click a song (or use its **⋯** button) to play it or look it up in Spotify, YouTube Music or MusicBrainz.

Supported audio: MP3, FLAC, M4A, AAC, OGG, Opus and WAV. Albums are grouped by folder, so wrong or inconsistent tags don't split an album apart. A `CD 1` / `Disc 2` subfolder is treated as part of its album.

### Jellyfin

In **Settings → Library → Jellyfin**, enter your server address (for example `http://192.168.1.20:8096`), your username and your password. The albums on the server join the shelf next to your folders. Songs stream from the server, and only covers are saved on your computer. The list is cached, so the shelf opens instantly, and it refreshes when the app starts and when you press **Rescan** or **Sync now**.

- Your password is used once to sign in and is never stored. The access token is saved in the app's data folder, encrypted with your system's secure storage when that is available.
- Songs play as the original files (no transcoding), so formats your system's player can't handle won't play.
- A server with a self-signed https certificate is refused. Use plain http on your home network or a proper certificate.
- **Disconnect** removes the Jellyfin albums from the shelf. Nothing on the server is changed.

### Artwork and lyrics

Cases use the artwork in your files. You can also drop images next to the music, and the file name decides what they are: `cover` / `folder` / `front`, `back`, `spine`, `tray`, `booklet` / `inlay`, `cd` / `disc` / `medium`, and `band` / `artist` / `photo`. Anything missing is looked up online or generated.

You can also set your own pictures: right-click a case on the shelf (or the open CD) and choose **Change artwork…**. There you can upload a front cover, back, inside booklet page, inside tray and disc print, and reset any of them to the automatic artwork.

For lyrics, put a `.lrc` file with the same name next to a song. Jellyfin songs use the server's lyrics when it has them. Otherwise the app can look lyrics up online.

## Privacy and network use

Open CD has no accounts and no telemetry. Your library, settings and caches stay in the app's data folder. The only network requests are the Jellyfin server you choose to connect (it only talks to the address you enter) and optional lookups for artwork and lyrics, which can be switched off in Settings:

- Artwork: Cover Art Archive, MusicBrainz, iTunes Search and Wikipedia
- Lyrics: LRCLIB and lyrics.ovh

The song menu's Spotify, YouTube Music and MusicBrainz entries just open a search in your browser or the Spotify app; nothing is sent from the app itself.

Album artwork and lyrics belong to their rights holders. This project doesn't ship any.

## Run from source

Needs [Rust](https://rustup.rs) (stable). On Windows you also need the Visual Studio C++ build tools; on Linux, the WebKitGTK development packages (on Ubuntu: `libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev libxdo-dev libssl-dev`).

```sh
cd src-tauri
cargo run --release
```

The page lives in `ui/` (`index.html`, `shim.js` and `vendor/three.min.js`) and is built into the exe. The Rust backend in `src-tauri/src/` reads the library, serves audio and artwork, and does the network lookups.

## Build the app yourself

```sh
cd src-tauri
cargo build --release
```

The app is `src-tauri/target/release/open-cd` (`.exe` on Windows). For an installer or AppImage, install the Tauri CLI (`cargo install tauri-cli`) and run `cargo tauri build --bundles nsis` on Windows or `cargo tauri build --bundles appimage` on Linux, in `src-tauri`. The files go to `target/release/bundle/`.

### Publishing a release

Releases are built by GitHub Actions (`.github/workflows/release.yml`):

1. Change `version` in `src-tauri/tauri.conf.json` and `src-tauri/Cargo.toml`, and commit it.
2. Tag the commit with the same number and push the tag: `git tag v0.5.0 && git push origin v0.5.0`
3. The workflow builds the Windows exe, the installer and the Linux AppImage, and attaches them to a new GitHub release.

To use your own app icon, replace `src-tauri/icons/icon.png` and `icon.ico` and rebuild.

## Built with

[Tauri](https://tauri.app), [three.js](https://threejs.org) (MIT), [lofty](https://github.com/Serial-ATA/lofty-rs) for tags and [image](https://github.com/image-rs/image) for artwork.

## License

[MIT](LICENSE)
