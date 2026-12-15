# DroidBridge
**Local-first file sharing across Android, iOS, Windows, macOS and Linux.**

DroidBridge (formerly DropBridge) is a Rust-powered file transfer project for sharing original files between nearby devices. The application is designed around a shared transfer core, a small WebUI and native platform interfaces. It does not require a central account or a mandatory cloud relay for local transfers.

[Releases](https://github.com/juhjuhx/DroidBridge/releases) · [Development PR](https://github.com/juhjuhx/DroidBridge/pull/3) · [Build evidence](https://github.com/juhjuhx/DroidBridge/actions) · [Interop matrix](https://github.com/juhjuhx/DroidBridge/blob/8d69c425928f178e77e5ee2e67b82e2ae7ddb853/docs/05_QA/interop.csv)

> Public QA preview. Physical interoperability, platform signing and native wireless protocols are still under validation. The current development candidate is not a stable release. Check the release notes for supported installation and test scope.

## What it does

- LocalSend-compatible LAN discovery and file transfer with receiver consent; verified endpoint readiness, explicit device selection and streaming.
- Shared transfer jobs, cancellation, source ownership and bounded resource cleanup.
- Browser Guest upload/download for compatible scenarios; no app required on the guest side when the network and invitation permit.
- Native file picking, sharing and receive/export integration where platform APIs permit. System handoff may not provide remote delivery confirmation.
- Optional protocol adapters and radio experiments remain distinct from the default QA package.

## Platform evidence

| Platform | Current development QA scope | Limitations |
|---|---|---|
| Android ARM64 | APK, AArch64 JNI, v2 signature CI | Ephemeral debug signer on development branch; physical device pending |
| Android x86_64 | API 35 emulator; same-signer update, JNI/WebView, Guest, SAF and native share | Emulator only; not ARM64 device proof |
| macOS | Universal app, ARM64 hosted runtime, Intel slice inspection, ad-hoc signing | Intel runtime, notarization and physical interoperability pending |
| Windows x64 | Unsigned standalone EXE and embedded daemon runtime | Desktop interaction and native wireless interop pending |
| Linux x64 / ARM64 | Native package and hosted daemon/Guest runtime | Physical radio/peer integration pending |
| iOS | iOS 16+ device app and IPA packaging, simulator geometry/runtime, XCFramework | Device IPA unsigned; requires valid signing/provisioning, not directly installable |

Historical evidence for development commit [8d69c425](https://github.com/juhjuhx/DroidBridge/commit/8d69c425928f178e77e5ee2e67b82e2ae7ddb853): [platform QA](https://github.com/juhjuhx/DroidBridge/actions/runs/49546006312), [Android emulator recovery](https://github.com/juhjuhx/DroidBridge/actions/runs/49550650448), [iOS](https://github.com/juhjuhx/DroidBridge/actions/runs/49546010391), [discovery/storage](https://github.com/juhjuhx/DroidBridge/actions/runs/49543991077). Seven hosted targets accumulated across these runs; initial all-platform run retained an emulator infrastructure failure. [Independent artifact audit](https://github.com/juhjuhx/DroidBridge/blob/fac421cd047c98ff7ca30435539f6804e5ab8d8a/.ptc/continuations/DROIDBRIDGE-V45-PR3/r11/artifact-audit/artifact-byte-receipt-v2.json) verified seven ZIPs and declared payloads, not independent source recomputation or platform signer validation. Physical matrix: 0 PASS, 2 PARTIAL, 73 NOT_RUN at that baseline. Later release evidence supersedes this historical section only when explicitly recorded.

## Downloads and installation

Use the [published GitHub Releases](https://github.com/juhjuhx/DroidBridge/releases) for available QA previews. Read each release's own source commit, hashes and limitations. Historical releases are not automatically the newest development candidate. The current branch APK uses a temporary CI certificate and cannot upgrade a differently signed installation in place. Preserve existing received data; do not uninstall or clear data to bypass signer mismatch. iOS device IPA requires authorized signing. Do not bypass OS trust warnings or install untrusted binaries. Developer packages and platform instructions: [cloud build](https://github.com/juhjuhx/DroidBridge/blob/8d69c425928f178e77e5ee2e67b82e2ae7ddb853/docs/cloud-build.md).

## Architecture

```mermaid
flowchart LR
  UI[WebUI / native shells] --> API[Loopback API / SSE / JNI / C ABI]
  API --> D[bridge-daemon]
  D --> C[bridge-core]
  D --> A[bridge-adapters]
  D --> P[bridge-platform]
  A --> C
  A --> P
  P --> OS[Native OS APIs]
```

The shared Rust core owns endpoint identity, sessions, source leases and transfer state. The daemon coordinates protocol adapters and exposes local management APIs. Native shells own platform permissions, picking and system sharing. Discovery does not by itself imply permission to send. See [contract](https://github.com/juhjuhx/DroidBridge/blob/8d69c425928f178e77e5ee2e67b82e2ae7ddb853/CONTRACT.md).

## Protocol scope and upstream collaboration

LocalSend is the pinned baseline. Guest uses this project's own implementation. Quick Share and Owly AirDrop codec are optional integrations; actual official counterpart interoperability and hardware readiness are separate gates. Windows Nearby Sharing, radio drivers and experimental backends remain capability-dependent research or candidates. Upstream forks: [owly](https://github.com/juhjuhx/owly), [nekodrop](https://github.com/juhjuhx/nekodrop), [winawdl](https://github.com/juhjuhx/winawdl), [luobodrop](https://github.com/juhjuhx/luobodrop), [AirDrop-for-Everything](https://github.com/juhjuhx/AirDrop-for-Everything), [PairDrop](https://github.com/juhjuhx/PairDrop). See [pins](https://github.com/juhjuhx/DroidBridge/blob/8d69c425928f178e77e5ee2e67b82e2ae7ddb853/docs/upstream-candidates.json) and [adoption status](https://github.com/juhjuhx/DroidBridge/blob/8d69c425928f178e77e5ee2e67b82e2ae7ddb853/docs/cloud-build.md). Upstream availability does not guarantee product support.

## Build and contribute

Clone the repository, use pinned dependencies and platform-specific toolchains, and run `sh scripts/fetch-upstream.sh` before the Cargo build. The existing GitHub Actions workflows produce per-platform packages and scoped QA receipts. See [build instructions](https://github.com/juhjuhx/DroidBridge/blob/8d69c425928f178e77e5ee2e67b82e2ae7ddb853/docs/cloud-build.md), [product contract](https://github.com/juhjuhx/DroidBridge/blob/8d69c425928f178e77e5ee2e67b82e2ae7ddb853/CONTRACT.md) and [Issue #1](https://github.com/juhjuhx/DroidBridge/issues/1) for actual evidence. Keep private device data and credentials out of issues. Report source SHA, platform, steps, expected and actual behavior.

## 繁體中文

DroidBridge 是以 Rust 共用核心為基礎的跨平台本機檔案互傳工具，目標是讓 Android、iOS、Windows、macOS 與 Linux 在相容的網路與權限條件下直接交換原始檔案。支援範圍以實際版本回執為準。LocalSend、瀏覽器訪客模式及原生分享的能力各自驗證；AirDrop、AWDL、Quick Share 與其他原生無線協議仍須對應硬體與實體對端測試。目前提供 QA 預覽，尚未完成正式產品驗收。

## License

Original repository-owned material is MIT licensed. Third-party code retains its own licenses and notices: [LICENSE](https://github.com/juhjuhx/DroidBridge/blob/8d69c425928f178e77e5ee2e67b82e2ae7ddb853/LICENSE), [THIRD_PARTY_NOTICES](https://github.com/juhjuhx/DroidBridge/blob/8d69c425928f178e77e5ee2e67b82e2ae7ddb853/THIRD_PARTY_NOTICES.md).
