# Raven guide

- [Two ways to call it](#two-ways-to-call-it)
- [Everyday use](#everyday-use)
- [Choosing formats](#choosing-formats)
- [File names](#file-names)
- [Printing and JSON](#printing-and-json)
- [Audio](#audio)
- [Cookies and logins](#cookies-and-logins)
- [JavaScript runtimes (YouTube)](#javascript-runtimes-youtube)
- [yt-dlp mode (`--yt-dlp`)](#yt-dlp-mode---yt-dlp)
- [Extractor arguments](#extractor-arguments)
- [Exit codes](#exit-codes)
- [Troubleshooting](#troubleshooting)

## Two ways to call it

`raven` and `raven-dl` are the same program; use whichever name you like.

Raven reads its command line in one of two modes:

| Mode | How | Options |
|------|-----|---------|
| **Native** (default) | `raven [OPTIONS] URL...` | Raven's own options (`raven --help`). Most have the same names as in yt-dlp. |
| **yt-dlp** | `raven [GLOBAL FLAGS] --yt-dlp [yt-dlp OPTIONS] URL...` | Every yt-dlp option, parsed with yt-dlp's own rules (`raven --yt-dlp --help`). |

The only options allowed **before** `--yt-dlp` are the *global flags*:

| Global flag | Meaning |
|-------------|---------|
| `--builtin-js` | Don't look for deno or node; use the built-in QuickJS. |
| `--js-runtime NAME[:PATH]` | Use only this runtime (repeatable, tried in order): `deno`, `node`, `quickjs`, `auto` or `none`. |

```sh
raven --builtin-js --yt-dlp -f "bv+ba" URL       # ok
raven --yt-dlp --builtin-js URL                  # error: --builtin-js must come before --yt-dlp
raven -f best --yt-dlp URL                       # error: --yt-dlp must be the first option
```

In native mode the global flags may go anywhere.

## Everyday use

```sh
raven URL                         # best quality; video and audio merged by ffmpeg
raven URL1 URL2 -a more-urls.txt  # several URLs (a batch file has one per line; '-' = stdin)
raven -P ~/Videos URL             # download into a folder
raven -F URL                      # list the available formats
raven -s URL                      # simulate: extract, select, but don't download
raven -i -I 1,3 INSTAGRAM_POST    # carousel: items 1 and 3, keep going on errors
```

Resuming: an interrupted download leaves `NAME.part`; run the same command
again to continue it (`--no-continue` restarts, `--no-part` writes the final
file directly). A file that already exists is skipped unless you pass
`--force-overwrites`.

## Choosing formats

Raven uses yt-dlp's format selection language and sort order.

| Example | Meaning |
|---------|---------|
| `-f "bv*+ba/b"` | Default: best video + best audio, else best single file |
| `-f b` | Best file that already has both video and audio |
| `-f ba` | Best audio only |
| `-f "bv[height<=720]+ba"` | Best video up to 720p, plus best audio |
| `-f "bv[vcodec^=avc1]+ba[ext=m4a]"` | H.264 video + AAC audio (plays everywhere) |
| `-f 137+140` | Exact format ids from `-F` |
| `-f "22/18/b"` | First that exists |
| `-f "ba,bv"` | Download both, separately |

Filters: `[height<=720]`, `[ext=mp4]`, `[vcodec!=none]`, `[acodec^=mp4a]`,
`[filesize<50M]`, `[fps>30]`, `[protocol=https]`, `[format_note*=DRC]`; add
`?` to also accept formats where the field is unknown (`[height<=?720]`).

Sorting (`-S`) changes what "best" means without filtering:

```sh
raven -S res:1080 URL            # prefer up to 1080p, the closest above if none
raven -S vcodec:h264,acodec:aac URL
raven -S "+size" URL             # smallest file
```

`--merge-output-format mkv` picks the container for merged files (default:
mp4 when both parts are mp4/m4a, webm when both are webm, otherwise mkv).
`--remux-video mp4` remuxes the final file.

## File names

`-o` takes a yt-dlp output template. Default: `%(title)s [%(id)s].%(ext)s`.

```sh
raven -o "%(uploader)s/%(upload_date>%Y-%m-%d)s %(title).80s.%(ext)s" URL
raven -o "%(id)s.%(ext)s" --restrict-filenames URL
```

Useful fields: `id`, `title`, `ext`, `uploader`, `channel`, `upload_date`,
`timestamp`, `duration`, `height`, `width`, `fps`, `format_id`, `resolution`,
`view_count`, `like_count`, `extractor`, `autonumber`. Template features:
`%(a,b)s` (first that exists), `%(field|default)s`, `%(field&yes|no)s`,
`%(timestamp>%Y)s` (dates), `%(title).50s` (width/precision), `%(id)j` (JSON).

## Printing and JSON

```sh
raven -j URL                         # full info JSON (implies --simulate)
raven -J INSTAGRAM_POST              # one JSON for the post, carousel items inside
raven -O title -O "%(id)s %(height)sp" URL
raven -O after_move:filepath URL     # print the final path after downloading
raven -j --no-simulate URL           # print JSON and still download
```

A bare field list such as `-O title` means `%(title)s`; `-O title=` prints
`title = '...'`. Extra fields for printing: `filename`, `filepath`, `urls`,
`duration_string`, `formats_table`.

## Audio

```sh
raven -x URL                                  # best audio, kept in its own format when possible
raven -x --audio-format mp3 --audio-quality 0 URL
raven -x --audio-format m4a --embed-metadata URL
```

`--audio-quality` is 0 (best) to 10 (worst) for VBR, or a bitrate such as
`192K`. `-k` keeps the original file.

## Cookies and logins

Raven reads Netscape-format `cookies.txt` files (export one with a browser
extension such as "Get cookies.txt LOCALLY"):

```sh
raven --cookies cookies.txt URL
```

Use cookies for age-restricted or members-only YouTube videos, private
TikToks you can see, and Instagram posts that need a login. Raven never asks
for or sends passwords. `--cookies-from-browser` is not supported yet.

## JavaScript runtimes (YouTube)

YouTube scrambles stream URLs with code in its player script. Raven runs
yt-dlp's [EJS](https://github.com/yt-dlp/ejs) solver (bundled into Raven) on
a JavaScript runtime:

1. **deno** 2.3+ (found on `PATH`), else
2. **node** 22+ (found on `PATH`), else
3. **built-in QuickJS**.

`--builtin-js` skips steps 1 and 2. `--js-runtime` picks exactly which to try,
for example `--js-runtime node:/opt/node/bin/node` or
`--js-runtime deno --js-runtime node`. With `--js-runtime none` Raven only
uses YouTube clients that need no JavaScript (fewer formats).

deno and node run with network, file and npm access disabled, like in
yt-dlp. The built-in QuickJS is much slower at the first step, parsing the
player script: the first time Raven meets a new YouTube player version it can
take around 15 minutes. The parsed player is then cached (in your cache
folder, under `raven/youtube-jsc`) and reused by every runtime, so later runs
take about a second. YouTube ships a new player every few days or weeks.
`--no-cache-dir` turns the cache off.

| Runtime | First run for a player version | Later runs |
|---------|-------------------------------|------------|
| deno    | ~1.3 s | ~0.5 s |
| built-in QuickJS | ~950 s | ~0.8 s |

(Measured on Windows 11 with deno 2.9.9; your times will differ.)

## yt-dlp mode (`--yt-dlp`)

Put `--yt-dlp` first (after any global flags), then write the rest exactly as
you would for yt-dlp:

```sh
raven --yt-dlp -f "bv*+ba/b" --merge-output-format mp4 -o "%(title)s.%(ext)s" URL
raven --yt-dlp -t mp3 URL                       # yt-dlp's preset aliases work
raven --yt-dlp --extract-aud --audio-f mp3 URL  # unique prefixes work, as in yt-dlp
raven --yt-dlp -xkf140 URL                      # combined short flags work
```

How it behaves:

- **All 323 yt-dlp options are recognised.** The table is generated from
  yt-dlp's own option definitions (`scripts/dump_ytdlp_options.py`).
- Options Raven implements are applied. Options it does not implement are
  **accepted and ignored with a warning**, so existing scripts keep running.
- yt-dlp **configuration files are never read**.
- `--js-runtimes deno,node,quickjs` works (`quickjs` means Raven's built-in
  engine). Raven's global flags before `--yt-dlp` take priority over it.
- `raven --yt-dlp --help` lists every option, with `*` marking implemented ones.

Implemented in yt-dlp mode:

| Area | Options |
|------|---------|
| General | `-h`, `--version`, `-i`/`--abort-on-error`, `--js-runtimes`, `--no-js-runtimes`, `--extractor-args`, `-t` presets |
| Network | `--proxy`, `--socket-timeout`, `-R`, `--user-agent`, `--referer`, `--add-headers`, `--no-check-certificates`, `--sleep-requests`, `--cookies`, `--no-cookies` |
| Selection | `-I`, `--playlist-start`, `--playlist-end`, `--no-playlist`, `--yes-playlist`, `--max-downloads`, `--download-archive`, `--no-download-archive` |
| Download | `-r`, `--http-chunk-size`, `--keep-fragments` |
| Files | `-a`, `-o` (default type), `-P` (home, temp), `--restrict-filenames`, `--trim-filenames`, `-w`, `--force-overwrites`, `-c`/`--no-continue`, `--part`/`--no-part`, `--write-info-json`, `--write-description`, `--write-thumbnail`, `--cache-dir`, `--no-cache-dir` |
| Output | `-q`, `--no-warnings`, `-s`, `--no-simulate`, `--skip-download`, `-O`, `-g`, `-e`, `--get-id`, `--get-thumbnail`, `--get-description`, `--get-duration`, `--get-filename`, `--get-format`, `-j`, `-J`, `--print-json`, `--newline`, `--no-progress`, `-v` |
| Formats | `-f`, `--all-formats`, `-S`, `--format-sort-force`, `--prefer-free-formats`, `-F`, `--merge-output-format` |
| Post-processing | `-x`, `--audio-format`, `--audio-quality`, `--remux-video`, `-k`, `--embed-metadata`, `--ffmpeg-location` |

Accepted silently because they don't change the result in Raven:
`--ignore-config`, `--config-locations`, colour options, `--console-title`,
`--list-formats-as-table`, `--no-update`, buffer and fragment tuning options.

## Extractor arguments

Same syntax as yt-dlp: `--extractor-args "IE:KEY=V1,V2;KEY2=V"`.

| Argument | Meaning |
|----------|---------|
| `youtube:player_client=tv,web` | InnerTube clients to use (`default`, `all`, `-web` to exclude) |
| `youtube:player_skip=webpage,configs,js` | Skip requests (faster, fewer formats) |
| `youtube:po_token=web.gvs+TOKEN` | Provide a PO token for a client |
| `youtube:formats=missing_pot,incomplete` | Keep formats that would normally be dropped |
| `youtube:skip=hls` | Don't read the HLS manifest |
| `youtube:player_js_variant=actual` | Use the player variant YouTube sends |
| `youtube:visitor_data=...`, `youtube:data_sync_id=...` | Session values for advanced use |
| `instagram:app_id=web\|ios\|ID` | Instagram app id for API requests |

## Exit codes

| Code | Meaning |
|------|---------|
| 0 | Success |
| 1 | A download or extraction error |
| 2 | Bad command line |

## Troubleshooting

- **"ffmpeg not found"**: install ffmpeg and make sure `ffmpeg -version`
  works in a new terminal, or pass `--ffmpeg-location`.
- **YouTube: "n challenge solving failed" / few formats**: install deno or
  node, or wait for the built-in QuickJS on the first run. `-v` shows which
  runtime was used.
- **YouTube: "Sign in to confirm you're not a bot"**: pass `--cookies` from a
  logged-in browser, and slow down with `--sleep-requests 1`.
- **TikTok: "Your IP address is blocked"**: TikTok blocks some videos for
  non-browser clients or by region. yt-dlp without browser impersonation gets
  the same answer.
- **Instagram: redirected to login**: you hit the anonymous rate limit; wait,
  or use `--cookies`.
- Add `-v` and include the output when you report a problem (it contains no
  cookies).
