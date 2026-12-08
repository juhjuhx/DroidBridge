# Owly AirDrop 採用審查

現行產品依賴維持原樣。批准範圍為從已鎖定的 Owly 提交 `9d4b0fe23ba0625922eb500115093a0d738da749` 接入 MIT `owly-airdrop` `0.5.0` 無 I/O 核心，設定 `default-features = false`。上游自行使用 `flate2` 的純 Rust 路徑，產品鎖檔應固定 `1.1.10`，無需新增 `flate2` 直接依賴。[上游 manifest](https://github.com/juhjuhx/owly/blob/9d4b0fe23ba0625922eb500115093a0d738da749/crates/owly-airdrop/Cargo.toml)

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

採用由 DropBridge Runtime 持有的單檔接收流程。`EndpointKey` 保留介面 scope 與網路世代，Consent 決定接受，NativeStage 受共用配額與大小限制，SourceLease 與 TransferJobs 在成功落盤、取消或關閉時一起收尾。傳輸工作對前端仍由 SSE 與終態回報提供。

核准後以獨立 feature 接入，首先驗證拒絕、取消、無效封裝、檔案配額、實際 SHA256 與關閉收尾。再於已授權設備驗證 AWDL 介面與實體傳輸。Linux Radio1 唯讀探測和 Windows Radio Backend 按各自的網卡擁有權與授權取證。GPL radio/helper 維持獨立授權與來源邊界。
