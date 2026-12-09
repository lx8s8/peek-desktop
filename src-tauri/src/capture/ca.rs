//! 扩展抓包根 CA 与动态站点证书签发引擎（纯 Rust + `ring`，零额外系统依赖）。
//!
//! 功能：
//! 1. 生成并持久化符合 RFC 5280、Apple iOS 13+ 与 Android 7+ 规范的 ECDSA P-256 X.509 v3 根 CA；
//! 2. 按目标域名或 IP 按需签发带 SAN 扩展的 365 天叶子证书，并做内存缓存；
//! 3. 计算与 OpenSSL `x509 -subject_hash_old` 完全一致的 Android 系统证书名（`<hash>.0`）；
//! 4. 生成供 iOS Safari 一键安装的 `.mobileconfig` 配置描述文件。

use base64::{Engine, engine::general_purpose::STANDARD as BASE64_STD};
use rand::RngCore;
use ring::{
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair},
};
use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    net::IpAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use time::{Duration, OffsetDateTime};

const CA_COMMON_NAME: &str = "Peek Desktop Capture Root CA";
const CA_ORG_NAME: &str = "Peek Desktop";
const CA_OU_NAME: &str = "Network Inspector";
const MAX_LEAF_CACHE_ENTRIES: usize = 512;

/// 对前端展示的根 CA 元信息快照。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaInfo {
    pub common_name: String,
    pub sha256_fingerprint: String,
    pub android_cert_hash: String,
    pub android_system_filename: String,
    pub not_before: String,
    pub not_after: String,
    pub storage_dir: String,
    pub pem_path: String,
    pub cer_path: String,
    pub mobileconfig_path: String,
    pub android_file_path: String,
}

/// 缓存的单站点动态签发证书与私钥（可直接供 `rustls` 使用）。
#[derive(Clone)]
pub struct CertifiedLeaf {
    pub cert_chain: Vec<CertificateDer<'static>>,
    pub private_key: Vec<u8>,
}

impl CertifiedLeaf {
    pub fn private_key_der(&self) -> PrivateKeyDer<'static> {
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.private_key.clone()))
    }
}

struct RootCaMaterial {
    ca_key_pair: EcdsaKeyPair,
    ca_cert_der: Vec<u8>,
    ca_cert_pem: String,
    ca_subject_der: Vec<u8>,
    ca_ski: [u8; 20],
    sha256_fingerprint: String,
    android_cert_hash: String,
    not_before: String,
    not_after: String,
    mobileconfig_xml: String,
}

/// 线程安全的 CA 与动态子证书管理器。
pub struct CaAuthority {
    storage_dir: PathBuf,
    root: Mutex<RootCaMaterial>,
    leaf_cache: Mutex<HashMap<String, Arc<CertifiedLeaf>>>,
}

impl CaAuthority {
    /// 从磁盘加载已有根 CA；若不存在或损坏则自动生成并落盘。
    pub fn load_or_create(storage_dir: PathBuf) -> Result<Self, String> {
        fs::create_dir_all(&storage_dir).map_err(|e| format!("创建证书目录失败: {e}"))?;
        let key_path = storage_dir.join("peek-root-ca.key.pem");
        let cert_path = storage_dir.join("peek-root-ca.pem");
        let meta_path = storage_dir.join("peek-root-ca.meta.json");

        let material = if key_path.is_file() && cert_path.is_file() {
            match load_existing_root(&key_path, &cert_path, &meta_path) {
                Ok(loaded) => loaded,
                Err(_) => create_and_persist_root(&storage_dir)?,
            }
        } else {
            create_and_persist_root(&storage_dir)?
        };

        // 确保衍生文件（.cer / .mobileconfig / <hash>.0）始终与当前根 CA 同步。
        persist_derived_files(&storage_dir, &material)?;

        Ok(Self {
            storage_dir,
            root: Mutex::new(material),
            leaf_cache: Mutex::new(HashMap::new()),
        })
    }

