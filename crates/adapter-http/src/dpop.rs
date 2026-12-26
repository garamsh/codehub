//! The DPoP proof a request presents with a token bound to a key (RFC 9449 §4.3), checked at this
//! boundary as far as the request alone can judge it: its form, its signature by the key it names,
//! the method and URL it was made for and the token it goes with. Whether the token is bound to
//! that key, whether the proof is fresh and whether it was seen before is the application's
//! (ADR 0102).

use app::domain::organisation::credential::KeyProof;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
use serde::Deserialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

/// The `typ` of a DPoP proof's header (RFC 9449 §4.2).
const PROOF_TYPE: &str = "dpop+jwt";

/// The signature algorithms a proof may use: asymmetric ones only (RFC 9449 §4.2), and none of the
/// HMAC family or `none`.
const ALGORITHMS: [Algorithm; 5] = [
    Algorithm::ES256,
    Algorithm::ES384,
    Algorithm::RS256,
    Algorithm::PS256,
    Algorithm::EdDSA,
];

/// The members of a proof's claims the boundary reads (RFC 9449 §4.2).
#[derive(Deserialize)]
struct Claims {
    jti: String,
    htm: String,
    htu: String,
    iat: u64,
    ath: String,
}

/// Why a proof is refused. Every reason is the same refusal to the caller, a 401; they are told
/// apart for the tests.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ProofError {
    /// The proof is not a signed JWT of the DPoP type naming a public key it is signed by.
    Malformed,
    /// The proof was made for another method.
    Method,
    /// The proof was made for another URL, or the server knows no URL its clients reach it at.
    Url,
    /// The proof goes with another token.
    Token,
}

/// The request a proof must have been made for: its method, and the URL its client reached, the
/// URL clients reach the server at followed by the request's path.
pub(crate) struct Target<'a> {
    /// The request's method.
    pub(crate) method: &'a str,
    /// The URL clients reach the server at, with no trailing `/`; `None` where it is not
    /// configured, and then no proof can name it.
    pub(crate) public_url: Option<&'a str>,
    /// The request's path.
    pub(crate) path: &'a str,
}

/// `proof` checked against the request `target` and the `token` it goes with: what the
/// application needs to judge the rest.
pub(crate) fn check(proof: &str, target: &Target<'_>, token: &str) -> Result<KeyProof, ProofError> {
    let header = decode_header(proof).map_err(|_| ProofError::Malformed)?;
    if !header
        .typ
        .as_deref()
        .is_some_and(|typ| typ.eq_ignore_ascii_case(PROOF_TYPE))
        || !ALGORITHMS.contains(&header.alg)
    {
        return Err(ProofError::Malformed);
    }
    let jwk = header.jwk.as_ref().ok_or(ProofError::Malformed)?;
    let thumbprint = thumbprint(proof)?;
    let key = DecodingKey::from_jwk(jwk).map_err(|_| ProofError::Malformed)?;
    let mut validation = Validation::new(header.alg);
    validation.validate_exp = false;
    validation.validate_aud = false;
    validation.set_required_spec_claims::<&str>(&[]);
    let claims = decode::<Claims>(proof, &key, &validation)
        .map_err(|_| ProofError::Malformed)?
        .claims;
    if claims.htm != target.method {
        return Err(ProofError::Method);
    }
    if !names(&claims.htu, target) {
        return Err(ProofError::Url);
    }
    if claims.ath != URL_SAFE_NO_PAD.encode(Sha256::digest(token.as_bytes())) {
        return Err(ProofError::Token);
    }
    Ok(KeyProof::new(thumbprint, claims.jti, claims.iat))
}

/// Whether `htu`, with its query and fragment left out, is the URL of `target`: the scheme and the
/// host compared ignoring case, the path exactly (RFC 9449 §4.3, RFC 3986 §6.2.2.1).
fn names(htu: &str, target: &Target<'_>) -> bool {
    let Some(public_url) = target.public_url else {
        return false;
    };
    let htu = htu.split(['?', '#']).next().unwrap_or_default();
    let (htu_origin, htu_path) = split_origin(htu);
    let (origin, prefix) = split_origin(public_url);
    htu_origin.eq_ignore_ascii_case(origin)
        && htu_path
            .strip_prefix(prefix)
            .is_some_and(|path| path == target.path)
}

/// `url` as its scheme and authority, and the rest, which starts with `/` where it is not empty.
fn split_origin(url: &str) -> (&str, &str) {
    let after_scheme = url.find("://").map_or(0, |at| at + 3);
    let path_at = url
        .get(after_scheme..)
        .and_then(|rest| rest.find('/'))
        .map_or(url.len(), |at| after_scheme + at);
    url.split_at_checked(path_at).unwrap_or((url, ""))
}

