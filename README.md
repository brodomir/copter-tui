# Copter TUI

![Copter TUI Screenshot](copter-tui.png)

A terminal recreation of the classic arcade cave-flyer, written in Rust with `ratatui` and `rodio`.

> Inspired by the classic **Helicopter Caves** by **seethrou.co.uk**.

## Features
- Half-block (`▀` / `▄` / `█`) scrolling cave & block-art helicopter
- True press-and-release thrust on terminals supporting the Kitty keyboard protocol (e.g., Ghostty, Kitty), with a key-repeat fallback elsewhere
- Procedural retro rotor chop and crash sound via `rodio` (no external audio files)
- High score saved locally to `~/.local/share/copter-tui/highscore`

## Controls
- **`Space` / `Up` / `W`:** Hold to climb, release to glide
- **`M`:** Mute / unmute sound
- **`R`:** Restart
- **`Q` / `Esc`:** Quit

## Build & Install
```bash
cargo build --release
cargo install --path .
```

## License
Licensed under **CC BY-NC 4.0** (see [`LICENSE`](LICENSE)). Free to share, play, and modify for non-commercial purposes; commercial sale (including paid app store listings) is not permitted.
