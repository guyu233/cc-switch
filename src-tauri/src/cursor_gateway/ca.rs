//! 本地根证书（CA）：生成、持久化、按主机签发叶子证书，以及系统信任的
//! 查询 / 安装 / 卸载。
//!
//! 接管层只解密 [`super::INTERCEPT_DOMAIN`] 及其子域的 TLS 流量，因此根证书
//! 带 X.509 名称约束（仅允许该域），即使私钥泄露也无法签发其它站点的证书。
//! 证书与私钥保存在应用数据目录 `cursor-gateway/ca/root-ca.json`，Unix 上
//! 以 0600 权限写入。调用方在启用接管前必须先用 [`is_trusted`] 门禁确认系
//! 统信任了这张根证书；[`super::settings::apply`] 本身不检查信任状态。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::{Datelike, Duration, NaiveDate, Utc};
use rcgen::{
    date_time_ymd, BasicConstraints, CertificateParams, DistinguishedName, DnType,
    ExtendedKeyUsagePurpose, GeneralSubtree, IsCa, Issuer, KeyPair, KeyUsagePurpose,
    NameConstraints, SerialNumber,
};
use serde::{Deserialize, Serialize};

use super::{is_intercept_host, INTERCEPT_DOMAIN};
use crate::error::AppError;

const STORE_VERSION: u32 = 1;
const CA_COMMON_NAME: &str = "CC Switch Cursor Takeover CA";
const CA_ORGANIZATION: &str = "CC Switch";
/// 根证书有效期与「临近过期则重新生成」的阈值。
const CA_VALIDITY_DAYS: i64 = 3650;
const CA_RENEW_BEFORE_DAYS: i64 = 30;
/// 叶子证书有效期。Chromium 拒绝有效期超过 398 天的证书，30 天留足余量。
const LEAF_VALIDITY_DAYS: i64 = 30;
const STORE_RELATIVE_PATH: &str = "cursor-gateway/ca/root-ca.json";

static CA_LOCK: Mutex<()> = Mutex::new(());

fn ca_error(detail: impl std::fmt::Display) -> AppError {
    AppError::Config(format!("Cursor gateway CA: {detail}"))
}

pub struct CaPaths {
    pub store: PathBuf,
}

impl CaPaths {
    pub fn from_data_dir(data_dir: &Path) -> Self {
        Self {
            store: data_dir.join(STORE_RELATIVE_PATH),
        }
    }

