# ADR-0001 — Reuse decision for the LocalSend / Quick Share core (Gate U)

Status: ACCEPTED (self-reviewed). Date: 2026-11-25.

## Decision

Use **option B**: the Apache-2.0 `localsend` Rust core at `packages/core` from
`localsend/localsend` commit `44f48f18a5503c43873570ff489d27ff1983e198` as the
baseline LocalSend implementation, and treat `open-quickshare/core_lib`
(`rqs_lib`, GPL-3.0, commit `5726d3fe51f98659d987e87d47a4a46a0d9e20d1`) as a
**separate optional** Quick Share adapter only.

Do **not** fork kvakk (`afa07fd9d106d50a2b555312308b1a43ea2eb06a`) as the
product core. Do not keep two competing Quick Share backends in production.

## Evidence gathered

| Gate | Command / observation | Result |
|---|---|---|
| U-A kvakk | `Cargo.toml` read at pinned commit | AGPL-3.0-only; `eframe 0.36.2` + `rfd 0.17` are unconditional direct dependencies; core is `src/rqs/lib.rs`; repository `AGENTS.md` (external data) states both protocols auto-accept all incoming transfers. |
| U-A headless | feature-gate would require removing GUI deps from upstream manifest | Not attempted as a product fork: AGPL-3.0 acceptance is not granted, and autoaccept is a mandatory behaviour change. Patch cost is non-trivial and license obligation extends to the whole work. |
| U-B LocalSend | `cargo check --features full` in `third_party/localsend/packages/core` | Finished in 41.14s, no errors. `default = []`; features `http`, `discovery`, `multicast` selected for our adapter. Upstream core has no `auto_accept`; consent is delivered through `PrepareUpload`'s `decision_tx`. |
| U-B open-quickshare | `cargo check` in `third_party/open-quickshare/core_lib` | Failed at `build.rs:15`: `protoc` not installed. Git deps `Martichou/mdns-sd#unsolicited` (resolved `c3d6ec2e`) and `Martichou/sys_metrics` are branch-based, not commit-pinned. |
| Protocol proof | `cargo test -p bridge-adapters --test localsend_loopback` | PASS: real TLS v2.2 register/prepare-upload/upload with client certificates; 512 KiB byte-exact receipt; explicit consent supplied by the test harness; receipt is labelled protocol ACK, not receiver hash. |

## Reasons

1. Apache-2.0 imposes no source-disclosure obligation on our Rust core; AGPL-3.0 (kvakk) and GPL-3.0 (rqs_lib) do.
2. LocalSend core is feature-gated and headless-clean; no GUI removal patch is needed.
3. LocalSend core already implements consent channels, cancellation, streaming saves, TLS certificate pinning and checksum verification. Reimplementing these would add risk without improving compatibility.
4. `rqs_lib` is GPL-3.0 and has unpinned branch dependencies plus global configuration state; keeping it optional avoids contaminating the default product and avoids two Quick Share backends.
5. The only missing build tool for `rqs_lib` is `protoc`, an external environment gap, not a code defect. Quick Share native routes remain BLOCKED until device evidence and license review exist.

## Consequences

- `crates/adapters` depends on the pinned LocalSend path crate; `scripts/fetch-upstream.sh` reproduces it exactly.
- If a product build enables Quick Share later, GPL-3.0 compliance and `protoc` must be resolved first, and a new ADR is required.
- AirDrop/NearShare native routes are not decided here; they remain unsupported states with Guest fallback.