    /// 重新签发全新根 CA 并清空动态子证书缓存。
    pub fn regenerate(&self) -> Result<CaInfo, String> {
        let fresh = create_and_persist_root(&self.storage_dir)?;
        persist_derived_files(&self.storage_dir, &fresh)?;
        {
            let mut root = self.root.lock().map_err(|_| "internalError")?;
            // 清理旧的 `<old_hash>.0` 避免目录残留混淆
            let old_android_file = self
                .storage_dir
                .join(format!("{}.0", root.android_cert_hash));
            if old_android_file.exists() && root.android_cert_hash != fresh.android_cert_hash {
                let _ = fs::remove_file(old_android_file);
            }
            *root = fresh;
        }
        if let Ok(mut cache) = self.leaf_cache.lock() {
            cache.clear();
        }
        self.info()
    }

    pub fn info(&self) -> Result<CaInfo, String> {
        let root = self.root.lock().map_err(|_| "internalError")?;
        let android_system_filename = format!("{}.0", root.android_cert_hash);
        Ok(CaInfo {
            common_name: CA_COMMON_NAME.to_owned(),
            sha256_fingerprint: root.sha256_fingerprint.clone(),
            android_cert_hash: root.android_cert_hash.clone(),
            android_system_filename: android_system_filename.clone(),
            not_before: root.not_before.clone(),
            not_after: root.not_after.clone(),
            storage_dir: self.storage_dir.to_string_lossy().into_owned(),
            pem_path: self
                .storage_dir
                .join("peek-root-ca.pem")
                .to_string_lossy()
                .into_owned(),
            cer_path: self
                .storage_dir
                .join("peek-root-ca.cer")
                .to_string_lossy()
                .into_owned(),
            mobileconfig_path: self
                .storage_dir
                .join("peek-root-ca.mobileconfig")
                .to_string_lossy()
                .into_owned(),
            android_file_path: self
                .storage_dir
                .join(android_system_filename)
                .to_string_lossy()
                .into_owned(),
        })
    }

    pub fn ca_cert_der(&self) -> Result<Vec<u8>, String> {
        Ok(self
            .root
            .lock()
            .map_err(|_| "internalError")?
            .ca_cert_der
            .clone())
    }

    pub fn ca_cert_pem(&self) -> Result<String, String> {
        Ok(self
            .root
            .lock()
            .map_err(|_| "internalError")?
            .ca_cert_pem
            .clone())
    }

    pub fn mobileconfig_xml(&self) -> Result<String, String> {
        Ok(self
            .root
            .lock()
            .map_err(|_| "internalError")?
            .mobileconfig_xml
            .clone())
    }

    pub fn android_cert_hash(&self) -> Result<String, String> {
        Ok(self
            .root
            .lock()
            .map_err(|_| "internalError")?
            .android_cert_hash
            .clone())
    }

    /// 导出根 CA 证书到用户指定路径（支持 `.pem` / `.cer` / `.crt` / `.mobileconfig` / `.0`）。
    pub fn export_to(&self, dest: &Path, format: &str) -> Result<PathBuf, String> {
        let root = self.root.lock().map_err(|_| "internalError")?;
        match format {
            "cer" | "crt" | "der" => fs::write(dest, &root.ca_cert_der),
            "mobileconfig" => fs::write(dest, root.mobileconfig_xml.as_bytes()),
            "android" | "0" => fs::write(dest, root.ca_cert_pem.as_bytes()),
            _ => fs::write(dest, root.ca_cert_pem.as_bytes()),
        }
        .map_err(|e| format!("导出证书失败: {e}"))?;
        Ok(dest.to_path_buf())
    }

    /// 获取或按需签发指定域名 / IP 的服务器证书（带 SAN 扩展与完整 CA 链）。
    pub fn cert_for_host(&self, host: &str) -> Result<Arc<CertifiedLeaf>, String> {
        let normalized = normalize_host_for_cert(host);
        if normalized.is_empty() {
            return Err("invalidHost".into());
        }
        if let Ok(cache) = self.leaf_cache.lock()
            && let Some(hit) = cache.get(&normalized)
        {
            return Ok(Arc::clone(hit));
        }

        let leaf = {
            let root = self.root.lock().map_err(|_| "internalError")?;
            sign_leaf_certificate(&root, &normalized)?
        };
        let leaf = Arc::new(leaf);

        if let Ok(mut cache) = self.leaf_cache.lock() {
            if cache.len() >= MAX_LEAF_CACHE_ENTRIES {
                cache.clear();
            }
            cache.insert(normalized, Arc::clone(&leaf));
        }
        Ok(leaf)
    }
}

