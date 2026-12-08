# Android 原生端

DropBridgeActivity 啟動 Rust runtime、顯示管理 WebUI，並接收 ACTION_SEND 與 ACTION_SEND_MULTIPLE。TransferService 持有 runtime。WebView 的一般選檔走 WebUI staging；外部分享與資料夾匯入共用 NativeStage。

點選「選取資料夾」，在 Android 系統選擇器授予目錄讀取權限。匯入期間可點「取消資料夾匯入」。DocumentsContract 直接查詢各層的文件 ID、名稱與 MIME，每個目錄一次 children 查詢。每個檔案由已授權的 provider 開啟一次，依序寫入 ZIP 與 Rust staging。ZIP 完成並取得 sourceId 後，WebUI 才會收到 source_staged。取消或讀取失敗時，殘留的 staging 由 stageAbort 回收。

ZIP 內路徑從所選目錄的子項目開始，保留 Unicode、空資料夾與零位元組檔案。影音、圖像與 ZIP 使用 DEFLATE level 0，可在單次讀取中寫出長度及 CRC 未知的 entry；其他檔使用 BEST_SPEED。匯入只需要這次選取的 URI grant。

Android API 35 的 Kotlin、Java 編譯以及主機端 ZIP、Rust staging 驗證紀錄見 docs/05_QA/evidence/p1。實機授權、雲端 provider 取消、通知與跨機收發仍待驗證。

Android SAF 文件：[共用儲存空間中的文件](https://developer.android.com/training/data-storage/shared/documents-files)、[ContentResolver](https://developer.android.com/reference/android/content/ContentResolver)。

## Android QA 升級

應用 ID 保持 `com.dropbridge.app`。可交付 APK 的 `versionCode` 隨版本遞增，目前為 `2`。原位升級需要相同的應用 ID 與相容簽章。兩個使用不同 CI Debug 憑證的 APK 必須視為各自的 QA 安裝來源。[Android App 簽章](https://developer.android.com/studio/publish/app-signing) · [Android 版本設定](https://developer.android.com/studio/publish/versioning)

`Hosted platform QA` 的 `platform=android` 同時驗證 ARM64 APK 與 API 35 x86_64 Emulator。Emulator 在同一個 runner 使用同一 Debug signer 產出版本 `1` 及 `2`，核對憑證後，以 `adb install -r` 實際升級並讀回原先收到的檔案。版本 `1` 的 x86_64 APK 是升級測試基線。同一組測試保留 JNI、WebView、接收、匯出與原生分享的實際結果，ARM64 裝置另驗。

固定 QA 簽章需要明確核准的獨立 keystore。Gradle 接受 `DROPBRIDGE_QA_KEYSTORE`、`DROPBRIDGE_QA_STORE_PASSWORD`、`DROPBRIDGE_QA_KEY_ALIAS`、`DROPBRIDGE_QA_KEY_PASSWORD` 四項完整設定。建置腳本另以 `DROPBRIDGE_QA_SIGNER_SHA256` 強制比對已核准的憑證指紋。核准後，使用具審核保護的 GitHub Environment Secrets，僅在該 job 暫存 keystore。現有 CI Debug 金鑰限該次 runner，同一簽章測試對使用其他憑證的舊版沒有升級承諾。
