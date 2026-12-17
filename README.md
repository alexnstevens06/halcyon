# Halcyon

A native YouTube Music client for Linux. Search, album art, and playback talk to the same InnerTube API that music.youtube.com uses. The window is drawn with GPUI. Audio is decoded with Symphonia through rodio. GNOME and KDE media keys go through MPRIS.

Halcyon is not affiliated with Google or YouTube. Use it only in ways that follow YouTube's terms.

## Install

Build packages on Ubuntu 24.04:

```bash
sudo apt-get update
sudo apt-get install -y \
  build-essential pkg-config \
  libfontconfig1-dev libwayland-dev libxkbcommon-dev \
  libxcb1-dev libxkbcommon-x11-dev libvulkan1 \
  libasound2-dev libdbus-1-dev libssl-dev \
  pulseaudio
```

Runtime packages for the `.deb` (no `-dev` packages) are listed in `INSTALL.txt` shipped with the release archive. That file also installs a current `yt-dlp` standalone binary from GitHub into `/usr/local/bin`. Ubuntu's apt `yt-dlp` is from 2024 and often cannot decipher current player URLs.

Rust 1.95 or newer (edition 2024). Then:

```bash
cargo run --release
```

A `.deb` is built with cargo-deb from a release binary:

```bash
cargo install cargo-deb
cargo deb -p halcyon --profile release
sudo apt-get install ./target/debian/halcyon_0.1.0-1_amd64.deb
```

The desktop file is `halcyon`. The window's application id is `halcyon`.

## What it does

- Search songs, albums, and artists. Covers are cached under the user cache directory.
- Play, pause, seek, next, previous, and a queue. Volume is linear.
- Now playing, with the cover large.
- MPRIS (`org.mpris.MediaPlayer2.halcyon.instance<pid>`) so media keys work when a session bus is available.
- Optional sign-in. Anonymous search and playback do not need an account.
  - Paste a `Cookie` header from music.youtube.com, or a path to a Netscape cookie file. That cookie is stored, sent on the media download, given to `rusty_ytdl`, and passed to `yt-dlp --cookies`. OAuth sign-in does not produce a cookie, so stream requests stay anonymous in that mode.
  - OAuth device flow only when `HALCYON_OAUTH_CLIENT_ID` and `HALCYON_OAUTH_CLIENT_SECRET` are set. No client secret is built into the app.

Headless checks, using the same backend and player:

```bash
halcyon --search "miles davis"
halcyon --play dQw4w9WgXcQ
halcyon --probe dQw4w9WgXcQ
```

`--search`, `--play`, and `--probe` do not open a window. `--play` needs a sound device and exits 0 after the decoder has delivered samples. `--probe` does not: it resolves the URL, decodes about three seconds, and prints `probe`, the video id, the title, the artist, which resolver succeeded (`innertube:ios_producer`, `rusty_ytdl`, or `yt-dlp`), `resolve_ms`, `first_audio_ms` (time from a resolved URL to the first PCM sample), the peak sample, and the sample count. Playback reads the file in 64 KiB range requests so decoding starts before the rest of the file arrives. A saved session cookie is used when present. `HALCYON_COOKIE` overrides it with a header or a path to a cookie file.

## Stream URLs

`crates/ytm` resolves audio. A direct InnerTube player request goes first, using clients that return an unciphered AAC URL (`ios_producer`, then `visionos`). Each URL is checked with a small range request. A googlevideo 403 drops that URL and the next client is tried, then `rusty_ytdl`, then `yt-dlp`. AAC in an MP4 container is preferred because Symphonia decodes it. Halcyon does not block or skip ads. The next queue item is resolved while the current song plays.

YouTube sometimes answers stream requests with "sign in to confirm you're not a bot", especially from datacenter addresses. Search can still succeed when playback does not. A cookie from a normal browser session is attached to the player request, the media download, and `yt-dlp`.

## Layout

| Path | Role |
| --- | --- |
| `crates/ytm` | InnerTube search, library, and stream URLs. No UI. |
| `crates/halcyon` | GPUI window, rodio, MPRIS, art cache. |

## Measured here

Ubuntu 24.04, release build, X11, page cache warm. This machine has no GPU, so the window was also opened with lavapipe (`VK_ICD_FILENAMES` pointing at `lvp_icd.json`). Halcyon does not set that itself. An AMD GPU uses the radeon Vulkan driver.

| | |
| --- | --- |
| Time to first frame | 106 ms |
| Idle resident set, about 1.5 s after the first frame | 155 MB (`VmRSS` 155272 kB) |
| Resident set while a track was open | 164 MB |

There are no speakers on this machine. Playback was confirmed by a PulseAudio sink input (`ALSA plug-in [halcyon]`, float32, 48 kHz, stereo) and by an in-process peak of 0.765 while decoding `dQw4w9WgXcQ`. MPRIS reported `PlaybackStatus` `Playing`, then `Paused` after `Player.Pause`, with position past 26 seconds. `Player.Next` advanced a Miles Davis queue from "Blue in Green" to "So What".

YouTube refused stream URLs for several YouTube Music catalog ids from this network with "sign in to confirm you're not a bot". Search for those songs still returned titles, artists, durations, and cover art. `rusty_ytdl` 0.7.4 often reports that case as a private video or an empty player response; `yt-dlp` 2026.12.12 is the fallback that produced the URL which actually played. Ubuntu's apt package of `yt-dlp` (2024.04) could not.

Screenshots from that session: [home](docs/screenshots/home.png), [search](docs/screenshots/search.png), [playback](docs/screenshots/playing.png).

## Toolkit

GPUI 0.3 opens on Wayland when `WAYLAND_DISPLAY` is set, and on X11 when `DISPLAY` is set. Rendering is wgpu on Vulkan. On a machine with an AMD GPU, the radeon Vulkan driver is the right ICD. A software Vulkan ICD is only for headless screenshots.