fn normalize_host_for_cert(host: &str) -> String {
    host.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

fn load_existing_root(
    key_path: &Path,
    cert_path: &Path,
    meta_path: &Path,
) -> Result<RootCaMaterial, String> {
    let key_pem = fs::read_to_string(key_path).map_err(|e| e.to_string())?;
    let cert_pem = fs::read_to_string(cert_path).map_err(|e| e.to_string())?;
    let ca_key_pkcs8 = decode_pem(&key_pem, "PRIVATE KEY")?;
    let ca_cert_der = decode_pem(&cert_pem, "CERTIFICATE")?;
    let rng = SystemRandom::new();
    let ca_key_pair =
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &ca_key_pkcs8, &rng)
            .map_err(|_| "invalidCaKey")?;
    let ca_subject_der = build_name_der(CA_COMMON_NAME, Some(CA_ORG_NAME), Some(CA_OU_NAME));
    let ca_ski = compute_ski(ca_key_pair.public_key().as_ref());
    let sha256_fingerprint = format_sha256_fingerprint(&ca_cert_der);
    let android_cert_hash = openssl_subject_hash_old(&ca_subject_der);

    let (not_before, not_after) = fs::read_to_string(meta_path)
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| {
            Some((
                v["notBefore"].as_str()?.to_owned(),
                v["notAfter"].as_str()?.to_owned(),
            ))
        })
        .unwrap_or_else(|| ("2025-01-01T00:00:00Z".into(), "2035-01-01T00:00:00Z".into()));

    let mobileconfig_xml = build_ios_mobileconfig(&ca_cert_der, &sha256_fingerprint);

    Ok(RootCaMaterial {
        ca_key_pair,
        ca_cert_der,
        ca_cert_pem: cert_pem,
        ca_subject_der,
        ca_ski,
        sha256_fingerprint,
        android_cert_hash,
        not_before,
        not_after,
        mobileconfig_xml,
    })
}

fn create_and_persist_root(storage_dir: &Path) -> Result<RootCaMaterial, String> {
    let rng = SystemRandom::new();
    let pkcs8_doc = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)
        .map_err(|_| "生成 CA 密钥对失败")?;
    let ca_key_pkcs8 = pkcs8_doc.as_ref().to_vec();
    let ca_key_pair =
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &ca_key_pkcs8, &rng)
            .map_err(|_| "加载新建 CA 密钥对失败")?;

    let now = OffsetDateTime::now_utc();
    let not_before_dt = now - Duration::days(1);
    let not_after_dt = now + Duration::days(3650);
    let not_before = format_rfc3339(not_before_dt);
    let not_after = format_rfc3339(not_after_dt);

    let ca_subject_der = build_name_der(CA_COMMON_NAME, Some(CA_ORG_NAME), Some(CA_OU_NAME));
    let ca_pub_bytes = ca_key_pair.public_key().as_ref();
    let ca_ski = compute_ski(ca_pub_bytes);

    let basic_constraints = der_sequence(&[der_bool(true), der_integer_u64(0)]);
    // KeyUsage: bit 5 = keyCertSign, bit 6 = cRLSign -> 0b0000_0110 = 0x06，unused bits = 1
    let key_usage = der_bit_string(1, &[0x06]);
    let ski_ext_val = der_octet_string(&ca_ski);

    let extensions = der_explicit_tag(
        3,
        &der_sequence(&[
            der_extension(OID_BASIC_CONSTRAINTS, true, &basic_constraints),
            der_extension(OID_KEY_USAGE, true, &key_usage),
            der_extension(OID_SUBJECT_KEY_ID, false, &ski_ext_val),
        ]),
    );

    let tbs = build_tbs_certificate(
        &random_serial_number(),
        &ca_subject_der,
        &ca_subject_der,
        not_before_dt,
        not_after_dt,
        ca_pub_bytes,
        &extensions,
    );
    let ca_cert_der = sign_tbs_ecdsa_sha256(&ca_key_pair, &tbs)?;
    let ca_cert_pem = encode_pem("CERTIFICATE", &ca_cert_der);
    let ca_key_pem = encode_pem("PRIVATE KEY", &ca_key_pkcs8);
    let sha256_fingerprint = format_sha256_fingerprint(&ca_cert_der);
    let android_cert_hash = openssl_subject_hash_old(&ca_subject_der);
    let mobileconfig_xml = build_ios_mobileconfig(&ca_cert_der, &sha256_fingerprint);

    fs::write(
        storage_dir.join("peek-root-ca.key.pem"),
        ca_key_pem.as_bytes(),
    )
    .map_err(|e| format!("写入 CA 私钥失败: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(
            storage_dir.join("peek-root-ca.key.pem"),
            fs::Permissions::from_mode(0o600),
        );
    }
    fs::write(storage_dir.join("peek-root-ca.pem"), ca_cert_pem.as_bytes())
        .map_err(|e| format!("写入 CA 证书失败: {e}"))?;
    let meta = serde_json::json!({
        "notBefore": not_before,
        "notAfter": not_after,
        "fingerprint": sha256_fingerprint,
        "androidCertHash": android_cert_hash,
    });
    let _ = fs::write(
        storage_dir.join("peek-root-ca.meta.json"),
        serde_json::to_string_pretty(&meta).unwrap_or_default(),
    );

    Ok(RootCaMaterial {
        ca_key_pair,
        ca_cert_der,
        ca_cert_pem,
        ca_subject_der,
        ca_ski,
        sha256_fingerprint,
        android_cert_hash,
        not_before,
        not_after,
        mobileconfig_xml,
    })
}

