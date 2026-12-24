# Contributing to The Box

Start with the [source map](docs/ARCHITECTURE.md#source-map) to find the relevant module.
For vulnerabilities, use the [private reporting process](SECURITY.md).

## Before you start

- Search [existing issues](https://github.com/soyangelromero/the-box/issues) and pull requests first.
- For large changes, open an issue to discuss the approach before writing code.
- Keep each pull request focused on one feature or fix.

## Development setup

On Windows 10 or 11 (x64), install the following tools.

- Rust stable (MSVC toolchain, 1.80+)
- Visual Studio 2022 Build Tools with **Desktop development with C++**
- [Microsoft Edge WebView2 Runtime](https://developer.microsoft.com/en-us/microsoft-edge/webview2/)
- Node.js 20+ for JavaScript checks and tests

```powershell
cargo run            # debug build with WebView2 DevTools enabled
cargo build --release --locked
```

## Checks

Run these checks from the repository root before opening a pull request.
[CI](.github/workflows/ci.yml) also builds the release binary on Windows.

```powershell
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
node --check assets/js/i18n.js
node --check assets/js/bx_bridge.js
node --check assets/js/the_box_core.js
node --check assets/js/overlay_ui.js
npm install --prefix "$env:TEMP/the-box-js-tests" --ignore-scripts --no-audit --no-fund jsdom@26.1.0
$env:NODE_PATH = "$env:TEMP/the-box-js-tests/node_modules"
node --test tests/navigation.test.cjs tests/panel.test.cjs tests/network.test.cjs
```

Please keep the code formatted with `cargo fmt` and do not silence clippy warnings without a comment explaining why.

## Code guidelines

- Native hot paths (gamepad polling, streaming state) must not call `ExecuteScript` or allocate per frame. Use the shared-memory buffer or one-shot messages.
- Validate the shape of each untrusted portal response before modifying it.
- Never log, persist or transmit Microsoft tokens outside the WebView2 profile.
- Optional features must be best-effort and must never bring the stream down.
- Add unit tests for pure logic (URL validation, configuration parsing, header formatting, region selection).
- Provide Spanish, English and Brazilian Portuguese translations for user-facing strings. Write code comments and documentation in English.

## Commit and pull request messages

- Use the imperative mood, as in `Fix Remote Play wake retry`.
- Reference the issue when one exists, as in `Fix region cookie (#12)`.
- Describe the user-visible effect and the verification performed.

## Licensing

By contributing you agree that your changes are licensed under the [MIT license](LICENSE) of this repository.
