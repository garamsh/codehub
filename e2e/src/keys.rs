//! The throwaway key material of the e2e stacks, written into one directory, every file readable
//! by the owner alone: garam's token signing key, the key codehub signs its client assertions with,
//! the ES256 key codehub signs registry tokens with and the JWKS that names its public half for the
//! image registry (ADR 0053), a second key no service principal holds, the service keys file that
//! registers codehub's public key with garam, the key-encryption key of the machine listener, the
//! development key the api seals Cowork under, a certificate authority with the certificate both
//! TLS listeners serve, and the SPIFFE trust bundle of `example.org` with the X.509-SVIDs of the
//! zot that serves mTLS and of its client. Nothing here is committed or printed.

use std::error::Error;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::{Duration, SystemTime};

use aws_lc_rs::rand;
use aws_lc_rs::signature::{KeyPair as _, RsaKeyPair};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    Issuer, KeyPair, KeyUsagePurpose, PKCS_ECDSA_P256_SHA256, PKCS_RSA_SHA256, RsaKeySize, SanType,
};
use serde_json::json;
use sha2::{Digest, Sha256};

/// The public exponent 65537 as base64url, the `e` of every key generated here.
const EXPONENT: &str = "AQAB";

/// The lifetime of the certificates.
const VALIDITY: Duration = Duration::from_secs(2 * 24 * 60 * 60);

/// Writes every key file into `dir`, which exists and holds none of them.
///
/// # Errors
///
/// Fails where a key cannot be generated or a file cannot be created, a file of the same name
/// included.
pub fn write_keys(dir: &Path) -> Result<(), Box<dyn Error>> {
    for name in ["signing", "other"] {
        let key = KeyPair::generate_rsa_for(&PKCS_RSA_SHA256, RsaKeySize::_2048)?;
        write(dir, &format!("{name}.pem"), &key.serialize_pem())?;
    }

    let codehub = KeyPair::generate_rsa_for(&PKCS_RSA_SHA256, RsaKeySize::_2048)?;
    write(dir, "codehub.pem", &codehub.serialize_pem())?;
    let modulus = RsaKeyPair::from_pkcs8(&codehub.serialize_der())?
        .public_key()
        .modulus()
        .big_endian_without_leading_zero()
        .to_vec();
    let kid = thumbprint(&modulus);
    write(dir, "codehub.kid", &kid)?;
    let service_keys = json!({"codehub": {"keys": [{
        "kty": "RSA", "use": "sig", "alg": "RS256", "kid": kid,
        "n": URL_SAFE_NO_PAD.encode(&modulus), "e": EXPONENT,
    }]}});
    write(dir, "service-keys.json", &format!("{service_keys}\n"))?;

    // The registry's token key: its private half is codehub's, its public half the registry's JWKS.
    let registry = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
    write(dir, "registry.pem", &registry.serialize_pem())?;
    let point = registry.public_key_raw();
    // An uncompressed point: 0x04, then the 32-byte x and y.
    let (_, coordinates) = point
        .split_first()
        .ok_or("the registry key has no public point")?;
    let (x, y) = coordinates
        .split_at_checked(32)
        .ok_or("the registry key's public point is short")?;
    let (x, y) = (URL_SAFE_NO_PAD.encode(x), URL_SAFE_NO_PAD.encode(y));
    let registry_kid = ec_thumbprint(&x, &y);
    write(dir, "registry.kid", &registry_kid)?;
    let jwks = json!({"keys": [{
        "kty": "EC", "use": "sig", "alg": "ES256", "kid": registry_kid,
        "crv": "P-256", "x": x, "y": y,
    }]});
    write(dir, "registry-jwks.json", &format!("{jwks}\n"))?;

    for name in ["kek", "cowork"] {
        let mut key = [0u8; 32];
        rand::fill(&mut key)?;
        let key: String = key.iter().map(|byte| format!("{byte:02x}")).collect();
        write(dir, &format!("{name}.hex"), &format!("{key}\n"))?;
    }

    let now = SystemTime::now();
    let not_after = now + VALIDITY;

    let ca_key = KeyPair::generate()?;
    let mut ca = CertificateParams::default();
    ca.distinguished_name = common_name("codehub garam e2e");
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    ca.not_before = now.into();
    ca.not_after = not_after.into();
    let ca_cert = ca.self_signed(&ca_key)?;
    write(dir, "ca.crt", &ca_cert.pem())?;
    write(dir, "ca.key", &ca_key.serialize_pem())?;

    let tls_key = KeyPair::generate()?;
    let mut tls = CertificateParams::default();
    tls.distinguished_name = common_name("garam");
    tls.is_ca = IsCa::ExplicitNoCa;
    tls.subject_alt_names = vec![
        SanType::DnsName("machine".try_into()?),
        SanType::DnsName("policy".try_into()?),
        SanType::DnsName("localhost".try_into()?),
        SanType::IpAddress([127, 0, 0, 1].into()),
    ];
    tls.not_before = now.into();
    tls.not_after = not_after.into();
    let tls_cert = tls.signed_by(&tls_key, &Issuer::new(ca, ca_key))?;
    write(dir, "tls.crt", &tls_cert.pem())?;
    write(dir, "tls.key", &tls_key.serialize_pem())?;

    write_svids(dir, now, not_after)
}

