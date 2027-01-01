use std::sync::Arc;

use hkdf::Hkdf;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{ring as rustls_ring, verify_tls12_signature, verify_tls13_signature, CryptoProvider};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{
    ClientConfig, DigitallySignedStruct, DistinguishedName, Error as TlsError, ServerConfig,
    SignatureScheme,
};
use rustls_pki_types::{CertificateDer, ServerName, UnixTime};
use sha2::Sha256;

use crate::identity::{cert_fingerprint_sha256, DeviceIdentity};

const SAS_EXPORTER_LABEL: &[u8] = b"EXPORTER-remo-sas-v1";

/// Режим довіри для mTLS 1.3 handshake.
#[derive(Clone, Debug)]
pub enum TlsTrustMode {
    /// Дозволяє будь-який коректний self-signed сертифікат (ТІЛЬКИ під час первинного спарювання з 6-значним SAS PIN).
    PairingTofu,
    /// Дозволяє лише сертифікати, чиї SHA-256 fingerprint зафіксовані в списку.
    Pinned(Vec<[u8; 32]>),
}

// Використовуємо ring для надійної крос-компіляції без NASM/CMake (Windows MSVC + Android NDK).
#[allow(deprecated)]
fn ring_provider() -> Arc<CryptoProvider> {
    Arc::new(rustls_ring::default_provider())
}

#[derive(Debug)]
struct PinnedOrTofuVerifier {
    mode: TlsTrustMode,
    provider: Arc<CryptoProvider>,
}

impl PinnedOrTofuVerifier {
    fn check_fingerprint(&self, cert: &CertificateDer<'_>) -> Result<(), TlsError> {
        let fp = cert_fingerprint_sha256(cert);
        match &self.mode {
            TlsTrustMode::PairingTofu => Ok(()),
            TlsTrustMode::Pinned(allowed) => {
                if allowed.iter().any(|expected| *expected == fp) {
                    Ok(())
                } else {
                    Err(TlsError::General(format!(
                        "untrusted peer certificate fingerprint: {}",
                        hex::encode(fp)
                    )))
                }
            }
        }
    }
}

impl ServerCertVerifier for PinnedOrTofuVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        self.check_fingerprint(end_entity)?;
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

