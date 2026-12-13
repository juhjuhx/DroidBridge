//! Mutual TLS for previously authenticated DropBridge peers only. An mDNS
//! record or a certificate sent on this socket cannot establish the pin.
use bridge_core::BridgeError;
use std::{sync::Arc, time::Duration};
use tokio::net::TcpStream;
use tokio_rustls::{
    rustls::{
        crypto::ring::default_provider,
        pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
        server::WebPkiClientVerifier,
        version::TLS13,
        ClientConfig, RootCertStore, ServerConfig,
    },
    TlsAcceptor, TlsConnector,
};

const NAME: &str = "peer.dropbridge.invalid";

pub struct Identity {
    cert: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
}

fn tls_error(error: impl std::fmt::Display) -> BridgeError {
    BridgeError::Protocol(format!("AirDrop TLS: {error}"))
}

fn trust(peer: &[u8]) -> Result<RootCertStore, BridgeError> {
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from(peer)).map_err(tls_error)?;
    Ok(roots)
}

fn verify_leaf(chain: Option<&[CertificateDer<'_>]>, peer: &[u8]) -> Result<(), BridgeError> {
    if chain.and_then(|c| c.first()).map(|c| c.as_ref()) != Some(peer) {
        return Err(tls_error("peer certificate changed"));
    }
    Ok(())
}

impl Identity {
    pub fn generate() -> Result<Self, BridgeError> {
        let pair = rcgen::generate_simple_self_signed(vec![NAME.to_owned()]).map_err(tls_error)?;
        Ok(Self {
            cert: pair.cert.der().clone(),
            key: PrivatePkcs8KeyDer::from(pair.signing_key.serialize_der()).into(),
        })
    }

    pub fn certificate(&self) -> &[u8] {
        self.cert.as_ref()
    }

    pub(super) async fn accept(
        &self,
        socket: TcpStream,
        peer: Vec<u8>,
    ) -> Result<tokio_rustls::server::TlsStream<TcpStream>, BridgeError> {
        let provider = Arc::new(default_provider());
        let verifier =
            WebPkiClientVerifier::builder_with_provider(Arc::new(trust(&peer)?), provider.clone())
                .build()
                .map_err(tls_error)?;
        let config = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&TLS13])
            .map_err(tls_error)?
            .with_client_cert_verifier(verifier)
            .with_single_cert(vec![self.cert.clone()], self.key.clone_key())
            .map_err(tls_error)?;
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let stream = tokio::time::timeout(Duration::from_secs(8), acceptor.accept(socket))
            .await
            .map_err(|_| tls_error("accept timeout"))??;
        verify_leaf(stream.get_ref().1.peer_certificates(), &peer)?;
        Ok(stream)
    }

    pub async fn connect(
        &self,
        socket: TcpStream,
        peer: &[u8],
    ) -> Result<tokio_rustls::client::TlsStream<TcpStream>, BridgeError> {
        let config = ClientConfig::builder_with_provider(Arc::new(default_provider()))
            .with_protocol_versions(&[&TLS13])
            .map_err(tls_error)?
            .with_root_certificates(trust(peer)?)
            .with_client_auth_cert(vec![self.cert.clone()], self.key.clone_key())
            .map_err(tls_error)?;
        let connector = TlsConnector::from(Arc::new(config));
        let name = NAME.try_into().map_err(tls_error)?;
        let stream = tokio::time::timeout(Duration::from_secs(8), connector.connect(name, socket))
            .await
            .map_err(|_| tls_error("connect timeout"))??;
        verify_leaf(stream.get_ref().1.peer_certificates(), peer)?;
        Ok(stream)
    }
}
