# DroidBridge

**Local-first file sharing across Android, iOS, Windows, macOS and Linux.**

DroidBridge (previously developed as DropBridge) is a cross-platform file transfer project designed around a shared Rust core and thin native interfaces. Its goal is to let devices exchange original files without a mandatory account or central cloud relay.

> **Development status:** Public QA preview. This repository contains the current product, including the Rust daemons, management UI and native platform shells. Published build receipts identify the exact commit and the scope of every test.

## Design

- Local-network transfer with explicit receiver consent and file integrity verification.
- Shared Rust transfer lifecycle, bounded streaming, cancellation and resource ownership.
- Native system sharing and protocol adapters where platform APIs and hardware allow.
- Browser guest transfer for compatible scenarios without installing an app on both devices.
- Five platform targets: Windows, macOS, Linux, Android and iOS.

## Upstream collaboration

- [owly](https://github.com/juhjuhx/owly) — Linux AWDL and AirDrop sans-I/O candidate.
- [nekodrop](https://github.com/juhjuhx/nekodrop) — Windows radio and external protocol backend candidate.
- [winawdl](https://github.com/juhjuhx/winawdl) — Windows radio and reusable components; per-file review.
- [luobodrop](https://github.com/juhjuhx/luobodrop) — Experimental MediaTek backend.
- [AirDrop-for-Everything](https://github.com/juhjuhx/AirDrop-for-Everything) — Rust AirDrop protocol and codecs candidate.
- [PairDrop](https://github.com/juhjuhx/PairDrop) — Guest browser reference.

The forks are independent upstream sources, not already integrated product features. See [upstream candidate pins](docs/upstream-candidates.json) and [integration and build plan](docs/cloud-build.md). Third-party licenses remain applicable; the root MIT license does not relicense upstream code.

## Builds and testing

[GitHub Actions](../../actions) builds the product on hosted runners. Open a completed run to download its artifacts, checksums and provenance. Published preview downloads, when available, are listed under [Releases](../../releases).

| Target | Workflow checks |
|---|---|
| iOS | Device and Simulator builds, XCFramework, Simulator install, launch, embedded runtime and screenshot. Device signing requires provisioning. |
| Windows x64 | Single-executable packaging and a smoke test of the included daemon. QA executable is unsigned. |
| macOS Universal | ARM64 and x86_64 slices, ad-hoc signature and a native startup/shutdown test on Apple Silicon. |
| Linux x64 and ARM64 | Native runnable package and Guest transfer smoke test on each architecture. |
| Android ARM64 | Debug APK, packaged AArch64 JNI and v2 signature using the CI debug certificate. |

Run results govern download availability. See the [cloud build guide](docs/cloud-build.md) for toolchain, signing and device-test limits.

## 繁體中文

DroidBridge 是跨五平台的本機檔案互傳工具，以 Rust 共用核心、原生平台介面與免安裝瀏覽器接收為主要設計。QA 下載、簽章及實測範圍以各次 Actions 回執為準。實體 AirDrop、Quick Share、Bluetooth 與跨設備互通分開驗收。

## License

Original repository-owned material is provided under [MIT](LICENSE). Third-party components retain their own [licenses and notices](THIRD_PARTY_NOTICES.md).
