# DropBridge 現行契約

以下依 workspace manifests 和程式碼核對。實體裝置驗收記於 [R02 互通矩陣](docs/05_QA/interop.csv)，雲端建置與證據範圍見 [雲端建置指引](docs/cloud-build.md) 和各次 Preview 回執。

## 分層與版本

```mermaid
flowchart LR
  UI[WebUI 與原生薄殼] --> API[API、SSE、C ABI、JNI]
  API --> D[bridge-daemon]
  API --> M[dropbridge-mobile]
  M --> D
  D --> C[bridge-core]
  D --> A[bridge-adapters]
  D --> P[bridge-platform]
  A --> C
  A --> P
  P --> C
  P --> OS[作業系統與原生 I/O]
```

| 層 | 已鎖定元件 |
|---|---|
| Rust runtime 與協調 | Tokio 1.54.1、tokio-util 0.7.20 |
| 管理與序列化 | Axum 0.8.9、tower-http 0.6.11、Serde 1.0.229 |
| 協議例項 | LocalSend Rust 0.1.0，啟用 http/multicast/discovery。選配 obex-bluez 使用 zbus 5.19.0。選配 Quick Share 對應 rqs_lib 0.11.5 |
| 原生 Android | AGP 8.6.1、Kotlin 2.0.20、compileSdk / targetSdk 35、minSdk 26、NDK 28.2.13676358 |
| UI | 靜態 HTML/CSS/Vanilla JS。原生檔案與系統權限留在薄殼 |

依據 [Cargo.lock](Cargo.lock)、[adapter manifest](crates/adapters/Cargo.toml)、[Android build](platform/android/app/build.gradle)。

## 管理與網路邊界

- 管理 listener 為 loopback。管理 API 與 SSE 使用啟動時產生的 token。Guest 另有資料端點與限定範圍邀請。管理描述檔由 runtime 發布，原生薄殼讀取實際端點。
- Android 的明文政策僅允許 `127.0.0.1`。管理 WebView 留在 JNI 發布的端點及埠。使用者點擊 Guest 網址時，由系統瀏覽器連到獨立的 LAN 端點。
- `POST /api/send` 與 `POST /api/send/batch` 接收檔名或 `source_id` 和 EndpointKey。來源在各自入口重驗。端點包含協議、服務實例、介面、位址、埠和網路 epoch。
- `GET /api/transfers` 及 `GET /api/transfer/{id}` 提供工作投影。`POST /api/transfer/{id}/cancel` 記錄取消要求，worker 或協議 adapter 的結果決定終態。過去取消的工作可作冪等回覆。
- `GET /api/events` 在落後時送 `resync`。呼叫端重新拉取快照。資料要由管理 API 與協議證據支持。
- 從管理介面儲存的裝置名稱，在 Runtime 下次啟動時作為 LocalSend 接收、探索與送出所使用的共同名稱。已在途的操作維持其啟動時的 LocalSend 名稱。
- LocalSend 探索重新綁定時，UDP 公告與接收的 HTTPS register 使用新網路世代。先清除前世代的 LocalSend 群播觀察，保留手動對端、其他協議和活動傳輸。
- 管理頁可見時每約 25 秒沿用公告流程，隱藏時暫停。只有成功核對 TLS 指紋的探測可更新 60 秒可傳送期限。相同提示可在失敗或忙碌後重新觸發有限反向探測。

依據 [API routes](crates/daemon/src/api.rs) 與 [共用 WebUI](web/app.js)。

## Session、Consent 與 TransferJobs

- 出站 Session 在核心接受本地同意後由 `begin_transfer` 原子消耗授權，Authorized → Transferring。完成、失敗、取消與拒絕移入終態歷史。對端同意由實際協議負責。
- 入站 Consent 以協議 session ID 維持唯一的待決與提交狀態。有期限及結束訊號。歷史以 200 筆為上限，載入 journal 視窗 4 MiB。持久化失敗拒絕授權。
- TransferJobs 保存活動工作、入站投影和有界終態歷史。協議 adapter 送蒐集到的進度與終態。OBEX 入站完成時核對大小與容量，取 SHA256 後發布，若內容無效則走失敗與暫存回收。

依據 [SessionManager](crates/core/src/session.rs)、[ConsentState](crates/daemon/src/consent.rs)、[Application Coordinator](crates/daemon/src/app.rs)。

