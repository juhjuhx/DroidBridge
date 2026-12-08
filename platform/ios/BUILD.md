# iOS 組建

從 workspace 根目錄執行。使用具有所選 SDK 的完整 Xcode、Rust 及本機原始碼所需的 Cargo 依賴。若 Xcode 安裝於其他位置，可對該指令指定 DEVELOPER_DIR。裝置與模擬器各自檢查 SDK；單一目標可獨立建置。

| 交付 | 指令 |
|---|---|
| I1 裝置 Rust 靜態庫 | sh scripts/build-ios.sh device lib |
| I2 裝置與本機模擬器 XCFramework | sh scripts/build-ios.sh both framework |
| I3 未簽章裝置 App | sh scripts/build-ios.sh device app |
| I3 模擬器 App | sh scripts/build-ios.sh simulator app |

App 階段需要 XcodeGen。預設輸出在 artifacts/recovery/ios，可用 DROPBRIDGE_OUTPUT_DIR 指定絕對路徑。各 Rust slice 目錄含靜態庫、來源摘要及檔案 SHA256，XCFramework 與 unsigned App 各自封裝為 ZIP。可用 sh scripts/build-ios.sh auto app 針對目前可用 SDK 建置。

I4 模擬器驗證時，將 simulator App ZIP 解壓，以 xcrun simctl install booted 安裝到相容且已啟動的 simulator，再以 xcrun simctl launch booted local.dropbridge.DropBridge 啟動。實機安裝另需在 Xcode 配置合法 Team、簽章與 provisioning。模擬器、未簽章裝置 App 及可安裝 IPA 分別記錄。