fn persist_derived_files(storage_dir: &Path, material: &RootCaMaterial) -> Result<(), String> {
    fs::write(storage_dir.join("peek-root-ca.cer"), &material.ca_cert_der)
        .map_err(|e| format!("写入 DER 证书失败: {e}"))?;
    fs::write(
        storage_dir.join("peek-root-ca.mobileconfig"),
        material.mobileconfig_xml.as_bytes(),
    )
    .map_err(|e| format!("写入 iOS 描述文件失败: {e}"))?;
    fs::write(
        storage_dir.join(format!("{}.0", material.android_cert_hash)),
        material.ca_cert_pem.as_bytes(),
    )
    .map_err(|e| format!("写入 Android 系统证书文件失败: {e}"))?;
    Ok(())
}

fn sign_leaf_certificate(root: &RootCaMaterial, host: &str) -> Result<CertifiedLeaf, String> {
    let rng = SystemRandom::new();
    let leaf_pkcs8_doc = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)
        .map_err(|_| "生成站点密钥失败")?;
    let leaf_key_pkcs8 = leaf_pkcs8_doc.as_ref().to_vec();
    let leaf_key_pair =
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &leaf_key_pkcs8, &rng)
            .map_err(|_| "加载站点密钥失败")?;

    // Apple iOS 13+ / macOS 10.15+ 严格要求服务器叶子证书有效期不超过 398 天。
    let now = OffsetDateTime::now_utc();
    let not_before_dt = now - Duration::days(1);
    let not_after_dt = now + Duration::days(365);

    let subject_der = build_name_der(host, Some(CA_ORG_NAME), None);
    let leaf_pub = leaf_key_pair.public_key().as_ref();

    let basic_constraints = der_sequence(&[]);
    // KeyUsage: bit 0 = digitalSignature (0x80, unused bits = 7)
    let key_usage = der_bit_string(7, &[0x80]);
    // ExtendedKeyUsage: id-kp-serverAuth
    let eku = der_sequence(&[der_oid(OID_EKU_SERVER_AUTH)]);
    // AuthorityKeyIdentifier: [0] IMPLICIT KeyIdentifier
    let aki = der_sequence(&[der_implicit_primitive(0, &root.ca_ski)]);
    // SubjectAlternativeName: IP 地址走 [7] iPAddress，域名走 [2] dNSName
    let san_entry = if let Ok(ip) = host.parse::<IpAddr>() {
        match ip {
            IpAddr::V4(v4) => der_implicit_primitive(7, &v4.octets()),
            IpAddr::V6(v6) => der_implicit_primitive(7, &v6.octets()),
        }
    } else {
        der_implicit_primitive(2, host.as_bytes())
    };
    let san = der_sequence(&[san_entry]);

    let extensions = der_explicit_tag(
        3,
        &der_sequence(&[
            der_extension(OID_BASIC_CONSTRAINTS, true, &basic_constraints),
            der_extension(OID_KEY_USAGE, true, &key_usage),
            der_extension(OID_EXT_KEY_USAGE, false, &eku),
            der_extension(OID_SUBJECT_ALT_NAME, false, &san),
            der_extension(OID_AUTH_KEY_ID, false, &aki),
        ]),
    );

    let tbs = build_tbs_certificate(
        &random_serial_number(),
        &root.ca_subject_der,
        &subject_der,
        not_before_dt,
        not_after_dt,
        leaf_pub,
        &extensions,
    );
    let leaf_cert_der = sign_tbs_ecdsa_sha256(&root.ca_key_pair, &tbs)?;

    Ok(CertifiedLeaf {
        cert_chain: vec![
            CertificateDer::from(leaf_cert_der),
            CertificateDer::from(root.ca_cert_der.clone()),
        ],
        private_key: leaf_key_pkcs8,
    })
}