/// The RFC 7638 SHA-256 thumbprint of the public key in `proof`'s header, as a token's `cnf.jkt`
/// names it (RFC 9449 §6.1): the key's required members in lexicographic order, without
/// whitespace, hashed and encoded as base64url. A header key holding a private member (`d`) is
/// refused (RFC 9449 §4.2).
fn thumbprint(proof: &str) -> Result<String, ProofError> {
    let encoded = proof.split('.').next().ok_or(ProofError::Malformed)?;
    let header: Value = URL_SAFE_NO_PAD
        .decode(encoded)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or(ProofError::Malformed)?;
    let jwk = header
        .get("jwk")
        .and_then(Value::as_object)
        .ok_or(ProofError::Malformed)?;
    if jwk.contains_key("d") {
        return Err(ProofError::Malformed);
    }
    let required: &[&str] = match jwk.get("kty").and_then(Value::as_str) {
        Some("EC") => &["crv", "kty", "x", "y"],
        Some("RSA") => &["e", "kty", "n"],
        Some("OKP") => &["crv", "kty", "x"],
        _ => return Err(ProofError::Malformed),
    };
    let mut members = Map::new();
    for name in required {
        let value = jwk
            .get(*name)
            .and_then(Value::as_str)
            .ok_or(ProofError::Malformed)?;
        members.insert((*name).to_owned(), Value::String(value.to_owned()));
    }
    // A map of strings serialises in the order of its keys, which is the lexicographic order
    // RFC 7638 §3.3 requires, and without whitespace.
    let canonical =
        serde_json::to_vec(&Value::Object(members)).map_err(|_| ProofError::Malformed)?;
    Ok(URL_SAFE_NO_PAD.encode(Sha256::digest(canonical)))
}

#[cfg(test)]
mod tests {
    use aws_lc_rs::rand::SystemRandom;
    use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
    use serde_json::json;

    use super::*;

    const URL: &str = "https://codehub.test";
    const PATH: &str = "/v1/principal";
    const TOKEN: &str = "a.bots.token";

    /// A P-256 key a client signs its proofs with.
    struct Client {
        key: EcdsaKeyPair,
    }

    impl Client {
        fn new() -> Self {
            let document = EcdsaKeyPair::generate_pkcs8(
                &ECDSA_P256_SHA256_FIXED_SIGNING,
                &SystemRandom::new(),
            )
            .unwrap();
            Self {
                key: EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, document.as_ref())
                    .unwrap(),
            }
        }

        /// The public key as a JWK.
        fn jwk(&self) -> Value {
            let point = self.key.public_key().as_ref();
            json!({
                "kty": "EC",
                "crv": "P-256",
                "x": URL_SAFE_NO_PAD.encode(&point[1..33]),
                "y": URL_SAFE_NO_PAD.encode(&point[33..65]),
            })
        }

        /// The thumbprint RFC 7638 §3.1 gives such a key, written out by hand.
        fn thumbprint(&self) -> String {
            let jwk = self.jwk();
            let canonical = format!(
                r#"{{"crv":"P-256","kty":"EC","x":"{}","y":"{}"}}"#,
                jwk["x"].as_str().unwrap(),
                jwk["y"].as_str().unwrap()
            );
            URL_SAFE_NO_PAD.encode(Sha256::digest(canonical.as_bytes()))
        }

        /// A proof with `header` and `claims`, signed.
        fn sign(&self, header: &Value, claims: &Value) -> String {
            let input = format!(
                "{}.{}",
                URL_SAFE_NO_PAD.encode(header.to_string()),
                URL_SAFE_NO_PAD.encode(claims.to_string())
            );
            let signature = self
                .key
                .sign(&SystemRandom::new(), input.as_bytes())
                .unwrap();
            format!("{input}.{}", URL_SAFE_NO_PAD.encode(signature.as_ref()))
        }