/// The trust bundle of `example.org` as `spiffe-bundle.pem`, and the X.509-SVIDs it signs: zot's,
/// also for its compose service and the loopback address, and its client's; both have a
/// CommonName in their subject, as some issuers write one.
fn write_svids(dir: &Path, now: SystemTime, not_after: SystemTime) -> Result<(), Box<dyn Error>> {
    let key = KeyPair::generate()?;
    let mut params = CertificateParams::default();
    params.distinguished_name = common_name("example.org");
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    params.not_before = now.into();
    params.not_after = not_after.into();
    let bundle = params.self_signed(&key)?;
    write(dir, "spiffe-bundle.pem", &bundle.pem())?;
    let issuer = Issuer::new(params, key);

    let svids = [
        (
            "zot",
            common_name("zot"),
            vec![
                SanType::DnsName("registry-mtls".try_into()?),
                SanType::IpAddress([127, 0, 0, 1].into()),
            ],
        ),
        ("codehub", common_name("codehub"), Vec::new()),
    ];
    for (name, subject, mut names) in svids {
        let key = KeyPair::generate()?;
        let mut params = CertificateParams::default();
        params.distinguished_name = subject;
        params.is_ca = IsCa::ExplicitNoCa;
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![
            ExtendedKeyUsagePurpose::ServerAuth,
            ExtendedKeyUsagePurpose::ClientAuth,
        ];
        names.push(SanType::URI(
            format!("spiffe://example.org/{name}").try_into()?,
        ));
        params.subject_alt_names = names;
        params.not_before = now.into();
        params.not_after = not_after.into();
        let certificate = params.signed_by(&key, &issuer)?;
        write(dir, &format!("{name}-svid.pem"), &certificate.pem())?;
        write(dir, &format!("{name}-svid-key.pem"), &key.serialize_pem())?;
    }
    Ok(())
}

fn common_name(name: &str) -> DistinguishedName {
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, name);
    dn
}

/// Creates `name` in `dir`, readable by the owner alone, holding `contents`.
fn write(dir: &Path, name: &str, contents: &str) -> Result<(), Box<dyn Error>> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(dir.join(name))?;
    file.write_all(contents.as_bytes())?;
    Ok(())
}

/// The RFC 7638 thumbprint of the RSA key with public exponent 65537 and the big-endian `modulus`:
/// the SHA-256 of its required members in lexicographic order, as base64url.
fn thumbprint(modulus: &[u8]) -> String {
    let jwk = format!(
        r#"{{"e":"{EXPONENT}","kty":"RSA","n":"{}"}}"#,
        URL_SAFE_NO_PAD.encode(modulus)
    );
    URL_SAFE_NO_PAD.encode(Sha256::digest(jwk))
}

/// The RFC 7638 thumbprint of the P-256 key with the base64url coordinates `x` and `y`.
fn ec_thumbprint(x: &str, y: &str) -> String {
    let jwk = format!(r#"{{"crv":"P-256","kty":"EC","x":"{x}","y":"{y}"}}"#);
    URL_SAFE_NO_PAD.encode(Sha256::digest(jwk))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The key of RFC 7638 section 3.1 and the thumbprint the RFC publishes for it.
    const RFC_MODULUS: &str = "0vx7agoebGcQSuuPiLJXZptN9nndrQmbXEps2aiAFbWhM78LhWx4cbbfAAtVT86zwu1RK7aPFFxuhDR1L6tSoc_BJECPebWKRXjBZCiFV4n3oknjhMstn64tZ_2W-5JsGY4Hc5n9yBXArwl93lqt7_RN5w6Cf0h4QyQ5v-65YGjQR0_FDW2QvzqY368QQMicAtaSqzs8KJZgnYb9c7d0zgdAZHzu6qMQvRL5hajrn1n91CbOpbISD08qNLyrdkt-bFTWhAI4vMQFh6WeZu0fM4lFd2NcRwr3XPksINHaQ-G_xBniIqbw0Ls1jF44-csFCur-kEgU8awapJzKnqDKgw";
    const RFC_THUMBPRINT: &str = "NzbLsXh8uDCcd-6MNwXF4W_7noWXFZAfHkxZsRGC9Xs";

    #[test]
    fn thumbprint_matches_the_rfc_7638_example() {
        let modulus = URL_SAFE_NO_PAD.decode(RFC_MODULUS).unwrap();
        assert_eq!(thumbprint(&modulus), RFC_THUMBPRINT);
    }
}
