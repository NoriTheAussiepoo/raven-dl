# Raven

*A collector of shiny things from many places.*

Raven (`raven` or `raven-dl`) is a free, open-source command-line tool and
Rust library for downloading audio and video. It is a Rust port of a focused
part of [yt-dlp](https://github.com/yt-dlp/yt-dlp). It currently supports:

| Site      | What works                                                       |
|-----------|------------------------------------------------------------------|
| YouTube   | Videos, Shorts, live/past-live (HLS), age-gate fallbacks, cookies |
| TikTok    | Videos (including `vm.tiktok.com` short links)                   |
| Instagram | Posts, reels, IGTV, carousel posts                               |

```sh
raven "https://www.youtube.com/watch?v=jNQXAC9IVRw"      # best video + best audio, merged
raven -x --audio-format mp3 URL                          # audio only, as mp3
raven -F URL                                             # list formats
raven -f "bv*[height<=720]+ba/b" -o "%(title)s.%(ext)s" URL
raven --yt-dlp --merge-output-format mp4 -S res:1080 URL # read options exactly like yt-dlp
```

See the **[guide](docs/GUIDE.md)** for everything else, including how
`--yt-dlp` mode works and which yt-dlp options Raven implements.

## Requirements

- **ffmpeg** on your `PATH` (or pass `--ffmpeg-location`). It is needed to
  merge video and audio, extract audio, embed metadata and download HLS
  streams. Single-file downloads work without it.
- **YouTube** needs a JavaScript runtime to solve the player's challenges.
  Raven looks for **deno** (2.3 or newer), then **node** (22 or newer), and
  otherwise uses its **built-in QuickJS** engine. The built-in engine needs no
  install, but the first run for each YouTube player version is very slow
  (about 15 minutes on a desktop PC). After that Raven reuses a cached copy
  of the parsed player and solving takes about a second.

## Install from source

```sh
cargo install --path crates/raven-cli   # installs both `raven` and `raven-dl`
```

Rust 1.85 or newer. Build without the built-in JavaScript engine with
`--no-default-features` (then deno or node is required for YouTube).

## Development

[just](https://github.com/casey/just) runs the common tasks; `just` lists them.
`just check` does the format check, lint and offline tests, and
`just test-live` tests against the real sites.

## Library

```rust
use std::sync::Arc;
use raven_dl::{Options, Raven, Silent};

# async fn demo() -> raven_dl::Result<()> {
let raven = Raven::new(Options::default(), Arc::new(Silent))?;
let outcomes = raven.download_url("https://youtu.be/jNQXAC9IVRw").await?;
# Ok(()) }
```

## Limitations (for now)

- No playlists or channels (a YouTube URL with `&list=` downloads the video).
- No subtitles download, thumbnails embedding or SponsorBlock.
- No `--cookies-from-browser`; export a `cookies.txt` and use `--cookies`.
- No browser TLS impersonation. Some TikTok videos answer "Your IP address
  is blocked", and Instagram falls back to the slower webpage path. yt-dlp
  without `curl_cffi` behaves the same way.
- Cookies are read from `cookies.txt` but not written back to it.

## License

Apache-2.0, see [LICENSE.md](LICENSE.md). Third-party notices (yt-dlp, the
vendored yt-dlp/ejs solver, astring and meriyah) are in
[THIRD_PARTY.md](THIRD_PARTY.md).

Download only content you have the right to download, and respect each
site's terms of service.
