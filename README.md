<h1 align="center">mopytui</h1>

<p align="center">
  <img src="assets/mopytui-demo.gif" width="100%" alt="mopytui demo: queue with cover and analog VU meter, albums grid, now playing with synced lyrics, and album and artist info" />
</p>

A full-featured terminal client for [Mopidy](https://mopidy.com/) — built
around the native JSON-RPC API so it surfaces everything `mopidy-mpd` does
*and more*, including Tidal browsing/search if the server has
[`mopidy-tidal`](https://github.com/tehkillerbee/mopidy-tidal) installed.

Renders cover art with the best protocol your terminal supports —
**Kitty graphics**, **iTerm2 inline images**, **Sixel**, or **unicode
halfblocks** — detected at runtime.

## Screenshots

<p align="center">
  <img src="assets/screenshots/queue.png" width="48%" alt="Queue with cover art, audio chain and spectrum visualizer" />
  <img src="assets/screenshots/albums.png" width="48%" alt="Albums grid with real covers" />
</p>
<p align="center">
  <img src="assets/screenshots/search.png" width="48%" alt="Search: results grouped by Tidal and Local, with a detail panel" />
  <img src="assets/screenshots/info.png" width="48%" alt="Info view with album credits and Tidal artist biography" />
</p>
<p align="center">
  <img src="assets/screenshots/playing.png" width="48%" alt="Now Playing with synced lyrics" />
</p>

## Features

- **Albums grid** with real thumbnail covers (Spotify-style), with detail
  view showing tracks, MusicBrainz credits, and Wikipedia summary.
- Browse the entire Mopidy library tree (Local, Tidal, file-system,
  playlists, anything a backend exposes).
- Cross-source search (`core.library.search`) — local + Tidal together.
  Results are grouped under `TIDAL` / `LOCAL` and by albums · artists ·
  tracks; the highlighted one gets a detail panel with its cover, facts and
  track list (`→` to pick a track). Add albums to your Tidal library with
  `f`, play with `p`, queue with `a`, start a radio with `o`. `Ctrl+F` shows
  the advanced filters (artist, album, title, genre, date…).
- Queue management — add, reorder, remove, clear, shuffle.
- Playback control: play/pause/stop/next/prev/seek/volume/mute.
- All playback modes: random, repeat, single, consume.
- Stored playlists: list, load, delete; save the current queue as a playlist.
- **Cover art** in *Now Playing* and *Queue*, fetched via
  `core.library.get_images`, pre-resized to fill the panel cleanly and
  rendered via the best protocol your terminal supports.
- **Synced lyrics** from [lrclib.net](https://lrclib.net) with the active
  line highlighted in real time (toggle with `L`). When lrclib has none, or
  only unsynced text, Tidal's own lyrics are used instead (needs goodies'
  `/tidal/lyrics`; works for local files it can match to Tidal too).
- **Audio chip** — live sample rate / bit depth / channels from
  `mopidy-mpd`'s `status:audio` (bit-perfect verification).
- **Tidal Goodies** stats (recently played, most played, top artists/albums,
  record labels, listening heatmap, genres, totals — filterable by week /
  month / year), **Tidal radio** (`o` on any track or artist) and **Tidal
  review, artist bio & track credits** in the Info view (for Tidal tracks and for local
  albums goodies can match to Tidal; preferred over Wikipedia, and the bio's
  picture is the artist avatar when no fanart.tv key is set) when the server
  has [`mopidy-tidal-goodies`](https://github.com/yaragon/mopidy-tidal-goodies)
  installed.
- **Tidal feed** under Library › Tidal › Feed (goodies ≥ 0.15): new releases
  by the artists you follow and Tidal's monthly history mixes, grouped by how
  long ago (this week, this month, last month, older), opened and queued like
  any album or mix.
- **Spectrum visualizer** in the Queue view (`v` cycles bars · mirror · dots ·
  wave · vu · needle — a stereo VU meter with peak hold, as bars or as two
  analog dials). With the visualizer feed of
  [`mopidy-goodies`](https://github.com/prietus/mopidy-goodies) set up on the
  server it shows the real audio (FFT of the PCM stream, picked up over
  WebSocket with no client configuration); otherwise it is a synthesised
  animation, labelled `pseudo`. `visualizer_delay_ms` in the config lines it up
  with the speakers if the picture runs ahead. `V` switches the source to
  [`mopivu`](https://github.com/prietus/mopivu) and back: it sends the levels
  and the spectrum already worked out on the server (a few hundred bytes a
  second over UDP instead of the audio), timed with the sound. Set
  `visualizer_source = "mopivu"` to start with it, and `mopivu = "host:port"`
  if it is not on the Mopidy host at port 6601.
- Live updates via `mpd` `idle` subscription (player/mixer/options/playlist).

## Install

**Homebrew** (macOS on Apple Silicon, or Linux x86_64):

```sh
brew install prietus/tap/mopytui
brew upgrade mopytui        # later, for new releases
```

**Prebuilt binaries** for macOS (Apple Silicon), Linux and Windows are attached
to every [release](https://github.com/prietus/mopytui/releases). Arch Linux
users can use the AUR packages in `packaging/aur` (`mopytui-bin`,
`mopytui-git`), or build from source (see below).

## Requirements

- A reachable Mopidy server with `mopidy-http` (always on by default) and
  `mopidy-mpd` enabled.
- Rust 1.86+ (uses 2024 edition, let-chains).
- A terminal. For best visuals, use one with **Kitty graphics**, **iTerm2
  inline images**, or **Sixel** support:
  - Kitty, WezTerm, Ghostty → Kitty graphics (recommended — no flicker on
    multi-image grids)
  - iTerm2 → iTerm2 inline images (works, but multi-image grids may flicker
    because the protocol re-emits the full PNG on every redraw)
  - foot, mlterm, Windows Terminal → Sixel
  - Everything else → unicode halfblocks (always works)

## Build & run

```sh
cargo build --release
./target/release/mopytui

# remote server
./target/release/mopytui --host 192.168.1.10 --port 6680
# shorthand
./target/release/mopytui 192.168.1.10:6680
# pick a theme on the fly
./target/release/mopytui --theme solar

./target/release/mopytui --help    # show all flags
```

For better halfblocks rendering on terminals without native image protocols,
opt in to `chafa` (requires `libchafa`):

```sh
# macOS
brew install chafa
# Linux (Debian/Ubuntu)
sudo apt install libchafa-dev

cargo build --release --features chafa
```

## Configuration

Edit `~/.config/mopytui/config.toml` (or the platform-equivalent under
`directories::ProjectDirs`):

```toml
host = "127.0.0.1"
http_port = 6680
mpd_port = 6600
theme = "midnight"  # midnight | soft-dark | daylight | solar
mpris = false       # Linux only
```

## Keyboard shortcuts

| Where     | Key                | Action                                  |
| --------- | ------------------ | --------------------------------------- |
| Global    | `q`                | Quit                                    |
|           | `?`                | Toggle help                             |
|           | `1`..`8`           | Queue · Albums · Library · Playlists · Search · Playing · Stats · Info |
|           | `Tab`              | Cycle views                             |
|           | `Ctrl+r`           | Refresh playback/queue/modes            |
|           | `L`                | Toggle synced lyrics panel (Now Playing) |
|           | `c`                | Toggle cover fit ↔ crop                 |
| Playback  | `Space`            | Play / pause                            |
|           | `s`                | Stop (outside Library/Search)           |
|           | `>`                | Next track                              |
|           | `<`                | Previous track                          |
|           | `[` / `]`          | Seek −/+ 10s                            |
|           | `←` / `→` (NP)     | Seek −/+ 5s                             |
|           | `-` / `+` / `=`    | Volume −/+ 5                            |
|           | `m`                | Toggle mute                             |
|           | `R` `T` `S` `C`    | Toggle random / repeat / single / consume |
|           | `o`                | Start Tidal radio from the selected / current track or artist, replacing the queue (needs goodies) |
| Albums    | `↑↓←→` / `hjkl`    | Move selection in the grid              |
|           | `PgUp` / `PgDn`    | Jump 3 rows                             |
|           | `Enter`            | Open album detail                       |
|           | `p`                | Play this album (replace queue)         |
|           | `a`                | Add album to queue                      |
|           | `f`                | Add / remove the album to / from your Tidal library |
|           | `r`                | Reload album collection                 |
|           | `Esc` / `Backspace`| Back to grid (from detail)              |
| Library   | `↑↓` / `jk`        | Move selection                          |
|           | `Enter`            | Open directory · open album · add track |
|           | `Backspace` / `h`  | Go up                                   |
|           | `Tab`              | Switch focus entries ↔ tracks           |
|           | `a` / `A`          | Add to queue (`A` = play after add)     |
|           | `r`                | `core.library.refresh` on selection     |
|           | `/`                | Open search                             |
| Search    | `/`                | Edit the query                          |
|           | `Enter` (editing)  | Run the search; focus moves to the results |
|           | `Ctrl+F`           | Show / hide the advanced filters        |
|           | `Esc`              | Leave edit mode                         |
|           | `Enter` (results)  | Add track · open album · browse artist  |
|           | `j` / `k`          | Move over results (grouped by Tidal / Local and by albums · artists · tracks) |
|           | `→` / `l` / `Tab`  | Move into the detail's track list (`←` / `h` / `Esc` back); `Enter` adds the track |
|           | `p` (album row)    | Play album                              |
|           | `a` (album row)    | Queue album                             |
|           | `f` (album / track row) | Add / remove the album to / from your Tidal library |
|           | `f` (artist row)   | Add / remove the artist to / from your Tidal favorites |
|           | `F` (track)        | Add / remove the track to / from your Tidal favorites (also in Queue, Library, album detail and Now Playing) |
| Queue     | `↑↓` / `jk`        | Move selection                          |
|           | `Enter`            | Play this entry                         |
|           | `d` / `Del`        | Remove                                  |
|           | `J` / `K`          | Move down / up                          |
|           | `X`                | Clear                                   |
|           | `Z`                | Shuffle                                 |
|           | `f`                | Add / remove the selected track's Tidal album to / from your library |
| Stats     | `h` / `l`          | Previous / next tab                     |
|           | `p`                | Cycle period: all time · week · month · year |
| Playlists | `Enter` (list)     | Open playlist                           |
|           | `Enter` (tracks)   | Add track to queue                      |
|           | `a` (list)         | Add whole playlist to queue             |
|           | `D`                | Delete playlist                         |

## Themes

Pick at startup with `--theme <name>`:

- `midnight` (default) — analogous blue/violet palette anchored on
  periwinkle, warm amber reserved for the favorite star.
- `soft-dark` — neutral greys with soft blue accents.
- `daylight` — light theme.
- `solar` — Solarized-style.

All themes use 24-bit truecolor (16M colours), so make sure your terminal
has truecolor support.

## Logs

mopytui writes a debug log to the platform cache directory:

- macOS:  `~/Library/Caches/mopytui/mopytui.log`
- Linux:  `~/.cache/mopytui/mopytui.log`

Override the level with `RUST_LOG=mopytui=debug`. Useful targets:

- `mopytui::lyrics=debug` — lrclib lookups (artist, title, HTTP status, errors)
- `mopytui::mopidy=debug` — JSON-RPC traffic
- `mopytui::mpd=debug` — MPD `idle` events

## License

MIT — see [LICENSE](LICENSE).