fn build_tbs_certificate(
    serial_bytes: &[u8],
    issuer_der: &[u8],
    subject_der: &[u8],
    not_before: OffsetDateTime,
    not_after: OffsetDateTime,
    uncompressed_p256_pub: &[u8],
    extensions_der: &[u8],
) -> Vec<u8> {
    // version [0] EXPLICIT INTEGER v3 (2)
    let version = der_explicit_tag(0, &der_integer_u64(2));
    let serial = der_integer_positive_bytes(serial_bytes);
    let sig_alg = der_ecdsa_sha256_alg_id();
    let validity = der_sequence(&[der_time(not_before), der_time(not_after)]);
    let spki = der_sequence(&[
        der_sequence(&[der_oid(OID_EC_PUBLIC_KEY), der_oid(OID_PRIME256V1)]),
        der_bit_string(0, uncompressed_p256_pub),
    ]);
    der_sequence(&[
        version,
        serial,
        sig_alg,
        issuer_der.to_vec(),
        validity,
        subject_der.to_vec(),
        spki,
        extensions_der.to_vec(),
    ])
}

fn sign_tbs_ecdsa_sha256(key_pair: &EcdsaKeyPair, tbs: &[u8]) -> Result<Vec<u8>, String> {
    let rng = SystemRandom::new();
    let sig = key_pair.sign(&rng, tbs).map_err(|_| "ECDSA 证书签名失败")?;
    Ok(der_sequence(&[
        tbs.to_vec(),
        der_ecdsa_sha256_alg_id(),
        der_bit_string(0, sig.as_ref()),
    ]))
}

fn random_serial_number() -> [u8; 16] {
    let mut buf = [0u8; 16];
    rand::rng().fill_bytes(&mut buf);
    // 保证首位非零且最高位为 0（正整数且无多余前导零）
    buf[0] = (buf[0] & 0x7f) | 0x01;
    buf
}

fn compute_ski(pub_bytes: &[u8]) -> [u8; 20] {
    let digest = Sha256::digest(pub_bytes);
    let mut out = [0u8; 20];
    out.copy_from_slice(&digest[..20]);
    out
}

fn format_sha256_fingerprint(der: &[u8]) -> String {
    Sha256::digest(der)
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

fn format_rfc3339(dt: OffsetDateTime) -> String {
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        dt.year(),
        dt.month() as u8,
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second()
    )
}