    pub fn new(store: PathBuf) -> Self {
        Self { store }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct StoredCa {
    version: u32,
    not_before: NaiveDate,
    not_after: NaiveDate,
    serial_hex: String,
    cert_sha256: String,
    cert_pem: String,
    key_pem: String,
}

/// 已加载的本地根证书，可反复签发叶子证书。
pub struct LocalCa {
    params: CertificateParams,
    key: KeyPair,
    cert_der: Vec<u8>,
    cert_pem: String,
}

/// 一张为指定主机签发的叶子证书。
pub struct IssuedLeaf {
    /// 叶子证书 DER 后接根证书 DER，TLS 握手时按此顺序发送。
    pub chain_der: Vec<Vec<u8>>,
    /// 叶子私钥（PKCS#8 DER）。
    pub key_der: Vec<u8>,
}

impl LocalCa {
    /// 读取已有根证书；不存在、损坏或临近过期时重新生成。
    ///
    /// 重新生成会让系统里已安装的旧根证书失效，调用方需重新做信任门禁。
    pub fn load_or_create(paths: &CaPaths) -> Result<Self, AppError> {
        let _guard = CA_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(stored) = read_store(&paths.store)? {
            let ca = Self::from_store(&stored)?;
            let today = Utc::now().date_naive();
            if stored.not_after > today + Duration::days(CA_RENEW_BEFORE_DAYS) {
                return Ok(ca);
            }
        }
        Self::generate(paths)
    }

    /// 强制生成一张新的根证书并覆盖落盘（轮换 CA 密钥）。
    ///
    /// 调用方负责在接管停止时调用，并清理旧证书的系统信任后安装新证书。
    pub fn regenerate(paths: &CaPaths) -> Result<Self, AppError> {
        let _guard = CA_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::generate(paths)
    }

    /// 交给 MITM 代理作为动态签发叶子证书的签发者。
    pub fn into_issuer(self) -> Issuer<'static, KeyPair> {
        Issuer::new(self.params, self.key)
    }

    pub fn cert_der(&self) -> &[u8] {
        &self.cert_der
    }

    pub fn cert_pem(&self) -> &str {
        &self.cert_pem
    }

    /// 为被接管域名签发叶子证书；域名不在接管范围内时拒绝签发。
    pub fn issue_leaf(&self, host: &str) -> Result<IssuedLeaf, AppError> {
        let host = normalize_host(host)?;
        if !is_intercept_host(&host) {
            return Err(ca_error(format!(
                "refusing to issue a certificate for {host}"
            )));
        }
        let key = KeyPair::generate().map_err(ca_error)?;
        let today = Utc::now().date_naive();
        let not_before = today - Duration::days(1);
        let not_after = today + Duration::days(LEAF_VALIDITY_DAYS);
        let mut dn = DistinguishedName::new();
        dn.push(DnType::CommonName, host.clone());
        let mut params = CertificateParams::new(vec![host.clone()]).map_err(ca_error)?;
        params.distinguished_name = dn;
        params.is_ca = IsCa::NoCa;
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        let (y, m, d) = ymd(not_before);
        params.not_before = date_time_ymd(y, m, d);
        let (y, m, d) = ymd(not_after);
        params.not_after = date_time_ymd(y, m, d);
        let issuer = Issuer::from_params(&self.params, &self.key);
        let cert = params.signed_by(&key, &issuer).map_err(ca_error)?;
        Ok(IssuedLeaf {
            chain_der: vec![cert.der().to_vec(), self.cert_der.clone()],
            key_der: key.serialize_der(),
        })
    }

    fn generate(paths: &CaPaths) -> Result<Self, AppError> {
        let key = KeyPair::generate().map_err(ca_error)?;
        let today = Utc::now().date_naive();
        let not_before = today - Duration::days(1);
        let not_after = today + Duration::days(CA_VALIDITY_DAYS);
        let serial = random_serial()?;
        let params = Self::build_params(not_before, not_after, &serial);
        let cert = params.self_signed(&key).map_err(ca_error)?;
        let cert_der = cert.der().to_vec();
        let cert_pem = cert.pem();
        let stored = StoredCa {
            version: STORE_VERSION,
            not_before,
            not_after,
            serial_hex: hex_encode(&serial),
            cert_sha256: sha256_hex(&cert_der),
            cert_pem: cert_pem.clone(),
            key_pem: key.serialize_pem(),
        };
        let json = serde_json::to_vec_pretty(&stored)
            .map_err(|error| ca_error(format!("serialize CA store: {error}")))?;
        atomic_write_private(&paths.store, &json)?;
        Ok(Self {
            params,
            key,
            cert_der,
            cert_pem,
        })
    }

    fn from_store(stored: &StoredCa) -> Result<Self, AppError> {
        if stored.version != STORE_VERSION {
            return Err(ca_error(format!(
                "unsupported CA store version {}",
                stored.version
            )));
        }
        let cert_der = decode_pem_certificate(&stored.cert_pem)?;
        if sha256_hex(&cert_der) != stored.cert_sha256 {
            return Err(ca_error(
                "stored root certificate does not match its checksum",
            ));
        }
        let serial = hex_decode(&stored.serial_hex)?;
        if serial.is_empty() {
            return Err(ca_error("stored root certificate has no serial number"));
        }
        let key = KeyPair::from_pem(&stored.key_pem).map_err(ca_error)?;
        Ok(Self {
            params: Self::build_params(stored.not_before, stored.not_after, &serial),
            key,
            cert_der,
            cert_pem: stored.cert_pem.clone(),
        })
    }

    fn build_params(
        not_before: NaiveDate,
        not_after: NaiveDate,
        serial: &[u8],
    ) -> CertificateParams {
        let mut dn = DistinguishedName::new();
        dn.push(DnType::OrganizationName, CA_ORGANIZATION);
        dn.push(DnType::CommonName, CA_COMMON_NAME);
        let mut params = CertificateParams::default();
        let (y, m, d) = ymd(not_before);
        params.not_before = date_time_ymd(y, m, d);
        let (y, m, d) = ymd(not_after);
        params.not_after = date_time_ymd(y, m, d);
        params.serial_number = Some(SerialNumber::from_slice(serial));
        params.distinguished_name = dn;
        params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        params.key_usages = vec![
            KeyUsagePurpose::KeyCertSign,
            KeyUsagePurpose::CrlSign,
            KeyUsagePurpose::DigitalSignature,
        ];
        params.name_constraints = Some(NameConstraints {
            permitted_subtrees: vec![GeneralSubtree::DnsName(INTERCEPT_DOMAIN.to_string())],
            excluded_subtrees: Vec::new(),
        });
        params
    }
}

fn ymd(date: NaiveDate) -> (i32, u8, u8) {
    (date.year(), date.month() as u8, date.day() as u8)
}

fn read_store(path: &Path) -> Result<Option<StoredCa>, AppError> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(AppError::io(path, error)),
    };
    let stored: StoredCa = serde_json::from_str(&text)
        .map_err(|error| ca_error(format!("parse CA store {}: {error}", path.display())))?;
    Ok(Some(stored))
}

