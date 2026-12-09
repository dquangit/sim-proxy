//! The sim-proxy CA, and a certificate for each intercepted host signed by it. The CA is made
//! once and reused, so devices only have to trust it once; a CA made by an earlier sim-proxy
//! (including the Node version) is loaded as is.
use std::{
    collections::HashMap,
    net::IpAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, KeyUsagePurpose,
    SanType,
};
use rustls::{
    pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
    ServerConfig,
};
use time::OffsetDateTime;

use crate::paths::{ca_cert_path, ca_key_path};

pub const CA_COMMON_NAME: &str = "sim-proxy CA";
const CA_ORGANIZATION: &str = "sim-proxy (local development only)";
/// Host certificates are made again after this, well before they expire.
const LEAF_REFRESH: Duration = Duration::from_secs(14 * 24 * 3600);

pub struct Ca {
    pub cert_pem: String,
    pub cert_path: PathBuf,
    ca_der: CertificateDer<'static>,
    issuer: Issuer<'static, KeyPair>,
    /// One key for every host certificate: making keys is the slow part, and they never leave here.
    leaf_key: KeyPair,
    cache: Mutex<HashMap<String, (Instant, Arc<ServerConfig>)>>,
}

fn new_ca() -> Result<(String, String), String> {
    let key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).map_err(|e| e.to_string())?;
    let mut params = CertificateParams::new(Vec::<String>::new()).map_err(|e| e.to_string())?;
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, CA_COMMON_NAME);
    dn.push(DnType::OrganizationName, CA_ORGANIZATION);
    params.distinguished_name = dn;
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign, KeyUsagePurpose::DigitalSignature];
    let now = OffsetDateTime::now_utc();
    params.not_before = now - time::Duration::days(1);
    params.not_after = now + time::Duration::days(3650);
    let cert = params.self_signed(&key).map_err(|e| e.to_string())?;
    Ok((cert.pem(), key.serialize_pem()))
}

fn load_key(pem: &str) -> Result<KeyPair, String> {
    KeyPair::from_pem(pem)
        .or_else(|_| KeyPair::from_pem_and_sign_algo(pem, &rcgen::PKCS_RSA_SHA256))
        .map_err(|e| format!("could not read the CA key: {e}"))
}

impl Ca {
    /// Load the CA from `~/.sim-proxy` (or `$SIM_PROXY_HOME`), creating it on first run.
    pub fn load_or_create() -> Result<Ca, String> {
        let (key_path, cert_path) = (ca_key_path(), ca_cert_path());
        if !key_path.exists() || !cert_path.exists() {
            let (cert, key) = new_ca()?;
            write_private(&key_path, &key).map_err(|e| format!("could not save the CA key: {e}"))?;
            std::fs::write(&cert_path, &cert).map_err(|e| format!("could not save the CA: {e}"))?;
        }
        let cert_pem = std::fs::read_to_string(&cert_path).map_err(|e| e.to_string())?;
        let key_pem = std::fs::read_to_string(&key_path).map_err(|e| e.to_string())?;
        Self::from_pem(&cert_pem, &key_pem, cert_path)
    }

    pub fn from_pem(cert_pem: &str, key_pem: &str, cert_path: PathBuf) -> Result<Ca, String> {
        let key = load_key(key_pem)?;
        let issuer = Issuer::from_ca_cert_pem(cert_pem, key).map_err(|e| format!("could not read the CA certificate: {e}"))?;
        let ca_der = CertificateDer::from_pem_slice(cert_pem.as_bytes()).map_err(|e| format!("could not read the CA certificate: {e}"))?;
        let leaf_key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).map_err(|e| e.to_string())?;
        Ok(Ca { cert_pem: cert_pem.to_string(), cert_path, ca_der, issuer, leaf_key, cache: Mutex::new(HashMap::new()) })
    }

    /// A certificate for `host` (a name or an IP address), signed by the CA, in PEM.
    pub fn leaf_pem(&self, host: &str) -> Result<String, String> {
        Ok(self.leaf(host)?.pem())
    }

    fn leaf(&self, host: &str) -> Result<rcgen::Certificate, String> {
        let mut params = CertificateParams::new(Vec::<String>::new()).map_err(|e| e.to_string())?;
        params.subject_alt_names = vec![match host.parse::<IpAddr>() {
            Ok(ip) => SanType::IpAddress(ip),
            Err(_) => SanType::DnsName(host.try_into().map_err(|e| format!("{host} is not a valid host name: {e}"))?),
        }];
        let mut dn = DistinguishedName::new();
        dn.push(DnType::CommonName, host);
        params.distinguished_name = dn;
        params.is_ca = IsCa::ExplicitNoCa;
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature, KeyUsagePurpose::KeyEncipherment];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth, ExtendedKeyUsagePurpose::ClientAuth];
        params.use_authority_key_identifier_extension = true;
        // Apple refuses server certificates valid for more than 825 days; stay well inside it.
        let now = OffsetDateTime::now_utc();
        params.not_before = now - time::Duration::days(1);
        params.not_after = now + time::Duration::days(60);
        params.signed_by(&self.leaf_key, &self.issuer).map_err(|e| e.to_string())
    }

    /// TLS settings that present a certificate for `host`, cached per host.
    pub fn server_config(&self, host: &str) -> Result<Arc<ServerConfig>, String> {
        let host = host.to_ascii_lowercase();
        if let Some((made, cfg)) = self.cache.lock().unwrap().get(&host) {
            if made.elapsed() < LEAF_REFRESH {
                return Ok(cfg.clone());
            }
        }
        let leaf = self.leaf(&host)?;
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.leaf_key.serialize_der()));
        let mut cfg = ServerConfig::builder_with_provider(crate::server::crypto_provider())
            .with_safe_default_protocol_versions()
            .map_err(|e| e.to_string())?
            .with_no_client_auth()
            .with_single_cert(vec![leaf.der().clone(), self.ca_der.clone()], key)
            .map_err(|e| e.to_string())?;
        cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        let cfg = Arc::new(cfg);
        let mut cache = self.cache.lock().unwrap();
        if cache.len() > 5000 {
            cache.clear();
        }
        cache.insert(host, (Instant::now(), cfg.clone()));
        Ok(cfg)
    }
}

fn write_private(path: &std::path::Path, contents: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?;
    f.write_all(contents.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makes_a_ca_and_signs_host_certificates_with_it() {
        let (cert, key) = new_ca().unwrap();
        assert!(cert.contains("BEGIN CERTIFICATE") && key.contains("PRIVATE KEY"));
        let ca = Ca::from_pem(&cert, &key, PathBuf::from("ca.pem")).unwrap();
        assert!(ca.leaf_pem("api.example.test").unwrap().contains("BEGIN CERTIFICATE"));
        assert!(ca.leaf_pem("192.168.1.2").is_ok());
        let a = ca.server_config("API.example.test").unwrap();
        let b = ca.server_config("api.example.test").unwrap();
        assert!(Arc::ptr_eq(&a, &b));
    }
}