/// 生成 iOS / macOS 一键安装描述文件（`.mobileconfig`）。
fn build_ios_mobileconfig(cert_der: &[u8], fingerprint: &str) -> String {
    let b64 = BASE64_STD.encode(cert_der);
    let wrapped = b64
        .as_bytes()
        .chunks(64)
        .map(|c| format!("                {}", std::str::from_utf8(c).unwrap_or("")))
        .collect::<Vec<_>>()
        .join("\n");
    let cert_uuid = deterministic_uuid("peek-capture-cert", fingerprint);
    let profile_uuid = deterministic_uuid("peek-capture-profile", fingerprint);
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>PayloadContent</key>
    <array>
        <dict>
            <key>PayloadCertificateFileName</key>
            <string>peek-root-ca.cer</string>
            <key>PayloadContent</key>
            <data>
{wrapped}
            </data>
            <key>PayloadDescription</key>
            <string>Peek Desktop HTTPS 抓包调试根证书（仅用于受控开发与测试设备）。</string>
            <key>PayloadDisplayName</key>
            <string>{CA_COMMON_NAME}</string>
            <key>PayloadIdentifier</key>
            <string>dev.peek.desktop.capture.ca.cert</string>
            <key>PayloadType</key>
            <string>com.apple.security.root</string>
            <key>PayloadUUID</key>
            <string>{cert_uuid}</string>
            <key>PayloadVersion</key>
            <integer>1</integer>
        </dict>
    </array>
    <key>PayloadDescription</key>
    <string>安装后请在「设置 → 通用 → 关于本机 → 证书信任设置」中启用完全信任，即可解密 HTTPS 调试流量。</string>
    <key>PayloadDisplayName</key>
    <string>{CA_COMMON_NAME}</string>
    <key>PayloadIdentifier</key>
    <string>dev.peek.desktop.capture.ca.profile</string>
    <key>PayloadOrganization</key>
    <string>{CA_ORG_NAME}</string>
    <key>PayloadRemovalDisallowed</key>
    <false/>
    <key>PayloadType</key>
    <string>Configuration</string>
    <key>PayloadUUID</key>
    <string>{profile_uuid}</string>
    <key>PayloadVersion</key>
    <integer>1</integer>
</dict>
</plist>
"#
    )
}

fn deterministic_uuid(namespace: &str, seed: &str) -> String {
    let digest = Sha256::digest(format!("{namespace}:{seed}").as_bytes());
    format!(
        "{:02X}{:02X}{:02X}{:02X}-{:02X}{:02X}-4{:01X}{:02X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
        digest[0],
        digest[1],
        digest[2],
        digest[3],
        digest[4],
        digest[5],
        digest[6] & 0x0f,
        digest[7],
        (digest[8] & 0x3f) | 0x80,
        digest[9],
        digest[10],
        digest[11],
        digest[12],
        digest[13],
        digest[14],
        digest[15]
    )
}

// =============================================================================
// 精简 ASN.1 DER 编码与 PEM 编解码原语
// =============================================================================

const OID_COMMON_NAME: &[u64] = &[2, 5, 4, 3];
const OID_ORG_NAME: &[u64] = &[2, 5, 4, 10];
const OID_OU_NAME: &[u64] = &[2, 5, 4, 11];
const OID_EC_PUBLIC_KEY: &[u64] = &[1, 2, 840, 10045, 2, 1];
const OID_PRIME256V1: &[u64] = &[1, 2, 840, 10045, 3, 1, 7];
const OID_ECDSA_SHA256: &[u64] = &[1, 2, 840, 10045, 4, 3, 2];
const OID_SUBJECT_KEY_ID: &[u64] = &[2, 5, 29, 14];
const OID_KEY_USAGE: &[u64] = &[2, 5, 29, 15];
const OID_SUBJECT_ALT_NAME: &[u64] = &[2, 5, 29, 17];
const OID_BASIC_CONSTRAINTS: &[u64] = &[2, 5, 29, 19];
const OID_AUTH_KEY_ID: &[u64] = &[2, 5, 29, 35];
const OID_EXT_KEY_USAGE: &[u64] = &[2, 5, 29, 37];
const OID_EKU_SERVER_AUTH: &[u64] = &[1, 3, 6, 1, 5, 5, 7, 3, 1];

fn der_wrap(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(content.len() + 6);
    out.push(tag);
    let len = content.len();
    if len < 0x80 {
        out.push(len as u8);
    } else if len <= 0xff {
        out.push(0x81);
        out.push(len as u8);
    } else if len <= 0xffff {
        out.push(0x82);
        out.push((len >> 8) as u8);
        out.push((len & 0xff) as u8);
    } else {
        out.push(0x83);
        out.push((len >> 16) as u8);
        out.push(((len >> 8) & 0xff) as u8);
        out.push((len & 0xff) as u8);
    }
    out.extend_from_slice(content);
    out
}

fn der_sequence(items: &[Vec<u8>]) -> Vec<u8> {
    let mut body = Vec::new();
    for item in items {
        body.extend_from_slice(item);
    }
    der_wrap(0x30, &body)
}

fn der_set(items: &[Vec<u8>]) -> Vec<u8> {
    let mut body = Vec::new();
    for item in items {
        body.extend_from_slice(item);
    }
    der_wrap(0x31, &body)
}

