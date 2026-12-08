# Cloud build and integration

## Source import gate

Import the current DroidBridge / DropBridge product tree, not an earlier archive or a replacement upstream demo. Record the actual source digest and Git commit. Preserve the root MIT license for original material and all third-party licenses, notices and corresponding source obligations. Review tracked and staged files for private keys, tokens, personal paths, local settings, private logs, signing materials, generated binaries and unrelated history before public push. Keep public project documentation separate from private engineering receipts. Do not publish any local signing credentials.

## Upstream integration

Maintain the six forks as separate upstreams with immutable candidate pins. Reuse MIT protocol components after per-file and dependency review. Keep GPL radio/helper candidates separate pending distribution review; process separation alone does not waive GPL obligations. Do not combine incompatible license code or replace the existing Rust core with a fork. Preserve the original product's consent, integrity, cancellation and native resource ownership.

| 候選 | 本次雲端 QA 與產品邊界 |
|---|---|
| `owly` | Linux 帶入既有 Radio1 唯讀 Probe。AirDrop sans-I/O 候選維持獨立鎖定，待完成依賴與原生收發驗收。 |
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
