# Contributing

Thanks for taking the time to improve XCloud-RS.

## Before you start

- Search existing issues and pull requests first.
- For large changes, open an issue to discuss the approach before writing code.
- Keep pull requests focused: one feature or fix per PR.

## Development setup

Requirements:

- Windows 10/11 x64;
- Rust stable (MSVC toolchain, 1.80+);
- Visual Studio 2022 Build Tools with **Desktop development with C++**;
- Microsoft Edge WebView2 Runtime;
- Node.js 20+ (only for the JavaScript syntax checks).

```powershell
cargo run            # debug build with WebView2 DevTools enabled
cargo build --release
```

## Checks

Every pull request must pass the same checks as CI:

```powershell
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
node --check assets/js/bx_bridge.js
node --check assets/js/xcloud_core.js
node --check assets/js/overlay_ui.js
```

Please keep the code formatted with `cargo fmt` and do not silence clippy warnings without a comment explaining why.

## Code guidelines

- Native hot paths (gamepad polling, streaming state) must not call `ExecuteScript` or allocate per frame. Use the shared-memory buffer or one-shot messages.
- Treat every response from the web portal as untrusted: validate the shape before mutating it.
- Never log, persist or transmit Microsoft tokens outside the WebView2 profile.
- Optional features must be best-effort and must never bring the stream down.
- Add unit tests for pure logic (URL validation, configuration parsing, header formatting, region selection).
- Keep user-facing strings in Spanish (the existing UI language) and code comments/documentation in English.

## Commit and pull request messages

- Use the imperative mood: `Fix Remote Play wake retry`, not `Fixed ...`.
- Reference an issue when one exists: `Fix region cookie (#12)`.
- Describe the user-visible effect and the verification performed.

## Licensing

By contributing you agree that your changes are licensed under the MIT license of this repository.