fn der_bool(val: bool) -> Vec<u8> {
    der_wrap(0x01, &[if val { 0xff } else { 0x00 }])
}

fn der_integer_u64(val: u64) -> Vec<u8> {
    let bytes = val.to_be_bytes();
    let first_nz = bytes.iter().position(|&b| b != 0).unwrap_or(7);
    der_integer_positive_bytes(&bytes[first_nz..])
}

fn der_integer_positive_bytes(raw: &[u8]) -> Vec<u8> {
    let stripped = match raw.iter().position(|&b| b != 0) {
        Some(idx) => &raw[idx..],
        None => &[0u8],
    };
    let mut body = Vec::with_capacity(stripped.len() + 1);
    if stripped[0] & 0x80 != 0 {
        body.push(0x00);
    }
    body.extend_from_slice(stripped);
    der_wrap(0x02, &body)
}

fn der_bit_string(unused_bits: u8, bytes: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(bytes.len() + 1);
    body.push(unused_bits);
    body.extend_from_slice(bytes);
    der_wrap(0x03, &body)
}

fn der_octet_string(bytes: &[u8]) -> Vec<u8> {
    der_wrap(0x04, bytes)
}

fn der_utf8_string(s: &str) -> Vec<u8> {
    der_wrap(0x0c, s.as_bytes())
}

fn der_oid(arcs: &[u64]) -> Vec<u8> {
    let mut body = Vec::new();
    if arcs.len() >= 2 {
        body.push((arcs[0] * 40 + arcs[1]) as u8);
        for &arc in &arcs[2..] {
            if arc == 0 {
                body.push(0);
            } else {
                let mut chunks = Vec::new();
                let mut v = arc;
                while v > 0 {
                    chunks.push((v & 0x7f) as u8);
                    v >>= 7;
                }
                chunks.reverse();
                for (idx, chunk) in chunks.iter().enumerate() {
                    if idx + 1 < chunks.len() {
                        body.push(chunk | 0x80);
                    } else {
                        body.push(*chunk);
                    }
                }
            }
        }
    }
    der_wrap(0x06, &body)
}

fn der_explicit_tag(tag_num: u8, inner: &[u8]) -> Vec<u8> {
    der_wrap(0xa0 | tag_num, inner)
}

fn der_implicit_primitive(tag_num: u8, bytes: &[u8]) -> Vec<u8> {
    der_wrap(0x80 | tag_num, bytes)
}

fn der_ecdsa_sha256_alg_id() -> Vec<u8> {
    // RFC 5758：ecdsa-with-SHA256 必须省略 parameters（不能附带 NULL）
    der_sequence(&[der_oid(OID_ECDSA_SHA256)])
}

fn der_time(dt: OffsetDateTime) -> Vec<u8> {
    let year = dt.year();
    if (1950..=2049).contains(&year) {
        let s = format!(
            "{:02}{:02}{:02}{:02}{:02}{:02}Z",
            year % 100,
            dt.month() as u8,
            dt.day(),
            dt.hour(),
            dt.minute(),
            dt.second()
        );
        der_wrap(0x17, s.as_bytes())
    } else {
        let s = format!(
            "{:04}{:02}{:02}{:02}{:02}{:02}Z",
            year,
            dt.month() as u8,
            dt.day(),
            dt.hour(),
            dt.minute(),
            dt.second()
        );
        der_wrap(0x18, s.as_bytes())
    }
}

fn der_extension(oid: &[u64], critical: bool, value_der: &[u8]) -> Vec<u8> {
    let mut fields = vec![der_oid(oid)];
    if critical {
        fields.push(der_bool(true));
    }
    fields.push(der_octet_string(value_der));
    der_sequence(&fields)
}

fn build_name_der(cn: &str, org: Option<&str>, ou: Option<&str>) -> Vec<u8> {
    let mut rdns = Vec::new();
    if let Some(o) = org {
        rdns.push(der_set(&[der_sequence(&[
            der_oid(OID_ORG_NAME),
            der_utf8_string(o),
        ])]));
    }
    if let Some(u) = ou {
        rdns.push(der_set(&[der_sequence(&[
            der_oid(OID_OU_NAME),
            der_utf8_string(u),
        ])]));
    }
    rdns.push(der_set(&[der_sequence(&[
        der_oid(OID_COMMON_NAME),
        der_utf8_string(cn),
    ])]));
    der_sequence(&rdns)
}

