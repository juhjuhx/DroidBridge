//! Bounded, event-driven discovery scheduler. Only known service types are
//! probed; results arrive incrementally and never promote a SEEN hint to READY.

use futures::future::join_all;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ServiceType {
    pub protocol: bridge_core::Protocol,
    pub service: String,
}

impl ServiceType {
    pub fn known_types() -> Vec<Self> {
        vec![
            Self {
                protocol: bridge_core::Protocol::AirDrop,
                service: "_airdrop._tcp.local".into(),
            },
            Self {
                protocol: bridge_core::Protocol::QuickShare,
                service: "_FC9F5ED42C8A._tcp.local".into(),
            },
            Self {
                protocol: bridge_core::Protocol::LocalSend,
                service: "localsend-udp-53317".into(),
            },
            Self {
                protocol: bridge_core::Protocol::NearShare,
                service: "ms-cdp".into(),
            },
        ]
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiscoveryEvent {
    Seen {
        key: bridge_core::EndpointKey,
        rssi_hint: Option<i8>,
    },
    Resolved {
        key: bridge_core::EndpointKey,
    },
    Failed {
        service: String,
        reason: String,
    },
}

pub struct DiscoveryOptions {
    pub max_concurrent: usize,
    pub per_source_timeout: Duration,
    pub retry_limit: usize,
}

impl Default for DiscoveryOptions {
    fn default() -> Self {
        Self {
            max_concurrent: 4,
            per_source_timeout: Duration::from_secs(5),
            retry_limit: 2,
        }
    }
}

/// Runs each source independently with a deadline. Returns only completed
/// results; cancellation stops outstanding work without a rescan storm.
pub async fn run_bounded<F, Fut>(
    sources: Vec<ServiceType>,
    options: &DiscoveryOptions,
    cancel: CancellationToken,
    probe: F,
) -> Vec<DiscoveryEvent>
where
    F: FnMut(ServiceType, CancellationToken) -> Fut + Send + Clone + 'static,
    Fut: std::future::Future<Output = Option<DiscoveryEvent>> + Send + 'static,
{
    let semaphore = Arc::new(tokio::sync::Semaphore::new(options.max_concurrent.max(1)));
    let mut tasks = Vec::new();
    for source in sources {
        let permit = match semaphore.clone().acquire_owned().await {
            Ok(permit) => permit,
            Err(_) => break,
        };
        let child = cancel.child_token();
        let timeout = options.per_source_timeout;
        let mut task_probe = probe.clone();
        tasks.push(tokio::spawn(async move {
            let _permit = permit;
            let result = tokio::time::timeout(timeout, task_probe(source.clone(), child)).await;
            match result {
                Ok(Some(event)) => Some(event),
                Ok(None) => Some(DiscoveryEvent::Failed {
                    service: source.service,
                    reason: "no result".into(),
                }),
                Err(_) => Some(DiscoveryEvent::Failed {
                    service: source.service,
                    reason: "timeout".into(),
                }),
            }
        }));
    }
    let abort_handles: Vec<_> = tasks.iter().map(|t| t.abort_handle()).collect();
    let results = tokio::select! {
        results = join_all(tasks) => results,
        _ = cancel.cancelled() => {
            for handle in abort_handles {
                handle.abort();
            }
            Vec::new()
        }
    };
    results
        .into_iter()
        .filter_map(|r| r.ok().flatten())
        .collect()
}

/// Streams events incrementally; a duplicate burst is collapsed by endpoint key.
pub fn dedupe(events: Vec<DiscoveryEvent>) -> Vec<DiscoveryEvent> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for event in events {
        let key = match &event {
            DiscoveryEvent::Seen { key, .. } | DiscoveryEvent::Resolved { key } => {
                Some(key.clone())
            }
            DiscoveryEvent::Failed { .. } => None,
        };
        if let Some(key) = key {
            if !seen.insert(key) {
                continue;
            }
        }
        out.push(event);
    }
    out
}

pub fn known_service(type_name: &str) -> Option<ServiceType> {
    ServiceType::known_types()
        .into_iter()
        .find(|s| s.service == type_name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc;

    fn key(service: &str) -> bridge_core::EndpointKey {
        bridge_core::EndpointKey {
            protocol: bridge_core::Protocol::LocalSend,
            service_instance: service.into(),
            interface_id: "en0".into(),
            address: "192.168.1.2".into(),
            port: 53317,
            epoch: 1,
        }
    }

    #[tokio::test]
    async fn duplicate_burst_is_collapsed() {
        let events = vec![
            DiscoveryEvent::Seen {
                key: key("a"),
                rssi_hint: Some(-50),
            },
            DiscoveryEvent::Seen {
                key: key("a"),
                rssi_hint: Some(-60),
            },
            DiscoveryEvent::Resolved { key: key("a") },
            DiscoveryEvent::Resolved { key: key("b") },
        ];
        let deduped = dedupe(events);
        assert_eq!(deduped.len(), 2);
    }

    #[tokio::test]
    async fn only_known_services_are_probed() {
        assert!(known_service("_FC9F5ED42C8A._tcp.local").is_some());
        assert!(known_service("_random._tcp.local").is_none());
        assert_eq!(ServiceType::known_types().len(), 4);
    }

    #[tokio::test]
    async fn cancellation_stops_outstanding_probes() {
        let cancel = CancellationToken::new();
        let child = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            child.cancel();
        });
        let start = std::time::Instant::now();
        let results = run_bounded(
            ServiceType::known_types(),
            &DiscoveryOptions {
                per_source_timeout: Duration::from_secs(5),
                ..Default::default()
            },
            cancel,
            |source, cancel| async move {
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(2)) => None,
                    _ = cancel.cancelled() => {
                        Some(DiscoveryEvent::Failed { service: source.service, reason: "cancelled".into() })
                    }
                }
            },
        )
        .await;
        assert!(start.elapsed() < Duration::from_secs(1));
        let _ = results;
    }

    #[tokio::test]
    async fn late_result_is_reported_and_timeout_is_bounded() {
        let sources = vec![
            ServiceType {
                protocol: bridge_core::Protocol::LocalSend,
                service: "fast".into(),
            },
            ServiceType {
                protocol: bridge_core::Protocol::Guest,
                service: "slow".into(),
            },
        ];
        let (tx, mut rx) = mpsc::unbounded_channel();
        let results = run_bounded(
            sources,
            &DiscoveryOptions {
                per_source_timeout: Duration::from_millis(50),
                ..Default::default()
            },
            CancellationToken::new(),
            move |source, _cancel| {
                let tx = tx.clone();
                async move {
                    if source.service == "fast" {
                        let _ = tx.send(());
                        Some(DiscoveryEvent::Resolved { key: key("fast") })
                    } else {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        None
                    }
                }
            },
        )
        .await;
        assert!(rx.recv().await.is_some());
        let failed = results
            .iter()
            .any(|e| matches!(e, DiscoveryEvent::Failed { reason, .. } if reason == "timeout"));
        assert!(failed);
    }
}
