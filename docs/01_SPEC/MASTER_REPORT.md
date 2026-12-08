# DropBridge R02｜五平台原生分享與主動探索：重用優先研發規格

日期：2026-11-25。狀態：DESIGN_READY / READY_FOR_AGENT_PICKUP；未實作、未做真機測試。本版完整取代 R01 的優先級、依賴選型和 Agent 流程；不需要另外讀 R01。使用者已確認單端安裝、分散式、Rust + 靜態 WebUI、五平台平權、單一 AI Agent 長週期執行。具體技術選型、名稱、閾值、測試目標為建議，尚非實測。

## 1. 產品契約

- 任何 Android、iOS、macOS、Windows、Linux 端點均可獨立執行，不需固定中繼機、中央帳號、強制雲端、強制 GUI framework。Linux ARM64 與 x86_64 是同等測試變體，不是專案主軸。
- 最高優先：本端安裝 DropBridge，對方使用已存在的原生 AirDrop、Google Quick Share、Microsoft Nearby Sharing；若已有 LocalSend 相容接收器也能互通。不要求對方新增 App、帳號或加入好友。每次傳輸仍須對方合法開啟接收並同意。
- 原生協議不可用時，任意現代瀏覽器接收/上傳（QR/短網址，必要時雙方同意加入 hotspot）。若沒有共同可達網路，才提供可選跨網路連線。沒有公開接收服務且對方不願操作瀏覽器、網路也不可達，無通用合法主動送達法；UI 必須明說。
- 雙端裝 DropBridge 的共通 LAN 傳輸為 LocalSend 相容；NAN、Wi-Fi Direct、BLE、AWDL 只是 discovery/link，不等於文件接收服務。任何平台都有 send/receive 共用 API，native adapter 依實際 capability 載入。
- 任意檔案 byte-preserving，資料夾、文字、連結依接收器能支援的語義傳送，必要時使用者同意 ZIP/普通文件降級；不承諾原生接收器能匯入每種檔案、維持資料夾、無限大小或無互動。大檔採 streaming，不能整檔載入 RAM。
- 無 AI runtime、無帳號體系、無 AirPlay/音訊/聊天/同步、無自動執行收到的檔案。GPUI 或 Tauri 留可選後期 client；第一版不引進。

## 2. 先用現成程式碼：決策及可替換邊界

以 MultiDrop 已存在的多協議 daemon/API/WebUI 作為行為 oracle，不必搬入 Python/GTK/AirPlay。優先做 kvakk 的 core-only spike：它已有 `rqs` library (`src/rqs/lib.rs`)、Quick Share + vendored LocalSend (`src/rqs/localsend/`)；egui/eframe 仍是 manifest 直接依賴，需移除或 feature gate。AGPL-3.0 與原始碼衍生義務需接受後方可直接採用；其預設永久廣播和自動接受是必修行為差異。不用為了保留 fork 而降低相容性。

採用 Gate U：同一授權/依賴條件下對比 A=kvakk extraction，B=官方 LocalSend Rust core + open-quickshare `rqs_lib`。各自跑 headless build、單次雙向 transfer、reject、最小事件與取消；比較需要的 patch、支援平台、真實測試及 upstream delta。預設 B 為長期可維護底座，A 若更省力且授權被接受，可選為主要 fork；保留可替換 Adapter。不要同時維護兩個 Quick Share 實作。無授權可行方案時用官方規格重作或隔離可分離外部工具，不能把 subprocess 當自動免除授權義務。

AirDrop Linux 用 Owly (MIT workspace) radio daemon / D-Bus 及 Rust application core；以其 CLI 作首次診斷，後續 library/有結構的 IPC；macOS/iOS 優先平台公開分享選單/原生機制，注意分享選單由使用者操作、不能保證可程式化列出所有 AirDrop peer；Apple app 可做 Quick Share LAN PoC (CrossDrop/Klardrop)。Android 用 Bada 的 BLE/Wi-Fi Direct/分享選單流程為參考；Windows Quick Share backend 需 WinRT/網路適配，不假設 Linux BLE code 原封可用。NearShare 先 Microsoft 官方 Project Rome / MS-CDP 規格及 nearby-sharing/android、linux reference，驗證原生 Windows 雙向，若可用則移植最小 Rust codec，避免 .NET runtime 成為必需依賴。LocalDrop 提供 mobile lifecycle、測試、release 及獨立 AWDL bridge 先例。對所有 upstream 記錄 exact commit、license、NOTICE、依賴與測試，禁止直接追 main 發布。

## 3. 精簡架構

