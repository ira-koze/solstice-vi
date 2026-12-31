# Safety and security

**Solstice VI is an independent open-source project.** It is not sponsored, endorsed, or supported by Rockstar Games, Take-Two Interactive, Microsoft, AMD, or NVIDIA. The software is experimental and provided as is under [GPL-3.0-or-later](LICENSE). Using it is your choice and at your own risk.

[Setup checklist](docs/SETUP.md) · [Troubleshooting](docs/troubleshooting-and-crashes.md) · [Report a security issue](#report-a-security-issue)

## Content & legal boundaries

- **Zero copyrighted game files:** This repository and its releases contain no game executables, `.rpf` archives, compiled retail shader packs (`render.pack`), decryption keys, or saves. You supply your own copy of the title.
- **Read-only retail directory:** Solstice VI and Solstice Studio never write to your supplied game directory. Settings, saves, logs, shader caches, and mods stay isolated in the runtime folder and cache directory.
- **Redistributable SDKs:** DirectX 12 Agility SDK, AMD FidelityFX (FSR), NVIDIA DLSS, and optional SDL3 remain under their respective vendor licenses (see [NOTICE.md](NOTICE.md)).

## Local launcher & privacy boundaries

- **Loopback only:** Solstice Studio binds strictly to `127.0.0.1` (never `0.0.0.0`). Sensitive mutation routes enforce loopback origin checks and safe path canonicalization.
- **Explorer folder allowlist:** `Solstice-Launcher.exe` restricts its native Explorer bridge (`openPath`) to five fixed directories (`runtime`, `saves`, `mods`, `captures`, `logs`) and refuses path traversal or non-`https://` external URLs.
- **Archive & mod extraction guards:** Mod Forge, RPF9 override installs, and Saves Vault reject zip-slip traversal, symlinks, drive-letter escapes, and out-of-bounds payloads.
- **Keep private files private:** Never upload saves, personal drive paths, API keys, crash dumps containing private memory, or copyrighted game files to public issues or pull requests.

## Report a security issue

If you discover a vulnerability in `Solstice-Launcher.exe`, Solstice Studio's local HTTP server, mod/archive extraction, multiplayer/relay code (`darner-mp*`), or memory safety in the native runtime, **do not post exploit details in a public issue**.

1. Contact [@ira-koze](https://github.com/ira-koze) privately (or use GitHub's private Security Advisory tab on `ira-koze/solstice-vi`).
2. Include the affected component, version/commit, expected behavior, and a minimal safe reproduction.
3. Strip personal usernames, local drive paths, tokens, and any copyrighted game data before sending.

For general installation, crash triage, or performance questions, see [Support](SUPPORT.md).

[Contributing](CONTRIBUTING.md) · [License](LICENSE) · [Upstream notices](NOTICE.md)