fn normalize_host(host: &str) -> Result<String, AppError> {
    let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
    let valid = !host.is_empty()
        && host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        });
    if valid {
        Ok(host)
    } else {
        Err(ca_error(format!("invalid host name {host:?}")))
    }
}

fn random_serial() -> Result<Vec<u8>, AppError> {
    use ring::rand::SecureRandom;
    let mut bytes = [0u8; 16];
    ring::rand::SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| ca_error("generate serial number"))?;
    // 正数 ASN.1 INTEGER：最高位清零。
    bytes[0] &= 0x7f;
    if bytes[0] == 0 {
        bytes[0] = 0x01;
    }
    Ok(bytes.to_vec())
}

fn decode_pem_certificate(pem: &str) -> Result<Vec<u8>, AppError> {
    use base64::Engine as _;
    let mut body = String::new();
    let mut inside = false;
    for line in pem.lines() {
        let line = line.trim();
        if line == "-----BEGIN CERTIFICATE-----" {
            inside = true;
        } else if line == "-----END CERTIFICATE-----" {
            break;
        } else if inside {
            body.push_str(line);
        }
    }
    if body.is_empty() {
        return Err(ca_error("stored root certificate is empty"));
    }
    base64::engine::general_purpose::STANDARD
        .decode(body)
        .map_err(|error| ca_error(format!("decode stored root certificate: {error}")))
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn hex_decode(text: &str) -> Result<Vec<u8>, AppError> {
    if text.len() % 2 != 0 {
        return Err(ca_error("stored serial number has odd length"));
    }
    (0..text.len())
        .step_by(2)
        .map(|index| {
            u8::from_str_radix(&text[index..index + 2], 16)
                .map_err(|_| ca_error("stored serial number is not hexadecimal"))
        })
        .collect()
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex_encode(ring::digest::digest(&ring::digest::SHA256, bytes).as_ref())
}

/// 原子写入且仅当前用户可读（Unix 0600；Windows 继承用户目录 ACL）。
fn atomic_write_private(path: &Path, data: &[u8]) -> Result<(), AppError> {
    let parent = path
        .parent()
        .ok_or_else(|| ca_error(format!("CA store has no parent: {}", path.display())))?;
    fs::create_dir_all(parent).map_err(|error| AppError::io(parent, error))?;
    let mut temp = tempfile::Builder::new()
        .prefix(".root-ca-")
        .tempfile_in(parent)
        .map_err(|error| AppError::io(parent, error))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|error| AppError::io(path, error))?;
    }
    temp.write_all(data)
        .and_then(|_| temp.as_file().sync_all())
        .map_err(|error| AppError::io(path, error))?;
    temp.persist(path)
        .map_err(|error| AppError::io(path, error.error))?;
    Ok(())
}

