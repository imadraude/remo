use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use rcgen::{CertificateParams, DnType, KeyPair, PKCS_ED25519};
use rustls_pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

#[derive(Error, Debug)]
pub enum IdentityError {
    #[error("certificate generation error: {0}")]
    Rcgen(#[from] rcgen::Error),
    #[error("pem parse error: {0}")]
    Pem(#[from] rustls_pki_types::pem::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid fingerprint length or hex: {0}")]
    InvalidFingerprint(String),
}

/// Локальна Ed25519 ідентичність пристрою (self-signed X.509 сертифікат + приватний ключ).
pub struct DeviceIdentity {
    pub cert_der: CertificateDer<'static>,
    pub key_der: PrivateKeyDer<'static>,
    pub cert_pem: String,
    pub key_pem: String,
    pub fingerprint: [u8; 32],
}

impl Clone for DeviceIdentity {
    fn clone(&self) -> Self {
        Self {
            cert_der: self.cert_der.clone(),
            key_der: self.key_der.clone_key(),
            cert_pem: self.cert_pem.clone(),
            key_pem: self.key_pem.clone(),
            fingerprint: self.fingerprint,
        }
    }
}

impl DeviceIdentity {
    /// Генерує нову Ed25519 ідентичність із дружнім іменем пристрою.
    pub fn generate(common_name: &str) -> Result<Self, IdentityError> {
        let key_pair = KeyPair::generate_for(&PKCS_ED25519)?;
        let mut params = CertificateParams::new(vec!["remo.local".to_string()])?;
        params
            .distinguished_name
            .push(DnType::CommonName, common_name.to_string());
        let cert = params.self_signed(&key_pair)?;

        let cert_pem = cert.pem();
        let key_pem = key_pair.serialize_pem();
        let cert_der = cert.der().clone().into_owned();
        let fingerprint = cert_fingerprint_sha256(&cert_der);
        let key_der = PrivateKeyDer::from_pem_slice(key_pem.as_bytes())?;

        Ok(Self {
            cert_der,
            key_der,
            cert_pem,
            key_pem,
            fingerprint,
        })
    }

    /// Завантажує наявну ідентичність або створює і зберігає нову в директорії `dir`.
    pub fn load_or_create(dir: &Path, common_name: &str) -> Result<Self, IdentityError> {
        std::fs::create_dir_all(dir)?;
        let cert_path = dir.join("device.cert.pem");
        let key_path = dir.join("device.key.pem");
        if cert_path.exists() && key_path.exists() {
            let cert_pem = std::fs::read_to_string(&cert_path)?;
            let key_pem = std::fs::read_to_string(&key_path)?;
            let cert_der = CertificateDer::from_pem_slice(cert_pem.as_bytes())?;
            let key_der = PrivateKeyDer::from_pem_slice(key_pem.as_bytes())?;
            let fingerprint = cert_fingerprint_sha256(&cert_der);
            return Ok(Self {
                cert_der,
                key_der,
                cert_pem,
                key_pem,
                fingerprint,
            });
        }

        let id = Self::generate(common_name)?;
        write_atomic(&cert_path, id.cert_pem.as_bytes(), false)?;
        write_atomic(&key_path, id.key_pem.as_bytes(), true)?;
        Ok(id)
    }

    pub fn fingerprint_hex(&self) -> String {
        hex::encode(self.fingerprint)
    }
}

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Атомарний запис файлу з обмеженими правами доступу для приватних ключів і списку довірених пірів.
fn write_atomic(path: &Path, data: &[u8], secret: bool) -> Result<(), std::io::Error> {
    use std::io::Write;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_file_name(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    if secret {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let _ = secret;
    let mut file = opts.open(&tmp)?;
    file.write_all(data)?;
    file.flush()?;
    drop(file);
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// SHA-256 fingerprint DER-сертифіката.
pub fn cert_fingerprint_sha256(cert_der: &CertificateDer<'_>) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(cert_der.as_ref());
    hasher.finalize().into()
}

pub fn cert_fingerprint_hex(cert_der: &CertificateDer<'_>) -> String {
    hex::encode(cert_fingerprint_sha256(cert_der))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedPeer {
    pub device_id: String,
    pub device_name: String,
    pub fingerprint_hex: String,
    pub paired_at_unix: u64,
}

/// Сховище спарених (pinned) сертифікатів.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PeerStore {
    peers: BTreeMap<String, TrustedPeer>,
}

impl PeerStore {
    pub fn load(path: &Path) -> Result<Self, IdentityError> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = std::fs::read_to_string(path)?;
        let mut store = Self::default();
        // Використовуємо компактний postcard/hex формат або простий JSON через key=value?
        // Залишимо простий текстовий TSV (без зайвої залежності serde_json), щоб зменшити бінарник.
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let parts: Vec<&str> = trimmed.split('\t').collect();
            if parts.len() == 4 {
                let fp = parts[2].to_ascii_lowercase();
                if fp.len() == 64 && hex::decode(&fp).is_ok() {
                    store.peers.insert(
                        fp.clone(),
                        TrustedPeer {
                            device_id: parts[0].to_string(),
                            device_name: parts[1].to_string(),
                            fingerprint_hex: fp,
                            paired_at_unix: parts[3].parse().unwrap_or(0),
                        },
                    );
                }
            }
        }
        Ok(store)
    }

    pub fn save(&self, path: &Path) -> Result<(), IdentityError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut out = String::from("# device_id\tdevice_name\tsha256_fingerprint_hex\tpaired_at_unix\n");
        for peer in self.peers.values() {
            let clean_id = peer.device_id.replace(['\t', '\n', '\r'], " ");
            let clean_name = peer.device_name.replace(['\t', '\n', '\r'], " ");
            out.push_str(&format!(
                "{clean_id}\t{clean_name}\t{}\t{}\n",
                peer.fingerprint_hex.to_ascii_lowercase(),
                peer.paired_at_unix
            ));
        }
        write_atomic(path, out.as_bytes(), true)?;
        Ok(())
    }

    pub fn add_trusted(&mut self, peer: TrustedPeer) -> Result<(), IdentityError> {
        let fp = peer.fingerprint_hex.to_ascii_lowercase();
        let bytes = hex::decode(&fp)
            .map_err(|e| IdentityError::InvalidFingerprint(e.to_string()))?;
        if bytes.len() != 32 {
            return Err(IdentityError::InvalidFingerprint(format!(
                "expected 32 bytes, got {}",
                bytes.len()
            )));
        }
        self.peers.insert(
            fp.clone(),
            TrustedPeer {
                fingerprint_hex: fp,
                ..peer
            },
        );
        Ok(())
    }

    pub fn remove_by_fingerprint(&mut self, fingerprint_hex: &str) -> bool {
        self.peers
            .remove(&fingerprint_hex.to_ascii_lowercase())
            .is_some()
    }

    pub fn is_trusted_bytes(&self, fingerprint: &[u8; 32]) -> bool {
        self.peers.contains_key(&hex::encode(fingerprint))
    }

    pub fn trusted_fingerprints(&self) -> Vec<[u8; 32]> {
        self.peers
            .keys()
            .filter_map(|k| {
                let b = hex::decode(k).ok()?;
                <[u8; 32]>::try_from(b).ok()
            })
            .collect()
    }

    pub fn list(&self) -> impl Iterator<Item = &TrustedPeer> {
        self.peers.values()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_atomic_uses_unique_temp_files_concurrently() {
        let dir = std::env::temp_dir().join(format!("remo_id_atomic_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("peers.tsv");

        let mut handles = Vec::new();
        for i in 0..8u64 {
            let p = path.clone();
            handles.push(std::thread::spawn(move || {
                for j in 0..20u64 {
                    write_atomic(&p, format!("worker-{i}-{j}").as_bytes(), true).unwrap();
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        assert!(path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
