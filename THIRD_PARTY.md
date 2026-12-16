# Third-party notices

## yt-dlp

Raven is a Rust port of parts of [yt-dlp](https://github.com/yt-dlp/yt-dlp)
(extractors for YouTube, TikTok and Instagram, format sorting and selection,
output templates). yt-dlp is released into the public domain under the
[Unlicense](https://unlicense.org/).

## yt-dlp/ejs (vendored in `crates/raven-dl/assets/ejs/`)

`yt.solver.core.js` and `yt.solver.lib.min.js` come from
[yt-dlp/ejs](https://github.com/yt-dlp/ejs) 0.9.0, released under the
Unlicense. They are embedded in the `raven-dl` library and solve YouTube's
player challenges. `yt.solver.lib.min.js` bundles:

- **astring** 1.9.0, MIT License, Copyright (c) 2015, David Bonnet.
- **meriyah** 7.4.2, ISC License, Copyright (c) 2019 and later, KFlash and others.

The full license texts are kept in the header of `yt.solver.lib.min.js`.
