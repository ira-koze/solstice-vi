# Get help

[Setup guide](docs/SETUP.md) · [Troubleshooting & crashes](docs/troubleshooting-and-crashes.md) · [Controls & input](docs/controls-and-input.md) · [FAQ](docs/faq.md)

## Find the right place

| What happened? | Start here |
| --- | --- |
| First-time install, ReBAR check, FSR/DLSS setup, or `game_dir` config | [Setup guide](docs/SETUP.md) and `scripts/check-ready.ps1` |
| Crash, driver timeout (`0x887A0005` / `0x887A0006`), or startup exit code | [Troubleshooting & crashes](docs/troubleshooting-and-crashes.md) |
| Visual flicker, shadow shimmer, or frame-gen ghosting | Press **F11** in-game to capture a 12-frame forensics burst (`burst.json` + `jumpiness_heatmap.png`), then open a [Bug Report](https://github.com/ira-koze/solstice-vi/issues/new?template=bug_report.yml) |
| Sharing FPS, 1% lows, or hardware scaling numbers | Use the [Benchmark & Feedback form](https://github.com/ira-koze/solstice-vi/issues/new?template=benchmark_report.yml) |
| Suggesting an optimization, preset tweak, or Solstice Studio UI improvement | Open a [Feature / Feedback request](https://github.com/ira-koze/solstice-vi/issues/new?template=feature_request.yml) |
| Reporting a security vulnerability or unsafe behavior | [Report it privately](SECURITY.md#report-a-security-issue) |

## Before opening an issue

1. [Search existing issues](https://github.com/ira-koze/solstice-vi/issues?q=is%3Aissue) to see if your GPU, driver, or symptom is already tracked.
2. Run `darner.exe zip-logs` (or grab `play.log` and `burst.json` from your cache/logs folder) so we have concrete data instead of guesswork.
3. Include your exact **GPU + driver version**, **CPU + RAM**, **Windows build**, **Resizable BAR status**, **Solstice VI release tag**, and **active preset**.

**Never attach copyrighted game files**, `.rpf` archives, `render.pack`, decryption keys, or repack links. Scrub personal usernames or private paths from any log excerpt before posting.
