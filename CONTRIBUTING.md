# Contributing to The Box

For vulnerabilities, use the [private reporting process](SECURITY.md). For large changes, open an issue first so we can agree on the approach.

## Set up

Install the packages listed in the [README](README.md#install) and Rust 1.88 or newer.

```bash
cargo run
```

## Checks

[CI](.github/workflows/ci.yml) runs the same ones.

```bash
cargo fmt --check
cargo clippy --locked --all-targets --features preview -- -D warnings
cargo test --locked --features preview
```

## Look at the interface without an account

```bash
cargo run --features preview -- --preview home --ids games.json
```

Pages: `login`, `device`, `home`, `game`, `library`, `consoles`, `settings`, `settings-picture`, `settings-network`, `settings-voice`, `settings-system`, `connecting`, `error`, `empty`, `text` (the box to type or dictate), `start` (a slow sign-in over the saved games) and `play` (with `--video file.mp4`, or `--xbox http://127.0.0.1:port` for a local stand-in of the Xbox service). It never reads the saved session. `games.json` is a list such as `[{"id": "9NBLGGH4R315"}]` with public product ids.

## Measure extra smoothness

```bash
cargo run --release --features preview -- --smooth-bench video.y4m [folder]
```

It takes a video of 60 FPS, hides every other picture, draws them again and compares them with the real ones. Add `--pace` to measure the time, `--thirds` for games at 20 FPS and `-v` for each step.

## Where things are

| Path | What it does |
| --- | --- |
| `src/auth.rs`, `src/xbox_api.rs`, `src/catalog.rs` | Sign-in, Xbox services and the list of games |
| `src/media.rs`, `src/h264.rs`, `src/voice.rs`, `src/call_sound.rs` | Video, sound and microphone, with GStreamer |
| `src/speech.rs`, `vendor/tinyasr/` | Dictation, in a process of its own, and the library that recognizes the voice, untouched |
| `src/console_text.rs` | Texts for the player's own console, in Remote Play |
| `src/smooth/` | Extra smoothness. `cadence.rs` tells new pictures from repeated ones, `gpu.rs` and `shaders/` draw the missing ones, and `timeline.rs` shows each at its moment |
| `src/gamepad.rs`, `src/protocol.rs` | Controllers and what is sent to the game |
| `src/ui/` | The interface, with GTK4 |

## Guidelines

- Nothing optional may bring the game down. If it fails, the game goes on without it
- Never log or send tokens
- Avoid allocating memory for each picture
- Text for the user goes in Spanish, English and Brazilian Portuguese. Code and documents go in English
- Write commit messages in the imperative, as in `Fix Remote Play wake retry`

By contributing you agree that your changes are under the [MIT license](LICENSE).
