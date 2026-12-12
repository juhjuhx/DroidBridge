//! Protocol adapters. Every adapter reports capabilities honestly and never
//! auto-accepts a transfer.

#[cfg(feature = "airdrop")]
pub mod airdrop;
pub mod ble;
pub mod cdp;
pub mod discovery;
pub mod guest;
pub mod localsend;
pub mod localsend_discovery;
pub mod mdns;
#[cfg(feature = "owly-probe")]
pub mod owly;
#[cfg(feature = "obex")]
pub mod obex;
#[cfg(feature = "obex-bluez")]
pub mod obex_bluez;
#[cfg(feature = "quickshare")]
pub mod quickshare;
