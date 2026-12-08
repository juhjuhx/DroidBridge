# Cloud build and integration

## Source import gate

Import the current DroidBridge / DropBridge product tree, not an earlier archive or a replacement upstream demo. Record the actual source digest and Git commit. Preserve the root MIT license for original material and all third-party licenses, notices and corresponding source obligations. Review tracked and staged files for private keys, tokens, personal paths, local settings, private logs, signing materials, generated binaries and unrelated history before public push. Keep public project documentation separate from private engineering receipts. Do not publish any local signing credentials.

## Upstream integration

Maintain the six forks as separate upstreams with immutable candidate pins. Reuse MIT protocol components after per-file and dependency review. Keep GPL radio/helper candidates separate pending distribution review; process separation alone does not waive GPL obligations. Do not combine incompatible license code or replace the existing Rust core with a fork. Preserve the original product's consent, integrity, cancellation and native resource ownership.

## CI priorities

1. iOS on a standard hosted macOS runner: inspect actual build scripts; use official SDKs, Rust static library, XCFramework, XcodeGen and Xcode. Build an iPhoneOS app and a Simulator app independently or together as supported. Boot an available iPhone simulator, install the produced app, launch it, confirm the process remains alive and record logs. Upload both archives, XCFramework, source/commit identifiers and SHA256. Label the device build unsigned. Only build a signed IPA when authorized signing credentials and provisioning are available.
2. Rust checks on Linux/macOS/Windows, locked dependencies; then native packaging for Windows x64, macOS Universal, Linux x64/ARM64 and Android ARM64 using the imported project's actual commands. Upload outputs with source identity, hashes and build profile. Verify runtime smoke tests where supported.
3. Keep hardware-dependent AWDL, Bluetooth, Quick Share, Wi-Fi and physical iOS tests distinct from hosted-runner tests. CI success does not prove physical interoperability.

Use normal GitHub hosted runners and narrow path triggers, with timeouts and cancellation of obsolete runs. No paid runners or public secrets. On source import, repair actual CI failures and verify Actions run IDs, logs and artifacts. No empty app, placeholder library, skipped failure or unrelated upstream demo may count as DroidBridge.
