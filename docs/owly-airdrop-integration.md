# Owly AirDrop 採用審查

選配功能 `airdrop` 已獲准從已鎖定的 Owly 提交 `9d4b0fe23ba0625922eb500115093a0d738da749` 接入 MIT `owly-airdrop` `0.5.0` 無 I/O 核心，設定 `default-features = false`。上游自行使用 `flate2` 的純 Rust 路徑，產品鎖檔固定 `1.1.10`，無需新增 `flate2` 直接依賴。[上游 manifest](https://github.com/juhjuhx/owly/blob/9d4b0fe23ba0625922eb500115093a0d738da749/crates/owly-airdrop/Cargo.toml)

已使用 Rust `1.97.1` 在獨立 consumer 解析 Cargo.lock，並比對 Linux x64、Linux ARM64、Windows x64 的正式依賴樹。三個平台解析相同，未啟用上游 Tokio driver、mDNS 或 radio 功能。獨立鎖檔 SHA256 為 `3b3014ca65500410db6c78d69ec93c8f9138e754120fe830b1c2f9e8e7f988b3`。

| 套件 | 固定版本 | 授權 |
|---|---|---|
| `owly-airdrop` | `0.5.0` | MIT |
| `flate2` | `1.1.10` | MIT OR Apache-2.0 |
| `crc32fast` | `1.5.2` | MIT OR Apache-2.0 |
| `miniz_oxide` | `0.9.1` | MIT OR Zlib OR Apache-2.0 |
| `adler2` | `2.0.1` | 0BSD OR MIT OR Apache-2.0 |
| `simd-adler32` | `0.3.10` | MIT |

`crc32fast` 使用產品已鎖定的 `cfg-if` `1.0.5`。現有隔離測試已驗證 codec 與 `Spool`、StorageGovernor、SourceLease 接合，以及 receiver 在 TLS、使用者同意與在途上傳時的停止行為。這輪重核了套件解析，隔離測試證據沿用既有版本。

核准清單的 `crc32fast 1.5.2` 同時符合既有 `zip 9.9.0` 的 1.5 相依條件，兩條路徑共用同一版本。原產品鎖檔使用 1.5.6，因此預設建置也需回歸。

`bridge-daemon/airdrop` 由呼叫端交入已驗證的串流。Runtime 透過既有 consent journal 與 SSE 詢問本機使用者。單檔接收需宣告大小，解壓後再檢查檔名與長度，完成同步寫入及不覆蓋發布才回覆。傳送以 SourceLease 保護讀取，gzip 暫存計入配額。Acknowledged 僅代表協議回覆。測試使用程序內串流，尚未整合真實 TLS 身分、AWDL、網路恢復、多檔、資料夾或實體對端。預設產品不啟用此路徑。

```sh
cargo test --locked -p bridge-adapters --features airdrop --lib airdrop::
cargo test --locked -p bridge-daemon --features airdrop --lib airdrop::
```

## V4.3 預先核對憑證的雙端傳輸

選配 daemon 使用鎖檔內的 tokio-rustls 0.26.6、rustls 0.23.46 與 rcgen 0.14.10。兩個 DropBridge 端點必須先經可信通道取得對方本次身分的 DER 憑證。TLS 1.3 雙向驗證後再逐位元組比對葉憑證。固定 SAN 僅用於名稱檢查，對端身分取決於預先核對的憑證。不可採信 mDNS 提供的憑證或自動信任首次連線。重新產生身分須重新核對。

接收端從握手開始即由現有 Runtime 追蹤，握手上限八秒。關閉時取消未完成握手。驗證通過後仍需使用者同意。CI 使用兩端 TCP loopback，涵蓋錯誤憑證、拒絕、同意、落盤雜湊和關閉。尚未提供裝置配對、Apple 身分認證或實體 AWDL，預設功能維持關閉。
