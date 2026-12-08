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

## 雲端 QA 與下載

由 GitHub-hosted runners 驗證 6/6 個建置目標。
共同來源為 [建置提交 `087040bb40a8`](https://github.com/juhjuhx/DroidBridge/commit/087040bb40a8b536a90782d17759e640f7d5a33a)。

[QA Preview 與 SHA256SUMS](https://github.com/juhjuhx/DroidBridge/releases/tag/v0.1.0-qa.087040b) · [平台 QA](https://github.com/juhjuhx/DroidBridge/actions/runs/47971134066) · [iOS QA](https://github.com/juhjuhx/DroidBridge/actions/runs/47971134022)

| 目標 | 實際驗證與簽章 | Actions 產物 |
|---|---|---|
| iOS | 裝置與 ARM64 Simulator App、XCFramework。Simulator 已安裝、啟動、驗證內嵌 Rust 服務並截圖。真機 App 沒有裝置安裝簽章。 | [下載](https://github.com/juhjuhx/DroidBridge/actions/runs/47971134022/artifacts/16128748397) |
| Windows x64 | 未簽章單檔 EXE。核對內含 daemon 並驗證啟停與 Guest 落盤。23 項 Guest 測試通過。 | [下載](https://github.com/juhjuhx/DroidBridge/actions/runs/47971134066/artifacts/16127663680) |
| macOS Universal | ARM64 與 Intel 切片，ad-hoc 簽章。Apple Silicon daemon 啟停和 Guest 落盤通過。 | [下載](https://github.com/juhjuhx/DroidBridge/actions/runs/47971134066/artifacts/16128344191) |
| Linux x64 | 未簽章 tar.gz。原生 daemon 啟停和 Guest 落盤通過。 | [下載](https://github.com/juhjuhx/DroidBridge/actions/runs/47971134066/artifacts/16128780603) |
| Linux ARM64 | 未簽章 tar.gz。原生 daemon 啟停和 Guest 落盤通過。 | [下載](https://github.com/juhjuhx/DroidBridge/actions/runs/47971134066/artifacts/16128896071) |
| Android ARM64 | Debug APK、AArch64 JNI、APK v2 簽章。實際裝置執行另驗。 | [下載](https://github.com/juhjuhx/DroidBridge/actions/runs/47971134066/artifacts/16128047204) |

Windows 桌面互動、Intel Mac 實機、Android 與 iPhone 真機及原始跨設備互通矩陣各有獨立驗收。
建置條件與授權邊界見 [雲端建置指引](docs/cloud-build.md)。

進度追蹤 [Issue #1](https://github.com/juhjuhx/DroidBridge/issues/1)。

## 繁體中文

DroidBridge 是跨五平台的本機檔案互傳工具，以 Rust 共用核心、原生平台介面與免安裝瀏覽器接收為主要設計。QA 下載、簽章及實測範圍以各次 Actions 回執為準。實體 AirDrop、Quick Share、Bluetooth 與跨設備互通分開驗收。

## License

Original repository-owned material is provided under [MIT](LICENSE). Third-party components retain their own [licenses and notices](THIRD_PARTY_NOTICES.md).