## 檔案所有權與原生 API

- `SourceRegistry` 按來源 ID 查驗檔案。worker 使用 `SourceLease` 持有來源，活躍租約使刪除要求失敗。NativeStage 則持有 spool reservation 與部分檔案，寫入受容量約束。
- C ABI 的 `dropbridge_start`、`dropbridge_management_url` 與多項 staging 方法回傳擁有的字串，呼叫者用 `dropbridge_free_string` 釋放。由 `dropbridge_retain_source` 取得的 opaque handle 用 `dropbridge_release_source` 釋放一次。JNI 使用對應的 runtime 與 stage 入口。
- Android SAF 存取 Android URI 與 provider。iOS 使用原生 URL 和系統範圍授權。Win32 與桌面選檔使用平台路徑語義。平台能力、公開 API、裝置測試及簽章各自取證。

依據 [SourceRegistry](crates/core/src/source.rs)、[C ABI / JNI](crates/mobile/src/lib.rs)、[Android 薄殼](platform/android/README.md)。

## 桌面系統分享

- `POST /api/system-share` 接受已驗證的來源 ID 或共用根目錄內的檔案。同一 Runtime 同時持有一筆系統分享。瀏覽器中斷後，作業持續持有所有來源租約。正常退出先通知平台停止並等待收尾。
- Windows 的 HWND、WinRT 物件與接收事件由同一個 STA 執行緒管理。檔案以唯讀 StorageItems 加入 DataPackage。終態解除所有事件訂閱並關閉擁有視窗。準備上限 30 秒，分享事件上限 5 分鐘。
- Windows 系統完成事件投影為 `SYSTEM_HANDOFF / UNKNOWN_OUTCOME`。使用者取消、關閉擁有視窗或 Runtime 停止回報 `CANCELLED`。逾時或系統錯誤交由管理 API 回報。原機視窗、真實終態與落盤待驗。

