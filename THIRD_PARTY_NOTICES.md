# Third-party notices — DropBridge R02

This file lists dependencies whose source or design was inspected. Product code does not copy source from these repositories unless the corresponding license permits it and the file is attributed here.

| Component | Repo (pinned commit) | License | Use in DropBridge |
|---|---|---|---|
| MultiDrop | digitaldanis/multidrop @ 60119f5d32ae2c68ca755c04776e0d62b6a43489 | GPL-3.0-or-later | Behavior oracle only; no code imported |
| kvakk | folknor/kvakk @ afa07fd9d106d50a2b555312308b1a43ea2eb06a | AGPL-3.0-only | Gate U-A PoC only; no code imported |
| LocalSend | localsend/localsend @ 44f48f18a5503c43873570ff489d27ff1983e198 | Apache-2.0 | Preferred Rust core baseline (packages/core) |
| open-quickshare | ignotusbucius/open-quickshare @ 5726d3fe51f98659d987e87d47a4a46a0d9e20d1 | GPL-3.0-only | Optional Quick Share adapter (rqs_lib) |
| Owly AirDrop | juhjuhx/owly @ 9d4b0fe23ba0625922eb500115093a0d738da749 | [MIT](docs/licenses/Owly-MIT.txt) | Opt-in sans-I/O codec only. See [dependency licenses](docs/owly-airdrop-integration.md). |
| Owly | t4t5/owly @ 658980a647696bdc45ac92e106f83fd9234517fe | MIT | Linux radio/D-Bus design reference |
| Nearby Sharing Android | nearby-sharing/android @ f23e7e4ea158b4caa03c4abb39afc6976b8e6291 | GPL-3.0-only | NearShare reference only |
| Nearby Sharing Linux | nearby-sharing/linux @ 5ee6b5cc0eb37f1569e2738db300260500cdaf8d | GPL-3.0-only | NearShare reference only |
| mdns-sd | crates.io mdns-sd 0.22.0 (pinned in `Cargo.lock`) | Apache-2.0 OR MIT | Direct Rust dependency: DNS-SD browse of known AirDrop/Quick Share types only; no source copied |
| obex-protocol | crates.io obex-protocol 0.1.0 (upstream ianmarmour/obex-protocol @ 1d36c29d95a6d68d360e1e0eb012fceb4d1f39a1) | MIT | Optional `obex` feature: OBEX 1.5 OPP client over a caller-supplied RFCOMM-like stream; loopback test adapted from upstream MIT example `examples/tokio_loopback.rs` |
| qrcode | crates.io qrcode 0.15.0 (kennytm/qrcode-rust, Apache-2.0) | Apache-2.0 | Local QR SVG rendering of Guest URLs in daemon API; no external QR service or token upload |
| rqs_lib (open-quickshare) | pinned third_party/open-quickshare/core_lib | GPL-3.0-only | OPTIONAL `quickshare` feature only. Not compiled into default release. Distribution requires GPL-3.0 decision; upstream ADR unchanged. |
| protoc 36.2 | protocolbuffers/protobuf release binary in tools/protoc/bin | BSD-3-Clause | Local build tool for optional rqs_lib protobuf generation; not linked into product binary |

Full license texts are available in each upstream at the pinned revision. The [LocalSend Apache-2.0 license](docs/licenses/LocalSend-Apache-2.0.txt) is also included in this repository. The source bootstrap retrieves the pinned source and applies the versioned [local patch](scripts/upstream/localsend.patch). If a component becomes a direct product dependency, its license text and attribution must be added to the shipped distribution before any release.

No AGPL/GPL code is copied into the default core. The optional Quick Share route is a separate feature with its own license obligations; enabling it in a distributed binary requires GPL-3.0 compliance review.



## R04 toolchain notice

- Zig 0.14.1 (`zig-aarch64-macos-0.14.1`, official tarball SHA256 `39f3dc5e79c22088ce878edc821dedb4ca5a1cd9f5ef915e9b3cc3053e8faefa`) is a build-time cross linker stored on the external SSD only. It is not linked into, shipped with, or required by the distributed binaries. Zig is MIT licensed.
- `cargo-zigbuild 0.24.1` is a build-time tool only (MIT/Apache-2.0), not shipped.

桌面資料夾封裝使用 zip 9.9.0，MIT 授權，revision 14ded2960736eac53da02675114679892cf686b3。完整授權見 [zip 9.9.0 LICENSE](docs/licenses/zip-9.9.0-LICENSE.txt)。