```mermaid
flowchart TD
 UI[Static HTML / JS / CLI / native share sheet] --> API[Loopback API / FFI]
 API --> CORE[Core: session + spool + route]
 CORE --> REG[Capability registry]
 REG --> DISC[Discovery coordinator]
 DISC --> AD[Protocol adapters]
 CORE --> AD
 AD --> LS[LocalSend]
 AD --> QS[Quick Share]
 AD --> AIR[AirDrop]
 AD --> MS[NearShare]
 AD --> G[Guest HTTP / optional WebRTC]
 AD --> LINK[Radio lease / interface state]
 LINK --> OS[Native API + drivers]
```

Rust stable workspace：先 `crates/core`、`crates/daemon`（Axum, SSE, CLI, embedded static UI）、`crates/adapters`（以 feature/module 開始）、`crates/platform`（cfg + small OS bindings），再視依賴/隔離需要拆出 crates。`platform/android` Kotlin/JNI/WebView；`platform/ios` Swift/C ABI/WKWebView；桌面 browser 可獨立使用；macOS AppKit 薄橋接，Windows WinRT；Linux D-Bus/NetworkManager。Tokio、serde、tracing、thiserror、rustls/上游 TLS；設定 TOML、JSONL journal 或 atomic metadata，暫不引進 DB server、React、Node、Docker、Tauri。單一產品不等於必須單一 binary；radio helper 可以獨立。MSRV 由 upstream lock 及 CI 決定，勿寫死尚未確認的版本。依賴優先現有成熟實作。

### Core contracts (design, not upstream API)

- `EndpointKey { protocol, service_instance, interface_id, address, port, epoch }`；IPv6 scope 保留。`Observation { key, source, observed_at, expires_at, evidence, rssi_hint }`；`Capability { status, direction, auth, transport, content_kinds, limits, source }`。
- `Adapter::discover(ctx, events)`, `probe(endpoint, ctx) -> Capability`, `offer(session, manifest) -> ConsentState`, `send(session, reader) -> Receipt`, `receive(session, writer)`, `cancel(id)`, `stop()`；實際上游 API 以 adapter 封裝。Native picker 不一定提供 peer/address/receipt，顯示 SYSTEM_HANDOFF / UNCONFIRMED 而非偽造成功。
- `LinkManager::acquire(kind, iface, deadline) -> Lease`；lease drop/timeout/suspend/child crash 清理與復原；network generation 更新使舊 endpoint 失效。不可影響無關介面/現有服務。
- `TransferJob` ID 與 protocol session ID 分離；`Queued → Discovering → Resolving → Negotiating → WaitingConsent → Transferring → Verifying → Completed/HandedOff/Failed/Rejected/Cancelled/UnknownOutcome`。只在收到協議相應 receipt 時記錄 protocol ACK，不假裝取得接收端 SHA。雙端/QA 可比較實際文件 SHA256。
- `Offer` 包含文件名、size、kind、來源、預計目的地；接收端需接受，轉送是另一次獨立授權。Native transfer 在本機終止再重建，轉送端可見明文，不宣稱跨中繼 E2EE。

## 4. 主動探索可靠性（核心差異化）

使用者觸發分享/刷新後，並行 bounded discovery：mDNS/DNS-SD 針對已知服務類型、LocalSend multicast + register、合法 BLE protocol advertisement、經許可的 AWDL 及 Microsoft CDP discovery。先低成本 LAN/BLE；AWDL lease 僅硬體 capability 允許及必要時啟動。Wi-Fi Direct/Aware 是已知對端的 transport setup，不能把掃描到的 Wi-Fi SSID 當作收件人。勿掃整個 IP/port range，勿追蹤陌生人 MAC、破解接收模式、模仿憑證或自動投遞。

| 來源 | 探索/查驗 | 必要反證 |
|---|---|---|
| AirDrop | `_airdrop._tcp.local` on eligible interface + normal BLE wake/discover + protocol handshake | AWDL peer 無 mDNS、code/contacts 拒絕、receiver visibility timeout |
| Quick Share | `_FC9F5ED42C8A._tcp.local`、BLE bootstrap / QR; validate UKEY2/session/consent | Samsung/OEM 探索不同，不能假定 BLE 有接收服務；媒介升級失敗 |
| LocalSend | UDP discovery (default 53317)、register/prepare | multicast blocked、IP change、兩個相同 alias、非 app 接收者不存在 |
| NearShare | MS-CDP 規格 discovery / official API | Windows visibility everyone, Bluetooth/Wi-Fi/policy/build differences; native app must actually accept |
| Guest | explicit QR/URL/session | 不能被動掃到任意瀏覽器收件人；無共同可達 link 必須引導 |

