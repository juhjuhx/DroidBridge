# DropBridge macOS

桌面版使用 App bundle 內的 launcher 啟動 Rust daemon，以系統瀏覽器開啟只綁定 loopback 的管理頁。原生選檔與資料夾選取使用 AppKit NSOpenPanel。選取的來源交由共用 SourceRegistry 管理。

系統分享使用 NSSharingService 的 AirDrop 服務。helper 先檢查服務能否處理所選檔案，並區分使用者取消、服務無法使用及分享回呼。成功交接後，遠端收件結果仍是 UNKNOWN_OUTCOME。

使用 `sh scripts/build-mac.sh` 建置本機架構。設定 `DROPBRIDGE_BUILD_PROFILE=debug` 可產生除錯版，`DROPBRIDGE_OUTPUT_DIR` 指定產物目錄。Universal 封裝入口為 `scripts/build-mac-universal.sh`。Intel 原機、實體 AirDrop 收件、Developer ID 與 notarization 仍待驗證。
