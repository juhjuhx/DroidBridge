# DropBridge Windows x64

雙擊 `DropBridge.exe` 啟動，預設瀏覽器會打開本機管理頁。啟動器在 `%APPDATA%\DropBridge\bin` 驗證並保存內嵌的執行檔。從管理頁「設定 → 結束 DropBridge」正常退出。

## 系統分享

在待傳清單選擇檔案後按「系統分享」，再於 Windows 分享視窗選擇接收方。系統分享需要 Windows 10 2004（組建 19041）或更新版本提供的取消事件。缺少該事件時，操作會回報此功能的版本需求。DropBridge 以唯讀檔案提供給系統，並在確認系統交接時顯示 `SYSTEM_HANDOFF / UNKNOWN_OUTCOME`。實際落盤由對端核對。

Windows 原機仍須驗證開窗、Unicode 單檔與多檔、取消、分享中退出、實際收件及正常重啟。既有啟動與 LocalSend 驗收入口為 `standalone/驗證啟動.ps1`。

MS-CDP 原生探索、接收及傳輸回執維持獨立待驗。Quick Share 需要相容對端。AWDL 仍在研究範圍。LocalSend 與 Browser Guest 由共用 Runtime 提供。
