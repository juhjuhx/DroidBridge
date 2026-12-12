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

- [owly](https://github.com/juhjuhx/owly) — Linux radio reference and opt-in AirDrop sans-I/O codec.
- [nekodrop](https://github.com/juhjuhx/nekodrop) — Windows radio and external protocol backend candidate.
- [winawdl](https://github.com/juhjuhx/winawdl) — Windows radio and reusable components; per-file review.
- [luobodrop](https://github.com/juhjuhx/luobodrop) — Experimental MediaTek backend.
- [AirDrop-for-Everything](https://github.com/juhjuhx/AirDrop-for-Everything) — Rust AirDrop protocol and codecs candidate.
- [PairDrop](https://github.com/juhjuhx/PairDrop) — Guest browser reference.

The forks are independent upstream sources, not already integrated product features. See [upstream candidate pins](docs/upstream-candidates.json) and [integration and build plan](docs/cloud-build.md). Third-party licenses remain applicable; the root MIT license does not relicense upstream code.

## 雲端 QA 與下載

五平台六個建置目標使用同一份來源。建置提交為 `f52dbfd43b4e`，來源樹 SHA256 為 `0e3f449d3285d29c39d668b66ea2360522bd218cbddf1e64f46e054a72de3339`。[建置提交](https://github.com/juhjuhx/DroidBridge/commit/f52dbfd43b4ef402f4278b317b0a79dd1bd4a149) · [iOS 驗證](https://github.com/juhjuhx/DroidBridge/actions/runs/49000917579) · [其他平台驗證](https://github.com/juhjuhx/DroidBridge/actions/runs/49001173988)

| 目標 | 實際驗證與簽章 | Actions 產物 |
|---|---|---|
| iOS | 最低 iOS 16.0。裝置 ARM64 App、未簽章 IPA、ARM64 Simulator App、XCFramework。Simulator 驗證內嵌 Rust、直向 402×874 pt、橫向 874×402 pt 與無障礙文字尺寸。裝置 IPA 需合法簽章才能安裝。 | [下載](https://github.com/juhjuhx/DroidBridge/actions/runs/49000917579/artifacts/16628578642) |
| Windows x64 | 未簽章單檔 EXE。內嵌 daemon 啟停、Guest 落盤及未完成資料清理已驗。 | [下載](https://github.com/juhjuhx/DroidBridge/actions/runs/49001173988/artifacts/16628662268) |
| macOS Universal | ARM64 與 Intel 切片，ad-hoc 簽章。Apple Silicon daemon 啟停、Guest 落盤及暫存回收已驗。 | [下載](https://github.com/juhjuhx/DroidBridge/actions/runs/49001173988/artifacts/16628229222) |
| Linux x64 | 未簽章 tar.gz。原生 daemon 啟停、Guest 落盤及暫存回收已驗。 | [下載](https://github.com/juhjuhx/DroidBridge/actions/runs/49001173988/artifacts/16627543816) |
| Linux ARM64 | 未簽章 tar.gz。原生 daemon 啟停、Guest 落盤及暫存回收已驗。 | [下載](https://github.com/juhjuhx/DroidBridge/actions/runs/49001173988/artifacts/16627364452) |
| Android ARM64 | 固定 QA 簽章 Debug APK，版本 12、AArch64 JNI、APK v2 簽章。ARM64 真機待驗。 | [下載](https://github.com/juhjuhx/DroidBridge/actions/runs/49001173988/artifacts/16628710319) |
| Android API 35 x86_64 | 模擬器驗證同簽章 `versionCode` 1 → 11 → 12 原位升級與收件保留、JNI/WebView、背景恢復、Guest 收件與取消、系統 Sharesheet、SAF 匯出內容逐位元組比對。 | [測試回執](https://github.com/juhjuhx/DroidBridge/actions/runs/49001173988/artifacts/16627334812) |

Android QA 憑證 SHA256 為 `f58a71d6727c55a7910cb54903bf6332a23b77bc2de341691c0745914f1b4148`。舊臨時憑證版本無法直接升級。請先保留收件資料。

[Owly 單檔收發測試](https://github.com/juhjuhx/DroidBridge/actions/runs/49000660806) 涵蓋程序內串流、同意與回收，預設 QA 產物未啟用此選配功能。

Windows 桌面互動、Intel Mac、Android 與 iPhone 真機、原生無線協議另行驗收。原始 75 項實體互通目前為 0 PASS、2 PARTIAL、73 NOT_RUN。 [R02 互通矩陣](docs/05_QA/interop.csv) · [簽章與雲端建置](docs/cloud-build.md) · [Issue #1](https://github.com/juhjuhx/DroidBridge/issues/1)

## 繁體中文

DroidBridge 是跨五平台的本機檔案互傳工具，以 Rust 共用核心、原生平台介面與免安裝瀏覽器接收為主要設計。QA 下載、簽章及實測範圍以各次 Actions 回執為準。實體 AirDrop、Quick Share、Bluetooth 與跨設備互通分開驗收。

## License

Original repository-owned material is provided under [MIT](LICENSE). Third-party components retain their own [licenses and notices](THIRD_PARTY_NOTICES.md).