        /// A proof for `method` and `htu`, over `token`.
        fn proof(&self, method: &str, htu: &str, token: &str) -> String {
            self.sign(
                &json!({"typ": PROOF_TYPE, "alg": "ES256", "jwk": self.jwk()}),
                &json!({
                    "jti": "proof-1", "htm": method, "htu": htu, "iat": 1_800_000_000_u64,
                    "ath": URL_SAFE_NO_PAD.encode(Sha256::digest(token.as_bytes())),
                }),
            )
        }
    }

    fn target(method: &'static str) -> Target<'static> {
        Target {
            method,
            public_url: Some(URL),
            path: PATH,
        }
    }

    #[test]
    fn a_proof_for_the_request_names_its_key_its_jti_and_when_it_was_issued() {
        let client = Client::new();
        let proof = client.proof("GET", &format!("{URL}{PATH}"), TOKEN);

        let checked = check(&proof, &target("GET"), TOKEN).unwrap();

        assert_eq!(checked.thumbprint(), client.thumbprint());
        assert_eq!(checked.id(), "proof-1");
        assert_eq!(checked.issued_at(), 1_800_000_000);
    }

    #[test]
    fn refuses_a_proof_for_another_method_and_accepts_it_for_its_own() {
        let client = Client::new();
        let proof = client.proof("POST", &format!("{URL}{PATH}"), TOKEN);

        assert_eq!(
            check(&proof, &target("GET"), TOKEN),
            Err(ProofError::Method)
        );
        assert!(check(&proof, &target("POST"), TOKEN).is_ok());
    }

    #[test]
    fn refuses_a_proof_for_another_url_and_accepts_its_own_with_a_query_and_another_case() {
        let client = Client::new();
        for htu in [
            format!("{URL}/v1/orgs"),
            format!("https://other.test{PATH}"),
            format!("http://codehub.test{PATH}"),
            format!("{URL}{PATH}/"),
        ] {
            let proof = client.proof("GET", &htu, TOKEN);
            assert_eq!(
                check(&proof, &target("GET"), TOKEN),
                Err(ProofError::Url),
                "{htu}"
            );
        }
        let own = client.proof("GET", &format!("HTTPS://Codehub.Test{PATH}?a=1#b"), TOKEN);
        assert!(check(&own, &target("GET"), TOKEN).is_ok());
    }

    #[test]
    fn refuses_every_proof_where_the_server_knows_no_url_it_is_reached_at() {
        let client = Client::new();
        let proof = client.proof("GET", &format!("{URL}{PATH}"), TOKEN);
        let unconfigured = Target {
            public_url: None,
            ..target("GET")
        };

        assert_eq!(check(&proof, &unconfigured, TOKEN), Err(ProofError::Url));
        assert!(check(&proof, &target("GET"), TOKEN).is_ok());
    }

    #[test]
    fn refuses_a_proof_over_another_token_and_accepts_it_over_its_own() {
        let client = Client::new();
        let proof = client.proof("GET", &format!("{URL}{PATH}"), TOKEN);

        assert_eq!(
            check(&proof, &target("GET"), "another.token"),
            Err(ProofError::Token)
        );
        assert!(check(&proof, &target("GET"), TOKEN).is_ok());
    }

    #[test]
    fn refuses_a_proof_signed_by_another_key_than_it_names() {
        let named = Client::new();
        let signer = Client::new();
        let claims = json!({
            "jti": "proof-1", "htm": "GET", "htu": format!("{URL}{PATH}"), "iat": 1_800_000_000_u64,
            "ath": URL_SAFE_NO_PAD.encode(Sha256::digest(TOKEN.as_bytes())),
        });
        let forged = signer.sign(
            &json!({"typ": PROOF_TYPE, "alg": "ES256", "jwk": named.jwk()}),
            &claims,
        );
        let honest = named.sign(
            &json!({"typ": PROOF_TYPE, "alg": "ES256", "jwk": named.jwk()}),
            &claims,
        );

        assert_eq!(
            check(&forged, &target("GET"), TOKEN),
            Err(ProofError::Malformed)
        );
        assert!(check(&honest, &target("GET"), TOKEN).is_ok());
    }

    #[test]
    fn refuses_a_proof_of_another_type_or_with_a_private_key_in_its_header() {
        let client = Client::new();
        let claims = json!({
            "jti": "proof-1", "htm": "GET", "htu": format!("{URL}{PATH}"), "iat": 1_800_000_000_u64,
            "ath": URL_SAFE_NO_PAD.encode(Sha256::digest(TOKEN.as_bytes())),
        });
        let mut private = client.jwk();
        private["d"] = Value::String("secret".to_owned());

        for header in [
            json!({"typ": "JWT", "alg": "ES256", "jwk": client.jwk()}),
            json!({"alg": "ES256", "jwk": client.jwk()}),
            json!({"typ": PROOF_TYPE, "alg": "ES256"}),
            json!({"typ": PROOF_TYPE, "alg": "ES256", "jwk": private}),
        ] {
            let proof = client.sign(&header, &claims);
            assert_eq!(
                check(&proof, &target("GET"), TOKEN),
                Err(ProofError::Malformed),
                "{header}"
            );
        }
        let control = client.sign(
            &json!({"typ": PROOF_TYPE, "alg": "ES256", "jwk": client.jwk()}),
            &claims,
        );
        assert!(check(&control, &target("GET"), TOKEN).is_ok());
    }
}