impl ClientCertVerifier for PinnedOrTofuVerifier {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn client_auth_mandatory(&self) -> bool {
        true
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, TlsError> {
        self.check_fingerprint(end_entity)?;
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Створює TLS 1.3 ServerConfig із взаємною автентифікацією (mTLS).
pub fn build_server_config(
    identity: &DeviceIdentity,
    trust: TlsTrustMode,
) -> Result<Arc<ServerConfig>, TlsError> {
    let provider = ring_provider();
    let verifier = Arc::new(PinnedOrTofuVerifier {
        mode: trust,
        provider: provider.clone(),
    });
    let mut cfg = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(verifier)
        .with_single_cert(vec![identity.cert_der.clone()], identity.key_der.clone_key())?;
    cfg.alpn_protocols = vec![b"remo/1".to_vec()];
    Ok(Arc::new(cfg))
}

/// Створює TLS 1.3 ClientConfig із клієнтським сертифікатом (mTLS).
pub fn build_client_config(
    identity: &DeviceIdentity,
    trust: TlsTrustMode,
) -> Result<Arc<ClientConfig>, TlsError> {
    let provider = ring_provider();
    let verifier = Arc::new(PinnedOrTofuVerifier {
        mode: trust,
        provider: provider.clone(),
    });
    let mut cfg = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(vec![identity.cert_der.clone()], identity.key_der.clone_key())?;
    cfg.alpn_protocols = vec![b"remo/1".to_vec()];
    Ok(Arc::new(cfg))
}

pub fn export_tls_keying_material_server(
    conn: &rustls::ServerConnection,
) -> Result<[u8; 32], TlsError> {
    let mut out = [0u8; 32];
    conn.export_keying_material(&mut out, SAS_EXPORTER_LABEL, None)?;
    Ok(out)
}

pub fn export_tls_keying_material_client(
    conn: &rustls::ClientConnection,
) -> Result<[u8; 32], TlsError> {
    let mut out = [0u8; 32];
    conn.export_keying_material(&mut out, SAS_EXPORTER_LABEL, None)?;
    Ok(out)
}

/// Виводить 6-значний PIN-код (SAS) із TLS 1.3 keying material через HKDF-SHA256.
pub fn derive_sas_pin(exporter_keying_material: &[u8; 32]) -> String {
    let hk = Hkdf::<Sha256>::new(Some(b"remo-sas-salt-v1"), exporter_keying_material);
    let mut okm = [0u8; 4];
    hk.expand(b"6-digit-pin", &mut okm)
        .expect("4 bytes is always valid HKDF output");
    let num = u32::from_be_bytes(okm) % 1_000_000;
    format!("{num:06}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::{TcpListener, TcpStream};
    use tokio_rustls::{TlsAcceptor, TlsConnector};

    #[tokio::test]
    async fn mtls_tofu_sas_matches_and_pinned_rejects_unknown() {
        let host_id = DeviceIdentity::generate("host-pc").unwrap();
        let client_id = DeviceIdentity::generate("pixel-phone").unwrap();
        let rogue_id = DeviceIdentity::generate("evil-device").unwrap();

        // 1. Первинне спарювання (TOFU): SAS має співпадати по обидва боки.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let srv_cfg = build_server_config(&host_id, TlsTrustMode::PairingTofu).unwrap();
        let acceptor = TlsAcceptor::from(srv_cfg);
        let srv_task = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            let tls = acceptor.accept(sock).await.unwrap();
            let (_, conn) = tls.get_ref();
            let ekm = export_tls_keying_material_server(conn).unwrap();
            derive_sas_pin(&ekm)
        });

        let cli_cfg = build_client_config(&client_id, TlsTrustMode::PairingTofu).unwrap();
        let connector = TlsConnector::from(cli_cfg);
        let sock = TcpStream::connect(addr).await.unwrap();
        let sni = ServerName::try_from("remo.local").unwrap();
        let cli_tls = connector.connect(sni.clone(), sock).await.unwrap();
        let (_, cli_conn) = cli_tls.get_ref();
        let cli_pin = derive_sas_pin(&export_tls_keying_material_client(cli_conn).unwrap());
        let srv_pin = srv_task.await.unwrap();
        assert_eq!(cli_pin, srv_pin);
        assert_eq!(cli_pin.len(), 6);

        // 2. Режим Pinned: довірений клієнт проходить, невідомий відхиляється.
        let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let srv_cfg2 = build_server_config(
            &host_id,
            TlsTrustMode::Pinned(vec![client_id.fingerprint]),
        )
        .unwrap();
        let acceptor2 = TlsAcceptor::from(srv_cfg2);
        let srv_task2 = tokio::spawn(async move {
            let (sock, _) = listener2.accept().await.unwrap();
            let ok = acceptor2.accept(sock).await.is_ok();
            let (sock2, _) = listener2.accept().await.unwrap();
            let err = acceptor2.accept(sock2).await.is_err();
            (ok, err)
        });

        let ok_cli_cfg =
            build_client_config(&client_id, TlsTrustMode::Pinned(vec![host_id.fingerprint]))
                .unwrap();
        let ok_sock = TcpStream::connect(addr2).await.unwrap();
        let _ = TlsConnector::from(ok_cli_cfg)
            .connect(sni.clone(), ok_sock)
            .await
            .unwrap();

        let rogue_cfg =
            build_client_config(&rogue_id, TlsTrustMode::Pinned(vec![host_id.fingerprint]))
                .unwrap();
        let rogue_sock = TcpStream::connect(addr2).await.unwrap();
        let rogue_res = TlsConnector::from(rogue_cfg).connect(sni, rogue_sock).await;
        let (srv_saw_ok, srv_rejected_rogue) = srv_task2.await.unwrap();
        assert!(srv_saw_ok);
        assert!(srv_rejected_rogue || rogue_res.is_err());
    }
}