/// 只读查询已落盘的根证书（不生成新证书）。
pub fn load_existing(paths: &CaPaths) -> Result<Option<LocalCa>, AppError> {
    let _guard = CA_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match read_store(&paths.store)? {
        Some(stored) => Ok(Some(LocalCa::from_store(&stored)?)),
        None => Ok(None),
    }
}

/// 已有根证书是否已被系统信任；尚未生成时返回 `None`。
pub fn trust_state(paths: &CaPaths) -> Result<Option<bool>, AppError> {
    Ok(load_existing(paths)?.map(|ca| is_trusted(ca.cert_der())))
}

/// 系统信任根里是否已有这张证书。
pub fn is_trusted(cert_der: &[u8]) -> bool {
    rustls_native_certs::load_native_certs()
        .certs
        .iter()
        .any(|cert| cert.as_ref() == cert_der)
}

/// 把根证书加入当前用户的受信任根存储（无需管理员权限）。
pub fn install_trust(cert_der: &[u8]) -> Result<(), AppError> {
    platform::install_trust(cert_der)
}

/// 从当前用户的受信任根存储中移除。[`is_trusted`] 为假时为空操作。
pub fn remove_trust(cert_der: &[u8]) -> Result<(), AppError> {
    platform::remove_trust(cert_der)
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::ffi::c_void;
    use std::ptr;
    use windows_sys::Win32::Security::Cryptography::{
        CertAddEncodedCertificateToStore, CertCloseStore, CertDeleteCertificateFromStore,
        CertFindCertificateInStore, CertOpenStore, CERT_FIND_SHA1_HASH, CERT_QUERY_ENCODING_TYPE,
        CERT_STORE_ADD_REPLACE_EXISTING, CERT_STORE_PROV_SYSTEM_W, CERT_SYSTEM_STORE_CURRENT_USER,
        HCERTSTORE, PKCS_7_ASN_ENCODING, X509_ASN_ENCODING,
    };

    const ENCODING: CERT_QUERY_ENCODING_TYPE = X509_ASN_ENCODING | PKCS_7_ASN_ENCODING;

    /// `CRYPT_HASH_BLOB` 的等价布局（windows-sys 未导出该结构名）。
    #[repr(C)]
    struct CryptHashBlob {
        cb_data: u32,
        pb_data: *mut u8,
    }

    struct Store(HCERTSTORE);

    impl Store {
        fn open_user_root() -> Result<Self, AppError> {
            // "Root"（UTF-16，含结尾 NUL）
            let name: [u16; 5] = [0x52, 0x6f, 0x6f, 0x74, 0];
            let handle = unsafe {
                CertOpenStore(
                    CERT_STORE_PROV_SYSTEM_W as windows_sys::core::PCSTR,
                    0,
                    0,
                    CERT_SYSTEM_STORE_CURRENT_USER,
                    name.as_ptr() as *const c_void,
                )
            };
            if handle.is_null() {
                return Err(AppError::Config(format!(
                    "open Windows current-user root store: {}",
                    std::io::Error::last_os_error()
                )));
            }
            Ok(Self(handle))
        }
    }

    impl Drop for Store {
        fn drop(&mut self) {
            unsafe {
                CertCloseStore(self.0, 0);
            }
        }
    }

    pub fn install_trust(cert_der: &[u8]) -> Result<(), AppError> {
        let len = u32::try_from(cert_der.len())
            .map_err(|_| AppError::Config("certificate too large".into()))?;
        let store = Store::open_user_root()?;
        let added = unsafe {
            CertAddEncodedCertificateToStore(
                store.0,
                ENCODING,
                cert_der.as_ptr(),
                len,
                CERT_STORE_ADD_REPLACE_EXISTING,
                ptr::null_mut(),
            )
        };
        if added == 0 {
            return Err(AppError::Config(format!(
                "add certificate to Windows current-user root store: {}",
                std::io::Error::last_os_error()
            )));
        }
        Ok(())
    }

    pub fn remove_trust(cert_der: &[u8]) -> Result<(), AppError> {
        let digest = ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, cert_der);
        let hash = CryptHashBlob {
            cb_data: digest.as_ref().len() as u32,
            pb_data: digest.as_ref().as_ptr() as *mut u8,
        };
        let store = Store::open_user_root()?;
        let context = unsafe {
            CertFindCertificateInStore(
                store.0,
                ENCODING,
                0,
                CERT_FIND_SHA1_HASH,
                &hash as *const CryptHashBlob as *const c_void,
                ptr::null(),
            )
        };
        if context.is_null() {
            // 证书本就不在存储里：卸载保持幂等。
            return Ok(());
        }
        // CertDeleteCertificateFromStore 会释放 context，不能再单独释放。
        let deleted = unsafe { CertDeleteCertificateFromStore(context) };
        if deleted == 0 {
            return Err(AppError::Config(format!(
                "remove certificate from Windows current-user root store: {}",
                std::io::Error::last_os_error()
            )));
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use std::process::Command;

    fn run_security(args: &[&str], cert_der: &[u8]) -> Result<(), AppError> {
        let mut file = tempfile::Builder::new()
            .suffix(".cer")
            .tempfile()
            .map_err(|error| AppError::Config(format!("create temp certificate: {error}")))?;
        file.write_all(cert_der)
            .and_then(|_| file.as_file().sync_all())
            .map_err(|error| AppError::Config(format!("write temp certificate: {error}")))?;
        let output = Command::new("/usr/bin/security")
            .args(args)
            .arg(file.path())
            .output()
            .map_err(|error| AppError::Config(format!("run /usr/bin/security: {error}")))?;
        if output.status.success() {
            Ok(())
        } else {
            Err(AppError::Config(format!(
                "/usr/bin/security {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&output.stderr).trim()
            )))
        }
    }

    pub fn install_trust(cert_der: &[u8]) -> Result<(), AppError> {
        // 写入当前用户的信任设置（-d 缺省即用户域），macOS 可能弹出授权框。
        run_security(&["add-trusted-cert", "-r", "trustRoot"], cert_der)
    }

    pub fn remove_trust(cert_der: &[u8]) -> Result<(), AppError> {
        if !is_trusted(cert_der) {
            return Ok(());
        }
        run_security(&["remove-trusted-cert"], cert_der)
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod platform {
    use super::*;

    const MANUAL: &str = "automatic CA trust installation is not supported on this platform; install the exported root certificate into the system trust store manually";

    pub fn install_trust(_cert_der: &[u8]) -> Result<(), AppError> {
        Err(AppError::Config(MANUAL.into()))
    }

    pub fn remove_trust(_cert_der: &[u8]) -> Result<(), AppError> {
        Err(AppError::Config(MANUAL.into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::client::danger::ServerCertVerifier;
    use rustls::client::WebPkiServerVerifier;
    use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
    use rustls::RootCertStore;
    use std::sync::Arc;

    fn ca(dir: &Path) -> LocalCa {
        LocalCa::load_or_create(&CaPaths::new(dir.join("root-ca.json"))).unwrap()
    }

    fn verifier(ca: &LocalCa) -> Arc<WebPkiServerVerifier> {
        let mut roots = RootCertStore::empty();
        roots
            .add(CertificateDer::from(ca.cert_der().to_vec()))
            .unwrap();
        WebPkiServerVerifier::builder_with_provider(
            Arc::new(roots),
            Arc::new(rustls::crypto::ring::default_provider()),
        )
        .build()
        .unwrap()
    }

    #[test]
    fn ca_is_generated_once_and_reloaded_from_disk() {
        let dir = tempfile::tempdir().unwrap();
        let first = ca(dir.path());
        let second = ca(dir.path());
        assert_eq!(first.cert_der(), second.cert_der());
        assert_eq!(first.cert_pem(), second.cert_pem());
        assert!(first.cert_pem().starts_with("-----BEGIN CERTIFICATE-----"));
        // 根证书携带名称约束扩展（OID 2.5.29.30）。
        assert!(first
            .cert_der()
            .windows(3)
            .any(|window| window == [0x55, 0x1d, 0x1e]));

        // 换一个路径会得到全新的密钥与证书。
        let other = ca(&dir.path().join("other"));
        assert_ne!(first.cert_der(), other.cert_der());
    }

    #[test]
    fn regenerate_rotates_certificate_and_persists_new_store() {
        let dir = tempfile::tempdir().unwrap();
        let paths = CaPaths::new(dir.path().join("root-ca.json"));
        let first = LocalCa::load_or_create(&paths).unwrap();
        let first_der = first.cert_der().to_vec();
        let second = LocalCa::regenerate(&paths).unwrap();
        assert_ne!(first_der, second.cert_der());
        // 再次加载应得到轮换后的证书，而不是旧证书。
        let reloaded = LocalCa::load_or_create(&paths).unwrap();
        assert_eq!(second.cert_der(), reloaded.cert_der());
    }

    #[test]
    fn only_intercept_hosts_get_certificates() {
        let dir = tempfile::tempdir().unwrap();
        let ca = ca(dir.path());
        assert!(ca.issue_leaf("api2.cursor.sh").is_ok());
        assert!(ca.issue_leaf("Cursor.SH.").is_ok());
        for host in [
            "evil.example.com",
            "cursor.sh.evil.com",
            "evilcursor.sh",
            "*.cursor.sh",
            "",
        ] {
            assert!(ca.issue_leaf(host).is_err(), "{host} must be rejected");
        }
    }

    #[test]
    fn leaf_validates_for_its_own_host_only() {
        let dir = tempfile::tempdir().unwrap();
        let ca = ca(dir.path());
        let leaf = ca.issue_leaf("api2.cursor.sh").unwrap();
        let verifier = verifier(&ca);
        let now = UnixTime::now();
        let end_entity = CertificateDer::from(leaf.chain_der[0].clone());
        let intermediates: Vec<CertificateDer<'static>> = leaf.chain_der[1..]
            .iter()
            .cloned()
            .map(CertificateDer::from)
            .collect();

        let name = ServerName::try_from("api2.cursor.sh".to_string()).unwrap();
        assert!(verifier
            .verify_server_cert(&end_entity, &intermediates, &name, &[], now)
            .is_ok());

        let other = ServerName::try_from("api3.cursor.sh".to_string()).unwrap();
        assert!(verifier
            .verify_server_cert(&end_entity, &intermediates, &other, &[], now)
            .is_err());
    }

    #[test]
    #[ignore = "modifies the OS trust store; run explicitly to verify platform trust plumbing"]
    fn platform_trust_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let ca = ca(dir.path());
        let cert_der = ca.cert_der();
        remove_trust(cert_der).unwrap();
        assert!(!is_trusted(cert_der));

        install_trust(cert_der).unwrap();
        assert!(is_trusted(cert_der));

        remove_trust(cert_der).unwrap();
        assert!(!is_trusted(cert_der));
        // 幂等：再次卸载不报错。
        remove_trust(cert_der).unwrap();
    }
}
