# Security policy

## Supported versions

Nifelheim Core is pre-release software (version 0.0.x, unstable API). Security fixes are made on the `main` branch and in the latest tagged release only.

| Version | Supported |
| --- | --- |
| `main` | yes |
| latest release tag | yes |
| older tags | no |

## Reporting a vulnerability

Please report vulnerabilities privately through GitHub Security Advisories: open the **Security** tab of this repository and choose **Report a vulnerability**. Do not open a public issue or pull request for a suspected vulnerability.

Please include the affected version or commit, a description of the impact, and the smallest input or steps that reproduce it. Do not attach real manuscripts, voice recordings or other private material; a synthetic reproduction is enough.

You can expect an acknowledgement within a few days. Fixes are prepared in a private advisory and published together with the advisory.

## Scope

In scope:

- The local HTTP/REST gateway (`nifelheim serve --rest`): authentication, loopback and `Host` checks, rate limiting, request size limits, multipart upload handling.
- The MCP server (stdio and HTTP): tool inputs, the lock on approved audiobook parts, agent restrictions.
- Parsing of untrusted input: ONML (XML), EPUB archives, Typst manuscripts (including the sandboxed evaluation mode), Markdown, HTML and DOCX import, WAV and other audio import.
- Model downloads and hash verification: manifest handling, resumable downloads, SHA-256 checks, the Hugging Face cache import.
- Path handling: traversal, symlinks, allowed roots, the data directory and its lock, staging directories.
- Worker isolation: the worker protocol over stdin/stdout and the environment the worker starts with.

Out of scope:

- Vulnerabilities in third-party dependencies that are not reachable from Nifelheim; report those upstream. Advisories that do affect this repository are tracked in [docs/supply-chain.md](docs/supply-chain.md).
- Vulnerabilities in the models themselves, or in `ffmpeg`, `whisper.cpp` or `typst` as external programs.
- Attacks that require control of the local user account or of the data directory.
- Misuse of voice cloning. See [docs/privacy-and-rights.md](docs/privacy-and-rights.md) for the rights model.