依據 [桌面平台分享](crates/platform/src/handoff.rs) 與 [Microsoft Win32 分享契約](https://learn.microsoft.com/en-us/windows/apps/develop/windows-integration/integrate-sharesheet-send)。

## 協議能力回報

- `GET /api/status` 的 `capabilities` 與 CLI `doctor` 使用同一份 adapter 清單。`adapter_implemented` 表示目前編譯目標包含該傳輸 adapter，`runtime_verified` 記錄已取得的測試層級。原生系統分享入口由 `nativeSystemShare` 回報。
- `GET /api/status` 的 `linkCapabilities` 提供能力摘要。需要即時系統診斷時，使用 `GET /api/link/capabilities` 或 CLI `status`，由指定入口查詢並在 `evidence` 回報。
- `OBEX-OPP` 需要 Linux 及 `obex-bluez` feature。實際傳輸仍需 BlueZ `obexd`、授權與可達的對端。Quick Share 依選配 feature 顯示，保留獨立的引擎狀態、授權及實體互通驗收。

## OBEX 取消邊界

- **現行**。入站取消請求是單次，`canCancel` 轉為 false，monitor 只送一次 `Cancel`。呼叫失敗時回到 receiving 並顯示原因，繼續觀測。這與失敗後重置同一個 token 的模型有別。
- **已核對的上游**。BlueZ 5.79 入站與出站各有不同的 Cancel 實作。入站成功回覆只確認中止旗標。來源端在 SendFile 處理中已開啟檔案，正常 RemoveSession 與 D-Bus owner 消失的路徑會回收 transfer。
- **現行**。入站 monitor 收到 Cancel ACK 後繼續讀取未快取的 Status。明確的 `error` 會在 ACK 後投影為取消，`complete` 仍投影為完成。讀取失敗目前投影為錯誤。實體 BlueZ 的 Status、PropertiesChanged、物件消失及檔案關閉時間線仍待驗。出站的錯誤清理與租約邊界另驗。

依據 [BlueZ 5.79 審查記錄](docs/05_QA/evidence/p1/obex-bluez-5.79-review.md)。

同一批 LocalSend 檔案共用一個 v2 session、一次接收同意。傳送前重驗端點，以檔案 ID 對應權杖，逐檔串流並保存各自結果。未取得權杖的檔案不傳送。取消任一進行中項目會停止該 session 的未完成傳輸，已完成項目保留原結果。已建立的 session 不因探索 TTL 到期而改選端點或重新邀請。HTTP 200 僅表示協議確認。

送出端的 cancelled 表示本機中止傳送，無法保證對端已刪除部分內容。以 macOS LocalSend CLI 1.19.0 作接收端的 TLS 同機測試中，傳送途中取消後，接收目錄在 CLI 正常退出後仍留有未完整檔案。請在接收端核對大小與雜湊後再使用。

## Quick Share 出站

- 選配 RQS 的 LAN 端點需有完整 mDNS 服務、有效 IP、非零埠及明確在場事件。只有 ID 的移除事件立即撤銷路由。相同服務重複觀察僅延長 30 秒有效期，重新出現須重新選取。以名稱組成 ID 的 BLE 提示不作為 LAN 傳送身分。

- 管理頁隨 `endpoint` 傳送選取時的 `expected_key`。若與目前引擎端點不同（包含網路世代），回傳 HTTP 409，保留來源並要求重新選擇。缺少 expected_key 或傳入 null 時由 JSON 解碼拒絕。LocalSend 與 Quick Share 在取得傳送資源前均由 registry 和路由引擎檢查檔案類型、大小、方向與授權。

- 共用發送表單選擇活躍 Quick Share 端點，提交對應來源 ID。選配引擎的端點 ID、位址和埠須與 registry 快照吻合。
- Quick Share API 受理後回傳工作 `id`。同一 ID 在 TransferJobs 快照與 SSE 使用。取消採用現有工作入口，等候中的工作可直接終結，進入引擎的工作依引擎結果處理。
- 出站進度採 pinned RQS 傳輸事件。引擎在寫出封包後計入傳送位元組，檔案是否已由對端保存仍由實體互通驗收確認。
- 來源由 worker 持有租約，工作終結後列入共用歷史。引擎逾時缺少終態時以錯誤呈現，真實對端的取消及落盤待驗。
- Quick Share 引擎工作繼承 Runtime 的取消訊號，共用關閉入口會要求停止引擎。未啟動或正在停止的引擎不收新工作，管理頁的可用性與工作入口共用同一訊號。

## Quick Share 啟停

- 共用 Rust daemon 保留一個引擎世代。鎖定的 RQS 及其內部 task 在該世代專用的 Tokio executor 運作。啟動回覆必須等 TCP 與 discovery 初始化完成，啟動失敗走同一條回收路徑。
- `GET /api/quickshare/status` 保留 `running`，並提供 `state` 的 `starting`、`running`、`stopping` 或 `stopped`。停止開始時關閉送件入口。未確認停止時，`POST /api/quickshare/stop` 回傳 HTTP 503、`stopped: false` 及原因，可再次呼叫 Stop。
- 停止成功需要引擎 executor 關閉、應用工作排空及世代資源釋放。停止逾時保留資源擁有者並阻擋重啟。在途終態未確認時保留來源租約，直到引擎確定無法再讀取。


## LocalSend 設備探索

- UDP 與 HTTPS register 的別名只供顯示。`/api/peers` 的 `displayName` 可為 null，最多 64 個 Unicode 純量值。名稱改變通知 SSE，單純 TTL 延長不重送。相同名稱不能合併端點或充當信任依據。主頁保留指紋摘要、位址和埠，完整路由使用 EndpointKey。
- Android 前景持有多播鎖，離開前景時釋放。管理頁隱藏滿一個 LocalSend 觀察週期（60 秒）後回到前景，透過既有公告入口重新探索一次，不自動重送或更換收件裝置。

- 群播觀察保留 `announce` 語義。收到 HTTPS `announce: true` 時，回覆 UDP 封包來源及實際公告埠的 `/api/localsend/v2/register`。回覆使用既有 LocalSend 身分及接收埠，TLS 握手先核對公告指紋。單次請求上限一秒，並行上限四筆。
- `announce: false` 只更新觀察。資料傳輸仍由各自工作、來源租約及接收者同意控制。註冊表示發現，檔案最終落盤以工作結果為準。
- Runtime 停止時中止公告與在途註冊，等待上游 UDP listener 及本地登錄工作完成。已由管理請求保留的引用在停止後拒絕公告。
- 網路 watch 比對每張介面的完整 IPv4、IPv6 位址集合。偵測到實際變更或系統恢復時，先停止舊 UDP 探索，再用同一 LocalSend 身分及實際接收埠重綁定。沒有可用介面時回報 discovery_failed，下一次網路變更再嘗試。Runtime 停止會等候 watcher，避免退出途中發布新一代服務。
- `network_changed` 與 `network_resumed` 在撤下受影響的舊世代後發布。管理頁重新讀取 `/api/peers` 並清除失效的選擇，使用者須明確選擇另一個目標。
- UDP 公告與入站 HTTPS register 只建立 Seen，不能覆蓋或延長有效的可用端點。主動 TLS register 成功且指紋一致後才標示 ReadyToOffer。反向探測並行上限四筆，同一 EndpointKey 在五秒內不重複排入，最多保留 64 筆近期嘗試。成功確認後十五秒內不回探。若前次失敗或忙碌，後續相同提示可再次觸發探測。端點新增、重新出現或能力狀態變動後發出 `localsend_peers_changed`，管理頁以 `/api/peers` 更新清單。單純延長 TTL 沿用目前畫面。
- `/api/scan` 的 `announced` 代表 LocalSend 公告流程是否走完。設備清單以 `/api/peers` 為準，可傳送資格仍需端點證據及使用者同意。

依據 [LocalSend discovery](crates/adapters/src/localsend_discovery.rs) 與 [LocalSend v2.2](https://github.com/localsend/protocol/blob/main/README.md#31-multicast-udp-default)。

## mDNS 設備探索

- 介面變動或喚醒時，Runtime 先停止原有 DNS-SD 瀏覽，再撤銷該世代的 RESOLVED 提示，保留手動與獨立引擎的端點。停止未確認時回報 mdns_failed，避免啟動重疊的瀏覽程序。

- Registry 的 mDNS 紀錄為 `RESOLVED`。已知服務的 goodbye 撤下同完整服務名稱、協定及提供者世代的位址。
- 出現、有效撤下及重新解析由 `mdns_peers_changed` 請管理頁重讀 `/api/peers`。同一端點單純更新 TTL 時沿用清單。依據 [mDNS provider](crates/adapters/src/mdns.rs)。
- 到期觀測由 Runtime 的既有網路輪詢及 `/api/peers` 回收。單次回收發出一個 `peers_expired` 事件，管理頁同步清掉失效選項。


## Guest tus 到期釋放

- 部分上傳的期限依既有 tus Upload-Expires 規則更新。Guest Host 使用同一份上傳索引等候最近到期項。沒有客戶端後續請求時，仍會釋放配額、移除暫存檔並取消其上傳工作。
- 到期後的 HEAD 仍回傳 HTTP 410。傳輸提交和到期移除共用索引鎖，過期上傳無法再落盤。有效上傳可以繼續使用已提交的 byte offset。

依據 [Guest Host 實作](crates/adapters/src/guest.rs) 與 [Guest 回歸日誌](docs/05_QA/evidence/p1/guest-tus-expiry-regression.log)。

## Linux SoftAP 與 Guest

- 管理頁須在使用者同意切換指定 Wi-Fi 介面後呼叫 `POST /api/guest/hotspot`。臨時 WPA2 設定由 NetworkManager 持有。Guest 綁定實際回報的熱點 IPv4，管理 API 維持 loopback。憑證由已驗證的管理請求取得，回應使用 `Cache-Control: no-store`。
- Guest 關閉、邀請到期或程序正常退出時，先停止 Guest listener，釋放在途檔案，再移除專屬 NetworkManager 設定。只有介面仍在該熱點或無其他連線時，才嘗試回復原連線。
- 回復失敗保留擁有權和重試入口，阻擋新分享。程序被強制終止及實體網卡行為仍待驗。Wi-Fi Direct 與 AP+STA 另有原始驗收條件。

依據 [Guest Runtime](crates/daemon/src/guest_access.rs)、[NetworkManager adapter](crates/platform/src/hotspot.rs) 與 [Chromium 和程序退出證據](docs/05_QA/evidence/p1/softap-guest-browser.log)。

LocalSend v2 遠端取消須符合已連線的 TLS 憑證指紋、含介面範圍的對端位址及工作階段。送出端另核對網路世代。接收端取消只中止未完成的內容，已完成檔案保留。取消通知逾時或 HTTP 回應均不能證明對端已回收資料。