### 信心與狀態（禁止用 OS 名稱猜測）
`SEEN` (BLE/radio candidate), `RESOLVED` (service endpoint), `NEGOTIATED` (protocol capability known), `READY_TO_OFFER` (local+remote capability / policy valid, not consent), `AUTHORIZED` (per-session consent), `EXPIRED`, `UNSUPPORTED`, `BLOCKED_PERMISSION`, `BLOCKED_HARDWARE`, `UNKNOWN`. RSSI 只作排序提示，不作身份。跨協議裝置不得以 alias、IP、MAC 或 OUI 合併；同 protocol service + interface + epoch 可去重；經明確信任/使用者確認後才 alias 多 endpoints。無法安全關聯時分開顯示。回傳資料含 evidence level、時間與 reason code。

### 事件驅動，避免掃描抖動
- 初次前景掃描建議 budget 3–5 秒，晚到結果 incremental SSE，完整一輪 cap 12 秒；依真機 p95 調整。背景僅 OS 允許的監聽；公開接收預設關閉、手動開啟 10 分鐘、自動到期。禁止永久匿名 autoaccept。
- TTL 優先協議公告；無 TTL 的候選 30s、已解析本地 endpoint 60s 作初始可調值，快取僅 UX hint，發送前 revalidate。mDNS goodbye/route change/suspend/resume/permission revoke 立即 invalidate，不等待 TTL。
- `netwatcher`/`netwatch` 二選一，先以 native events 保證介面 epoch；mDNS 每介面綁定、多網卡 IPv4/IPv6；Apple 優先 native Bonjour (`NWBrowser` 等) 而非盲目 raw multicast；Linux 若 pure Rust mDNS 工作良好則用 `mdns-sd`，系統 DNS-SD fallback；Android 使用 NSD、Wi-Fi P2P、BLE native API；Windows WinRT。局部刷新與 jitter 退避、每 endpoint 最多 2 次有新資訊的重試；全局 bounded concurrency 4、單 radio lease；不要無限輪詢。
- Multicast 失敗可用協議明訂的 unicast、已知對方手動提供的 IP 或合法 QR bootstrap。訪客網路 AP isolation、VPN、VLAN、Private Relay、firewall 情況明確提示，不能以開放 firewall 或掃描陌生網段硬解。
- 避免 AWDL exclusive 與 LAN/Quick Share Wi-Fi Direct 衝突：radio arbiter 分清 shared / exclusive / unsupported。支持 Ethernet/second adapter 保存 LAN；有連線中斷風險要先提示，實機使用受控設備。lease 退出復原，必要時 watchdog 在同一宿主已授權範圍內清理。

### 路由規則
Hard filter：adapter enabled、OS permission/hardware、peer capability current、payload compatible、identity verified as required、reachable link、policy & consent. Rank native (zero extra receiver app) vs existing LocalSend、available throughput/link stability、disruption risk、past successful same environment/version (not identity). Explicit user choice overrides rank, never hard gate. 先握手再傳送；拒絕不重試/不換路徑打擾；未明確成功不可自動重發，需 reconcile receipt 或使用者同意；連線在發送資料前失敗可換可達路線並提示。協議不支援 resume 時提示完整重傳，不能假裝原生續傳。

## 5. 五平台原生接收策略（設計目標；全矩陣見 QA）

| 發送端 | Android 原生接收 | Apple 原生接收 (iOS/macOS) | Windows 原生接收 | Linux 接收 |
|---|---|---|---|---|
| Android | QS/Bada | OEM 官方 AirDrop 相容若有，否則 system-level R&D / Guest | MS NearShare / QS 若已有 | Guest / 已有 LS、QS adapter |
| iOS | Quick Share LAN via CrossDrop/Klardrop PoC | 系統 AirDrop picker | MS-CDP PoC / QS LAN if supported / Guest | Guest / 已有 LS |
| macOS | NearDrop / rqs LAN | 系統 AirDrop | MS-CDP PoC / QS LAN / Guest | Guest / 已有 LS |
| Linux | open-quickshare LAN/Direct | Owly AWDL on supported radio | NearShare Linux reference / QS if installed | Guest / 已有 LS |
| Windows | native QS or adapter | AWDL driver/hardware R&D; Guest default | native NearShare | Guest / 已有 LS |

