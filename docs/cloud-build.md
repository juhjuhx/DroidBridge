# Cloud build and integration

## Source import gate

Import the current DroidBridge / DropBridge product tree, not an earlier archive or a replacement upstream demo. Record the actual source digest and Git commit. Preserve the root MIT license for original material and all third-party licenses, notices and corresponding source obligations. Review tracked and staged files for private keys, tokens, personal paths, local settings, private logs, signing materials, generated binaries and unrelated history before public push. Keep public project documentation separate from private engineering receipts. Do not publish any local signing credentials.

## Upstream integration

Maintain the six forks as separate upstreams with immutable candidate pins. Reuse MIT protocol components after per-file and dependency review. Keep GPL radio/helper candidates separate pending distribution review; process separation alone does not waive GPL obligations. Do not combine incompatible license code or replace the existing Rust core with a fork. Preserve the original product's consent, integrity, cancellation and native resource ownership.

| 候選 | 本次雲端 QA 與產品邊界 |
|---|---|
| `owly` | Linux 帶入既有 Radio1 唯讀 Probe。AirDrop sans-I/O 核心由選配功能 `airdrop` 接入，實體收發待驗。 |
| `nekodrop` | Windows Radio IPC 的候選。QA 使用現有 Win32／WinRT 路徑，獨立保留上游 GPL 授權。 |
| `winawdl` | Windows radio 元件候選。根目錄 MIT 授權與個別元件授權須分開確認。 |
| `luobodrop` | MT7922 實驗候選。正式後端需個別驅動與硬體驗收。 |
| `AirDrop-for-Everything` | MIT AirDrop 協議與 codec 參考。保留既有 Rust core 與接收權限契約。 |
| `PairDrop` | GPL 瀏覽器路徑參考。QA 使用 DropBridge 本身的 Guest 與 tus 實作。 |

候選來源與完整 Git 提交見 [upstream-candidates.json](upstream-candidates.json)。

## CI priorities

1. iOS on a standard hosted macOS runner: inspect actual build scripts; use official SDKs, Rust static library, XCFramework, XcodeGen and Xcode. Build an iPhoneOS app and a Simulator app independently or together as supported. Boot an available iPhone simulator, install the produced app, launch it, confirm the process remains alive and record logs. Upload both archives, XCFramework, source/commit identifiers and SHA256. Label the device build unsigned. Only build a signed IPA when authorized signing credentials and provisioning are available.
2. Rust checks on Linux/macOS/Windows, locked dependencies; then native packaging for Windows x64, macOS Universal, Linux x64/ARM64 and Android ARM64 using the imported project's actual commands. Upload outputs with source identity, hashes and build profile. Verify runtime smoke tests where supported.
3. Keep hardware-dependent AWDL, Bluetooth, Quick Share, Wi-Fi and physical iOS tests distinct from hosted-runner tests. CI success does not prove physical interoperability.

Use normal GitHub hosted runners and narrow path triggers, with timeouts and cancellation of obsolete runs. No paid runners or public secrets. On source import, repair actual CI failures and verify Actions run IDs, logs and artifacts. No empty app, placeholder library, skipped failure or unrelated upstream demo may count as DroidBridge.

## Rebuild and verify

The public tree retains the LocalSend pin and the checksummed patch set. Run `sh scripts/fetch-upstream.sh` before using Cargo in a fresh checkout. Quick Share is an optional GPL-3.0-only integration and is outside the default QA build. No standalone radio driver or upstream product fork is bundled.

The workflows use Rust 1.97.1 and locked Rust dependencies. Android uses AGP 8.6.1, Gradle 8.9, JDK 17, SDK 35, NDK 28.2.13676358 and cargo-ndk 4.1.2. iOS checks Xcode and the installed SDKs and uses a SHA256-pinned XcodeGen 2.44.1 release. Platform jobs record actual tool and source identities. A repository owner can dispatch either workflow. A source push on `cloud-qa/**` also starts verification.

Each successful package action publishes `ARTIFACT_PROVENANCE.json`, `SHA256SUMS.txt`, signing information and the relevant runtime or static evidence. For two packages to be treated as same-source, compare both commit and source tree hash. Windows smoke runs the actual embedded daemon and does not validate desktop UI interaction. The macOS job exercises Apple Silicon and inspects Intel slices. The Android QA key is runner-generated. An existing installation signed with a different key will need a separate authorized test environment. The iPhoneOS package is unsigned and cannot be installed directly. Physical device and native wireless interoperability remain separate from hosted QA.

## iOS IPA 與簽章

XcodeGen 與 Rust 的最低版本共用 `platform/ios/project.yml` 的 16.0。CI 檢查兩種 SDK 的 App、靜態庫與 SHA256 組合語言物件，結果記錄在 `IOS_MINIMUM.txt`。

`sh scripts/build-ios.sh both app` 在 Xcode runner 產出裝置 App ZIP、Simulator App ZIP、XCFramework 與 `DropBridge-iphoneos-unsigned.ipa`。IPA 的 `Payload/DropBridge.app` 與同一批裝置 App ZIP 使用同一份執行檔及 Info.plist。此封裝供合法簽章作業使用，尚無可安裝到 iPhone 的簽章或 provisioning profile。

Development Signed IPA 由 Xcode archive 使用受授權團隊及開發憑證匯出，註冊裝置及 Developer Mode 依 Apple 流程設定。Distribution Signed IPA 依受授權的 TestFlight、App Store 或註冊裝置散布方式，由 Xcode archive 選用對應 distribution provisioning 匯出。兩者應各自保留簽章、隔離受保護的 GitHub Secrets，以及匯出日誌。現行預覽建置提供未簽章產物與 Simulator 產物。[Xcode 裝置散布](https://developer.apple.com/documentation/xcode/distributing-apps-to-your-development-devices) · [Xcode 選擇散布方式](https://developer.apple.com/documentation/xcode/distributing-your-app-for-beta-testing-and-releases)

## Android QA 原位升級

所有 APK 保留 `com.dropbridge.app`。QA 版本更新時遞增 `versionCode`。`sh scripts/build-android.sh x86_64 upgrade-pair` 使用同一份 JNI 建置與同一把 CI debug 金鑰，產出 `versionCode` 1 的測試基準和目前 APK。API 35 測試驗證同簽章後安裝基準版、Guest 收件、以 `adb install -r` 升級和比對升級前後的實際檔案。

只有在 `main` 手動觸發平台 workflow 才會使用受保護的 `android-qa` 環境。CI 以 workflow run number 加 2 設定版本，同一次重跑沿用相同版本。簽章步驟使用 `ANDROID_QA_P12_BASE64` 和 `ANDROID_QA_PASSWORD`，逐一驗證憑證 SHA256 為 `f58a71d6727c55a7910cb54903bf6332a23b77bc2de341691c0745914f1b4148`。這是測試簽章。分支建置沿用臨時 debug 金鑰。

提供 `previous_android_run` 時，測試會驗證同倉庫前次成功 main 建置的 commit、APK SHA256 與憑證。模擬器先安裝基準版收件，再依序原位更新至前版和本版，各次啟動確認收件內容。不同簽章版本無法直接升級，請保留原始資料。此流程不移除應用程式或清除儲存空間。

平台驗收可透過 workflow dispatch 選擇 `android` 或 `android-emulator`。iOS 專項使用 `ios.yml`。共用 Rust 協議變動及 release candidate 依影響範圍執行相關的全平台矩陣。單平台回執各自記錄其建置提交。
