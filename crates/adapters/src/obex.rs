//! Optional Bluetooth OBEX Object Push Profile (OPP) adapter.
//! This is a protocol PoC over a caller-supplied reliable byte stream (RFCOMM
//! on real hardware). It never claims an iOS universal OBEX receiver: Apple
//! platforms are only usable where a real OPP receiver is proven present, and
//! the normal Apple route remains the OS share sheet (SYSTEM_HANDOFF).

use bridge_core::BridgeError;
use bridge_platform::{LeaseMode, RadioArbiter, RadioKind};
use obex_protocol::header::Header;
use obex_protocol::response::ResponseCode;
use obex_protocol::tokio::Client;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};

#[derive(Clone, Debug)]
pub struct ObexPushConfig {
    pub name: String,
    pub content_type: String,
}

/// Pushes one object to a compatible OBEX OPP receiver over an already
/// connected, authenticated byte stream. The caller owns socket setup, pairing
/// and the radio lease; this function only speaks OBEX and never auto-accepts.
pub async fn push<S>(transport: S, config: ObexPushConfig, bytes: &[u8]) -> Result<(), BridgeError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut client = Client::new(transport).with_max_packet_length(4096);
    let connected = client
        .connect([])
        .await
        .map_err(|e| BridgeError::Protocol(format!("obex connect: {e}")))?;
    if connected.code != ResponseCode::Success {
        return Err(BridgeError::Protocol(format!(
            "obex connect refused: {:?}",
            connected.code
        )));
    }
    let response = client
        .put(
            [
                Header::Name(config.name),
                Header::Type(config.content_type),
                Header::Length(bytes.len() as u32),
            ],
            bytes,
        )
        .await
        .map_err(|e| BridgeError::Protocol(format!("obex put: {e}")))?;
    if response.code != ResponseCode::Success {
        return Err(BridgeError::Protocol(format!(
            "obex put refused: {:?}",
            response.code
        )));
    }
    client
        .disconnect()
        .await
        .map_err(|e| BridgeError::Protocol(format!("obex disconnect: {e}")))?;
    Ok(())
}

/// Native boundary: pairs with a Bluetooth Classic peer and yields a reliable
/// byte stream for OBEX (RFCOMM on real hardware). Implementations live in the
/// platform shells; no pairing or radio access is attempted in the core.
pub trait OppConnector: Send + Sync {
    type Stream: AsyncRead + AsyncWrite + Unpin + Send;

    fn connect(
        &self,
        address: &str,
    ) -> impl std::future::Future<Output = Result<Self::Stream, BridgeError>> + Send;
}

/// Platform OPP adapter: capability-gated, bounded radio lease, and a single
/// OBEX push per lease. The lease is released on every outcome via RAII.
pub struct OppAdapter<C> {
    connector: C,
    arbiter: Arc<RadioArbiter>,
}

impl<C: OppConnector> OppAdapter<C> {
    pub fn new(connector: C, arbiter: Arc<RadioArbiter>) -> Self {
        Self { connector, arbiter }
    }

    pub async fn push(
        &self,
        address: &str,
        config: ObexPushConfig,
        bytes: &[u8],
    ) -> Result<(), BridgeError> {
        let lease = self
            .arbiter
            .acquire(
                RadioKind::BluetoothClassic,
                LeaseMode::Exclusive,
                "bt-classic",
                Duration::from_secs(30),
            )
            .ok_or_else(|| {
                BridgeError::Protocol(
                    "Bluetooth Classic OPP capability not declared or radio busy".into(),
                )
            })?;
        let stream = self.connector.connect(address).await?;
        let result = push(stream, config, bytes).await;
        drop(lease);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use obex_protocol::packet::{Request, Response};
    use obex_protocol::response::ResponseCode;
    use obex_protocol::tokio::{Handler, Server};
    use std::sync::{Arc, Mutex};
    use tokio::net::{TcpListener, TcpStream};

    #[derive(Default)]
    struct RecordingReceiver(Arc<Mutex<Option<Vec<u8>>>>);

    impl Handler for RecordingReceiver {
        async fn put(&mut self, request: &Request, body: Option<Vec<u8>>) -> Response {
            if request.headers.name().is_none() {
                return Response::new(ResponseCode::BadRequest);
            }
            *self.0.lock().unwrap() = body;
            Response::new(ResponseCode::Success)
        }
    }

    struct TestConnector {
        received: Arc<Mutex<Option<Vec<u8>>>>,
    }

    impl OppConnector for TestConnector {
        type Stream = tokio::io::DuplexStream;

        async fn connect(&self, _address: &str) -> Result<Self::Stream, BridgeError> {
            let (local, remote) = tokio::io::duplex(64 * 1024);
            let sink = self.received.clone();
            tokio::spawn(async move {
                Server::new(remote, RecordingReceiver(sink))
                    .run()
                    .await
                    .unwrap();
            });
            Ok(local)
        }
    }

    #[tokio::test]
    async fn opp_adapter_refuses_unless_capability_is_declared() {
        let connector = TestConnector {
            received: Arc::new(Mutex::new(None)),
        };
        let adapter = OppAdapter::new(connector, Arc::new(RadioArbiter::new()));
        let result = adapter
            .push(
                "00:11:22:33:44:55",
                ObexPushConfig {
                    name: "notes.txt".into(),
                    content_type: "text/plain".into(),
                },
                b"blocked",
            )
            .await;
        assert!(
            result.is_err(),
            "no declared radio capability must block OPP"
        );
    }

    #[tokio::test]
    async fn opp_adapter_uses_leased_native_stream_and_releases_it() {
        let arbiter = Arc::new(RadioArbiter::new());
        arbiter.declare(RadioKind::BluetoothClassic, LeaseMode::Exclusive);
        let received = Arc::new(Mutex::new(None));
        let adapter = OppAdapter::new(
            TestConnector {
                received: received.clone(),
            },
            arbiter.clone(),
        );
        adapter
            .push(
                "00:11:22:33:44:55",
                ObexPushConfig {
                    name: "notes.txt".into(),
                    content_type: "text/plain".into(),
                },
                b"opp via adapter",
            )
            .await
            .unwrap();
        assert_eq!(*received.lock().unwrap(), Some(b"opp via adapter".to_vec()));
        assert_eq!(arbiter.active_count(), 0, "lease must be RAII released");
    }

    #[tokio::test]
    async fn opp_push_delivers_byte_exact_object_to_compatible_receiver() {
        let received = Arc::new(Mutex::new(None));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let sink = received.clone();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            Server::new(socket, RecordingReceiver(sink))
                .run()
                .await
                .unwrap();
        });

        let stream = TcpStream::connect(address).await.unwrap();
        let payload = b"dropbridge obex opp\n".repeat(512);
        push(
            stream,
            ObexPushConfig {
                name: "notes.txt".into(),
                content_type: "text/plain".into(),
            },
            &payload,
        )
        .await
        .unwrap();
        server.await.unwrap();
        assert_eq!(*received.lock().unwrap(), Some(payload));
    }
}