每格都需要對「只 sender 安裝」「只 receiver 安裝」兩種方向、各 OS version/permission/visibility 與 network mode 測試；不能以方向對稱推論。原生 Linux 無通用 stock file receiver，瀏覽器是基線；選用 OS 既有服務必須對方明確配置。Apple >=26.2 陌生人 AirDrop Code 為獨立 gate（官方實際條件和版本實測）；Android/Windows AWDL 研究可以阻塞原生 capability，但不得阻塞其 Guest/LocalSend。iOS local network privacy、NSBonjourServices、raw multicast entitlement、背景限制；Wi-Fi Aware entitlement + compatible device & app pairing 才可用。系統不保證第三方能 headless 代替 AirDrop。Google OEM 原生 AirDrop 支援隨版本/region 更新，detect/test rather than model list inference。Linux ARM64 編譯成功不代表無線晶片可用。

## 6. Guest Mode + 傳輸 UX

管理 API 僅 loopback/FFI，預設 local token，Host/Origin/CSRF protection；LAN Guest server 分開 bind interface、短效隨機 token (>=128bit)、只暴露此次指定文件或一次性 upload，顯示檔名/大小、授權與過期，不暴露 management/檔案路徑。HTTP on trusted offline LAN 需明示未加密，使用者同意；敏感內容要求可信 TLS 或經驗證的加密 route，不用自簽警告假裝安全；不要把 QR 當身份證明。Safari HTTPS-only、iOS file picker、Android captive portal 實測。Browser 跨網路可選 PairDrop/WebRTC 或 iroh/WASM spike，需清楚 signalling/relay、是否使用公網、兩側 consent；不假設 browser 可直接用 raw QUIC/UDP、可背景常駐或無 server 建立跨 NAT。先做 LAN + hotspot + guest，後期才引入 WAN。

UI：單一接收窗口、附近設備卡片（protocol/status/是否原生免裝）、分享檔案、可手選路由、QR fallback、進度、失敗解釋與重試、取消；按需開啟系統 picker。UI 不把 `SEEN` 當 READY。文件用 bounded streaming/chunk queue、atomic `.part` + rename/no overwrite；basename/normalized paths 防 traversal/symlink、壓縮包限額、size/disk space、單 job cancel/cleanup；大型檔案不整檔 buffer、不可洩漏路徑到 log；SHA256 作雙端 QA 或本端可驗證資料校驗，不能偽造跨原生端 hash。

## 7. 產品完成的分級與驗收

每平台最低交付：可安裝/啟動、LocalSend send/receive、Guest send/receive、permission recovery、file integrity、取消、restart/cleanup。每一條原生路徑由 exact OS/build/chip/adapter revision、方向、network、auth、實際接收結果標記 VERIFIED / PARTIAL / BLOCKED / UNSUPPORTED / UNKNOWN；只有真機結果才能 VERIFIED。目標 25 ordered platform pairs (含同平台；每格雙端及單端情境)，不設 ARM 特權。測試 1KB、10MB、1GB、50GB (設備容量允許)、Unicode、重名、資料夾、拒絕、disk full、timeout、網路切換。禁止用 mock 證明原生通過。

建議效能目標（待基準調整）：前景可達已公告 peer p95<=5s (至少30次/情境)；重連 p95<=10s after interface available；native core desktop idle RSS<=50MB (記錄外部 radio worker 另列)、CPU<=1% of one core 5min idle；50GB test memory 不隨 size 線性成長，peak delta target<=64MiB 以固定環境驗證。傳輸 throughput 以同設備/網路的上游工具作 A/B，目標 >=80% baseline median；未測不可填成功率。24h soak 至少一次，反覆網路/睡眠/權限、磁碟限制；資源有界且 radio 復原。不必為一項阻塞的原生協議停止可完成分支，但不得宣告全原生通過。詳見 QA。

## 8. 長週期迭代

使用一個 Agent 自己執行全部計畫，無 per-task reviewer、無多 Agent 辯論、無人工逐步批准；每個垂直 slice coding → focused test → fix → targeted regression → checkpoint。重大跨協議/權限/資料安全 gate 與最終整合驗收保留；無獨立 reviewer 就標 self-reviewed，不冒稱 RepoGuard independent pass。維護 TASK/PLAN/STATE、upstream-lock、真機矩陣；context compaction 後核對 Git SHA/diff/current state。缺裝置/簽名/權限就記 blocker，轉做另一可行工作，不永久輪詢。重大破壞/特權網路改動/外部部署/merge/publish 需已存在 owner authorization。不得自改驗收、隱藏失敗或自行更新共享 skills。到達完成條件或所有剩餘任務明確 blocker 時交付證據及下一步。詳見 04_AGENT。
