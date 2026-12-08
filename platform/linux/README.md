# DropBridge Linux

解開符合處理器架構的壓縮檔，執行同目錄的 `./start-dropbridge.sh`。桌面環境需要 curl、util-linux 的 flock，以及 xdg-utils 的 xdg-open。啟動器會開啟預設瀏覽器。再次執行會回到執行中的服務，從管理頁「設定 → 結束 DropBridge」可退出。

若要使用桌面選單，將 bridge-daemon 和 start-dropbridge.sh 安裝在同一個 PATH 目錄，再將 dropbridge.desktop 安裝至 ~/.local/share/applications/。接收檔案位於 `${XDG_DATA_HOME:-$HOME/.local/share}/DropBridge/received`。需要無桌面執行時，使用 `./bridge-daemon serve --port 0`，管理網址保存在同層 runtime 目錄內的 management-url.txt。

在 Linux 原始碼工作樹執行 `sh scripts/build-linux.sh` 可建置本機架構。兩種架構分別為 x86_64-unknown-linux-gnu 與 aarch64-unknown-linux-gnu；交叉建置需先配置相應 Rust target、C 編譯器及連結器。

## AirDrop 無線能力診斷

執行 `./bridge-daemon doctor` 可查詢已在 system D-Bus 上運作的 Owly 服務。這項診斷最多等待三秒，會區分服務未啟動、權限問題、硬體限制，以及可保留 Wi-Fi 的 shared 模式與需要獨占的模式。硬體回報相容後，仍需分別驗證取得無線租約的權限、AWDL 連線、接收服務與實際傳輸。

## 用 Wi-Fi 熱點分享給訪客

需要由 NetworkManager 管理、支援 WPA2 AP 的 Wi-Fi 介面，以及切換該介面的權限。在管理頁的「Guest → 使用 Linux Wi-Fi 熱點」選擇介面並確認。啟動後請對方用畫面顯示的 Wi-Fi 名稱與密碼加入，再開啟分享網址或掃描 QR。Guest 使用明文 HTTP，請只邀請信任的對方。

切換可能中斷該介面的現有 Wi-Fi。NetworkManager 的連線共享模式可能同時分享現有上游網路。停止分享、邀請到期或正常退出時，DropBridge 先停止訪客服務，再刪除臨時設定並嘗試回復原連線。若畫面顯示回復失敗，可在本機管理頁按「重試回復網路」。實體 Wi-Fi 熱點與真機互通待驗。


BlueZ OBEX 選配功能使用 session bus 上的 obexd。發送端在指定對端的 OPP 工作階段建立後取得 Bluetooth Classic 傳輸租約。接收端以 Transfer1.Name 顯示物件名稱，在只取得建議儲存路徑時取其檔名。取消待處理授權會通知共用 Consent；流程測試與 OPP loopback 證據見 docs/05_QA/evidence/p1/obex-lifecycle.log。Linux 原生藍牙收發仍待有服務、硬體與已同意對端的環境驗證。[BlueZ OBEX API](https://bluez.readthedocs.io/en/latest/obex-api/)
