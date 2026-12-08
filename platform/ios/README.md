# DropBridge iOS

Swift 殼層透過 C ABI 啟動 Rust runtime，WKWebView 連到本機管理介面。選檔與分享使用 iOS 原生介面。可從本機編譯的來源與階段輸出見 [建置說明](BUILD.md)。

目前尚無已驗證的 iOS binary、實機安裝或背景收件結果。區網存取、Bonjour、簽章及多播 entitlement 均須在對應系統及授權環境驗證。
