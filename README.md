# DroidBridge

**Local-first file sharing across Android, iOS, Windows, macOS and Linux.**

DroidBridge (previously developed as DropBridge) is a cross-platform file transfer project designed around a shared Rust core and thin native interfaces. Its goal is to let devices exchange original files without a mandatory account or central cloud relay.

> **Development status:** Public repository bootstrap. The existing product source has not yet been imported into this repository. Platform support, interoperability and downloadable builds are not yet verified here.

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

[GitHub Actions](https://github.com/juhjuhx/DroidBridge/actions) is the planned build and test center. The priority is an iOS Simulator app that builds, installs and launches on a hosted macOS runner, plus a clearly labeled unsigned iPhoneOS build. A device-installable IPA requires legitimate Apple signing and provisioning.

Desktop and Android artifacts will follow the imported project's actual build entry points. An artifact is downloadable only after its workflow succeeds. No physical-device or native-radio interoperability is claimed from CI alone.

## 繁體中文

DroidBridge 目標為跨五平台的本地檔案互傳工具，以 Rust 共用核心、原生平台整合與免安裝瀏覽器接收為主要設計。現階段正在匯入既有專案與建立 GitHub CI；實際下載及支援狀態以成功建置與測試證據為準。

## License

Original repository-owned material is provided under [MIT](LICENSE). Third-party components retain their own licenses and notices.
