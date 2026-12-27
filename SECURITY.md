# Security Policy — Preseter Accelerator (Ускоритель Пресетер)

## Security Architecture

**Preseter Accelerator** is intentionally open source so any user or security auditor can inspect every line of code executed on their machine:

1. **Loopback-only HTTP binding:** listens strictly on `127.0.0.1` (`17845..17849`), never `0.0.0.0`.
2. **Origin allowlist & CORS/PNA enforcement:** only `https://preseter.ru`, `https://www.preseter.ru`, and local development origins (`http://localhost:5173`, `http://127.0.0.1:5173`) are allowed. All other origins receive `403 Forbidden`.
3. **Token authentication before body parsing:** every endpoint except `GET /v1/health` and `POST /v1/pair` requires the per-device 256-bit `X-Preseter-Agent-Token` verified in constant time inside the auth middleware before any request body is parsed.
4. **Domain allowlist for model downloads:** weights can only be downloaded over HTTPS from `preseter.ru`, `huggingface.co`, `*.hf.co`, `hf-mirror.com`, or user-configured HTTPS mirrors.
5. **Path traversal & system directory protection:** model keys, repo IDs, relative ONNX paths, and `modelsDir` are strictly validated (`C:\Windows`, `Program Files`, etc. are blocked).
6. **Zero telemetry & local-only image processing:** your photos never leave your computer. The only outbound HTTPS calls are explicit model downloads and an optional version check against `https://preseter.ru/downloads/preseter-accelerator-latest.json`.
7. **Server-signed entitlement lease (`X-Preseter-Lease`):** inference jobs (`POST /v1/jobs`) verify a short-lived Ed25519-signed lease issued by `preseter.ru` using an embedded public key.
8. **Isolated inference worker:** ONNX Runtime runs in a dedicated child process (`--worker --runtime onnx`) that automatically terminates after 15 seconds of inactivity to release 100% of VRAM and RAM.

## Code Signing Policy

- **Build provenance:** Release binaries (`preseter-accelerator.exe` and `PreseterAcceleratorSetup.exe`) are built strictly on GitHub-hosted `windows-latest` runners via `.github/workflows/release.yml` directly from tagged commits in `https://github.com/preseter-ru/preseter-accelerator`. Local developer builds are never submitted for release signing.
- **Team roles & access control:** Repository maintainers (`@preseter-ru`) act as Committers, Reviewers, and Approvers with mandatory two-factor authentication (2FA) enabled on GitHub and signing accounts.
- **Privacy:** This program does not transfer any user images, documents, or telemetry to external servers. All image processing runs locally on `127.0.0.1`.
- **Code signing certificate:** Official release artifacts are intended to be signed through SignPath.io using a SignPath Foundation open-source code signing certificate once approved.

## Reporting a Vulnerability

If you discover a security vulnerability in Preseter Accelerator, please do **not** open a public issue. Instead, report it privately via:

- **GitHub Security Advisories:** use the "Report a vulnerability" button in the Security tab of this repository, or
- **Email:** `info@preseter.ru` with subject `[Security] Preseter Accelerator`.

We aim to acknowledge reports within 48 hours and publish a fix promptly.