fn encode_pem(label: &str, der: &[u8]) -> String {
    let b64 = BASE64_STD.encode(der);
    let mut out = format!("-----BEGIN {label}-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(chunk).unwrap_or(""));
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

fn decode_pem(pem: &str, expected_label: &str) -> Result<Vec<u8>, String> {
    let begin = format!("-----BEGIN {expected_label}-----");
    let end = format!("-----END {expected_label}-----");
    let mut inside = false;
    let mut b64 = String::new();
    for line in pem.lines() {
        let trimmed = line.trim();
        if trimmed == begin {
            inside = true;
            continue;
        }
        if trimmed == end {
            break;
        }
        if inside {
            b64.push_str(trimmed);
        }
    }
    if b64.is_empty() {
        return Err(format!("missing PEM block {expected_label}"));
    }
    BASE64_STD
        .decode(b64.as_bytes())
        .map_err(|e| format!("invalid PEM base64: {e}"))
}

// =============================================================================
// OpenSSL `subject_hash_old`（Android 系统证书 `<hash>.0` 标准算法：MD5 前 4 字节小端序）
// =============================================================================

pub fn openssl_subject_hash_old(subject_der: &[u8]) -> String {
    let digest = md5_rfc1321(subject_der);
    let val = u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]]);
    format!("{val:08x}")
}

fn md5_rfc1321(input: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];

    let mut msg = input.to_vec();
    let orig_bit_len = (input.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&orig_bit_len.to_le_bytes());

    let mut a0: u32 = 0x67452301;
    let mut b0: u32 = 0xefcdab89;
    let mut c0: u32 = 0x98badcfe;
    let mut d0: u32 = 0x10325476;

    for chunk in msg.chunks_exact(64) {
        let mut m = [0u32; 16];
        for (i, word) in m.iter_mut().enumerate() {
            let off = i * 4;
            *word =
                u32::from_le_bytes([chunk[off], chunk[off + 1], chunk[off + 2], chunk[off + 3]]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            let sum = a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(m[g]);
            b = b.wrapping_add(sum.rotate_left(S[i]));
            a = temp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::RootCertStore;
    use std::sync::Arc;

    #[test]
    fn md5_matches_rfc1321_vectors() {
        let hex = |bytes: [u8; 16]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert_eq!(hex(md5_rfc1321(b"")), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(hex(md5_rfc1321(b"abc")), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            hex(md5_rfc1321(b"message digest")),
            "f96b697d7cb7938d525a2f31aaf161d0"
        );
    }

    #[test]
    fn generates_valid_ca_and_leaf_verified_by_rustls() {
        let dir = tempfile::tempdir().unwrap();
        let authority = CaAuthority::load_or_create(dir.path().to_path_buf()).unwrap();
        let info = authority.info().unwrap();
        assert_eq!(info.android_cert_hash.len(), 8);
        assert!(Path::new(&info.pem_path).is_file());
        assert!(Path::new(&info.cer_path).is_file());
        assert!(Path::new(&info.mobileconfig_path).is_file());
        assert!(Path::new(&info.android_file_path).is_file());

        // 验证生成的根 CA 与动态域名证书能够被 rustls 正常构建 ServerConfig 与 ClientConfig
        let leaf = authority.cert_for_host("api.example.test").unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let _server_cfg = rustls::ServerConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(leaf.cert_chain.clone(), leaf.private_key_der())
            .expect("rustls 必须接受签发的叶子证书");

        let mut roots = RootCertStore::empty();
        roots
            .add(CertificateDer::from(authority.ca_cert_der().unwrap()))
            .expect("rustls RootCertStore 必须接受生成的根 CA");
        let _client_cfg = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();

        // 验证 IP 类型 SAN 证书也能正确签发
        let ip_leaf = authority.cert_for_host("127.0.0.1").unwrap();
        assert_eq!(ip_leaf.cert_chain.len(), 2);

        // 验证二次加载持久化一致性
        let reloaded = CaAuthority::load_or_create(dir.path().to_path_buf()).unwrap();
        assert_eq!(
            reloaded.info().unwrap().sha256_fingerprint,
            info.sha256_fingerprint
        );
    }
}
