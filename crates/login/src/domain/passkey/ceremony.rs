//! The two WebAuthn ceremonies a relying party verifies (WebAuthn Level 3, sections 7.1 and 7.2):
//! registering a passkey, with attestation `none` or a `packed` self attestation, and asserting one
//! to sign in. Each is checked against the challenge the login module issued and its relying party.

use std::fmt;

use aws_lc_rs::digest::{SHA256, digest};

use crate::domain::passkey::authenticator_data::{
    AuthenticatorData, AuthenticatorDataError, BACKED_UP, BACKUP_ELIGIBLE, USER_PRESENT,
    USER_VERIFIED,
};
use crate::domain::passkey::cbor::{self, CborError, Value};
use crate::domain::passkey::client_data::{ClientData, ClientDataError};
use crate::domain::passkey::credential::{CredentialId, InvalidTransports, Transports};
use crate::domain::passkey::public_key::CredentialPublicKey;
use crate::domain::passkey::relying_party::RelyingParty;
use crate::domain::provider::id::Subject;
use crate::domain::provider::secret::SecretHash;

/// How many random bytes a challenge is drawn from: 256 bits.
pub const CHALLENGE_BYTES: usize = 32;

/// The challenge of one ceremony, drawn at random.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Challenge([u8; CHALLENGE_BYTES]);

impl Challenge {
    /// The challenge of `random`, which the caller draws at random.
    #[must_use]
    pub fn from_random(random: [u8; CHALLENGE_BYTES]) -> Self {
        Self(random)
    }

    /// The challenge's bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; CHALLENGE_BYTES] {
        &self.0
    }
}

/// What a ceremony was started for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Purpose {
    /// Registering a passkey for the person named, signed in by the session the ceremony is kept
    /// under.
    Register(Subject),
    /// Signing in with a passkey.
    SignIn,
}

/// A ceremony started and not yet finished. It is kept under the hash of what binds it to the
/// browser that started it: the session's token for a registration, the ceremony's own token
/// for a sign-in. It is taken once, finished or not.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PendingCeremony {
    /// The hash of the token that binds it.
    pub key: SecretHash,
    /// Its challenge.
    pub challenge: Challenge,
    /// What it was started for.
    pub purpose: Purpose,
    /// When it expires, in seconds since 1970.
    pub expires_at: i64,
}

/// What a browser returns from `navigator.credentials.create()`: the response's
/// `clientDataJSON` and `attestationObject`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RegistrationResponse {
    /// The client data's JSON, as signed.
    pub client_data_json: Vec<u8>,
    /// The attestation object's CBOR.
    pub attestation_object: Vec<u8>,
    /// What the response's `getTransports()` returned.
    pub transports: Vec<String>,
}

/// What a browser returns from `navigator.credentials.get()`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct AssertionResponse {
    /// The credential's `rawId`.
    pub credential_id: Vec<u8>,
    /// The client data's JSON, as signed.
    pub client_data_json: Vec<u8>,
    /// The authenticator data, as signed.
    pub authenticator_data: Vec<u8>,
    /// The signature.
    pub signature: Vec<u8>,
    /// The user handle, where the authenticator returned one.
    pub user_handle: Option<Vec<u8>>,
}

/// A passkey a registration ceremony verified, not yet kept.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RegisteredPasskey {
    /// Its id.
    pub id: CredentialId,
    /// Its public key.
    pub public_key: CredentialPublicKey,
    /// Its signature counter at registration.
    pub sign_count: u32,
    /// Whether it may be backed up (flag BE).
    pub backup_eligible: bool,
    /// Whether it is backed up (flag BS).
    pub backed_up: bool,
    /// The AAGUID its authenticator reports.
    pub aaguid: [u8; 16],
    /// The transports the browser reported.
    pub transports: Transports,
}

/// What an assertion a ceremony verified leaves to keep for its passkey.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct VerifiedAssertion {
    /// The signature counter.
    pub sign_count: u32,
    /// Whether the passkey is backed up now (flag BS).
    pub backed_up: bool,
}

/// What a passkey's record holds that an assertion is checked against.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Asserted<'a> {
    /// Its public key.
    pub public_key: &'a CredentialPublicKey,
    /// The user handle it was registered with.
    pub user_handle: &'a [u8],
    /// The signature counter of its last accepted use.
    pub sign_count: u32,
    /// Whether it was registered as one that may be backed up.
    pub backup_eligible: bool,
}

/// Why a ceremony's response is refused. Each variant names the one check it failed.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Refusal {
    /// The client data is refused.
    ClientData(ClientDataError),
    /// The client data's `type` is not the ceremony's.
    Type,
    /// The client data's challenge is not the ceremony's.
    Challenge,
    /// The client data's origin is not the relying party's.
    Origin,
    /// The page that ran the ceremony was in a frame of another origin, or names a `topOrigin`.
    CrossOrigin,
    /// The attestation object is not the CBOR map WebAuthn defines.
    AttestationObject(CborError),
    /// The attestation is neither `none` with an empty statement nor a `packed` self attestation
    /// that the passkey's own key signed.
    Attestation,
    /// The authenticator data is refused.
    AuthenticatorData(AuthenticatorDataError),
    /// The authenticator data's RP ID hash is not the relying party's.
    RpId,
    /// Flag UP is not set.
    UserNotPresent,
    /// Flag UV is not set.
    UserNotVerified,
    /// Flag BS is set without flag BE.
    BackupState,
    /// Flag BE differs from the passkey's at registration.
    BackupEligibility,
    /// A registration carries no attested credential data.
    NoCredential,
    /// The user handle is absent or is not the passkey's person's.
    UserHandle,
    /// The signature does not verify under the passkey's public key.
    Signature,
    /// The signature counter did not increase, and the two counters are not both 0.
    SignCount,
    /// The browser reported more transports, or a longer one, than a passkey keeps.
    Transports(InvalidTransports),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ClientData(error) => write!(f, "{error}"),
            Self::Type => f.write_str("the client data is of another ceremony"),
            Self::Challenge => f.write_str("the challenge is not the ceremony's"),
            Self::Origin => f.write_str("the origin is not the relying party's"),
            Self::CrossOrigin => f.write_str("the ceremony ran in a frame of another origin"),
            Self::AttestationObject(error) => write!(f, "the attestation object: {error}"),
            Self::Attestation => {
                f.write_str("only attestation `none` or a `packed` self attestation is taken")
            }
            Self::AuthenticatorData(error) => write!(f, "{error}"),
            Self::RpId => f.write_str("the RP ID is not the relying party's"),
            Self::UserNotPresent => f.write_str("the user was not present"),
            Self::UserNotVerified => f.write_str("the user was not verified"),
            Self::BackupState => f.write_str("a passkey that may not be backed up is backed up"),
            Self::BackupEligibility => f.write_str("the passkey's backup eligibility changed"),
            Self::NoCredential => f.write_str("the registration carries no credential"),
            Self::UserHandle => f.write_str("the user handle is not the passkey's person's"),
            Self::Signature => f.write_str("the signature does not verify"),
            Self::SignCount => f.write_str("the signature counter did not increase"),
            Self::Transports(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for Refusal {}

/// The client data of `json`, checked to be of `kind`, for `challenge` and from the relying
/// party's origin, written exactly so, in no frame of another origin (issue #470, lead decision
/// of 2026-12-26).
fn checked_client_data(
    json: &[u8],
    kind: &str,
    challenge: &Challenge,
    party: &RelyingParty,
) -> Result<(), Refusal> {
    let client_data = ClientData::try_from(json).map_err(Refusal::ClientData)?;
    if client_data.kind != kind {
        return Err(Refusal::Type);
    }
    if client_data.challenge.as_deref() != Some(challenge.as_bytes().as_slice()) {
        return Err(Refusal::Challenge);
    }
    if client_data.origin != party.origin() {
        return Err(Refusal::Origin);
    }
    if client_data.cross_origin || client_data.top_origin.is_some() {
        return Err(Refusal::CrossOrigin);
    }
    Ok(())
}

/// The authenticator data of `data`, checked to be for the relying party, with the user present
/// and verified and flag BS set only beside flag BE.
fn checked_authenticator_data(
    data: &[u8],
    party: &RelyingParty,
) -> Result<AuthenticatorData, Refusal> {
    let data = AuthenticatorData::try_from(data).map_err(Refusal::AuthenticatorData)?;
    if data.rp_id_hash != party.id_hash() {
        return Err(Refusal::RpId);
    }
    if !data.has(USER_PRESENT) {
        return Err(Refusal::UserNotPresent);
    }
    if !data.has(USER_VERIFIED) {
        return Err(Refusal::UserNotVerified);
    }
    if data.has(BACKED_UP) && !data.has(BACKUP_ELIGIBLE) {
        return Err(Refusal::BackupState);
    }
    Ok(data)
}

/// What an attestation object's statement leaves to check once its authenticator data is read.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Attestation<'a> {
    /// Format `none`: nothing.
    None,
    /// Format `packed` with no certificate: that the passkey's own key, of COSE algorithm
    /// `algorithm`, made `signature`.
    Itself {
        algorithm: i128,
        signature: &'a [u8],
    },
}

/// The attestation of `format` and the entries of its statement, where it is one taken: `none`
/// with an empty statement (WebAuthn Level 3, section 8.7), or `packed` with `alg` and `sig` alone,
/// which is self attestation (section 8.2). A browser hands the latter on though `none` was asked
/// for (section 5.1.3).
fn attestation<'a>(
    format: &str,
    statement: &Value<'a>,
    entries: usize,
) -> Result<Attestation<'a>, Refusal> {
    match (format, entries) {
        ("none", 0) => Ok(Attestation::None),
        ("packed", 2) => match (
            statement.get(&Value::Text("alg")),
            statement.get(&Value::Text("sig")),
        ) {
            (Some(Value::Integer(algorithm)), Some(Value::Bytes(signature))) => {
                Ok(Attestation::Itself {
                    algorithm: *algorithm,
                    signature,
                })
            }
            _ => Err(Refusal::Attestation),
        },
        _ => Err(Refusal::Attestation),
    }
}

/// The authenticator data of the attestation object `object`, and its attestation (WebAuthn
/// Level 3, section 6.5.4).
fn attestation_object(object: &[u8]) -> Result<(&[u8], Attestation<'_>), Refusal> {
    let object = cbor::read(object).map_err(Refusal::AttestationObject)?;
    let Value::Map(entries) = &object else {
        return Err(Refusal::AttestationObject(CborError::Unsupported));
    };
    if entries.len() != 3 {
        return Err(Refusal::AttestationObject(CborError::Unsupported));
    }
    let format = object.get(&Value::Text("fmt"));
    let statement = object.get(&Value::Text("attStmt"));
    let Some(Value::Bytes(data)) = object.get(&Value::Text("authData")) else {
        return Err(Refusal::AttestationObject(CborError::Unsupported));
    };
    match (format, statement) {
        (Some(Value::Text(format)), Some(statement @ Value::Map(entries))) => {
            Ok((data, attestation(format, statement, entries.len())?))
        }
        _ => Err(Refusal::AttestationObject(CborError::Unsupported)),
    }
}

/// What an authenticator signs over in either ceremony: its data, then the SHA-256 of the client
/// data's JSON.
fn signed_message(authenticator_data: &[u8], client_data_json: &[u8]) -> Vec<u8> {
    [
        authenticator_data,
        digest(&SHA256, client_data_json).as_ref(),
    ]
    .concat()
}

/// Verifies a registration ceremony's `response` for `challenge` and `party` (WebAuthn Level 3,
/// section 7.1): the passkey it registers.
///
/// # Errors
///
/// The [`Refusal`] of the first check it fails.
pub fn verify_registration(
    party: &RelyingParty,
    challenge: &Challenge,
    response: &RegistrationResponse,
) -> Result<RegisteredPasskey, Refusal> {
    checked_client_data(
        &response.client_data_json,
        "webauthn.create",
        challenge,
        party,
    )?;
    let (signed_data, attestation) = attestation_object(&response.attestation_object)?;
    let data = checked_authenticator_data(signed_data, party)?;
    let transports =
        Transports::try_from(response.transports.clone()).map_err(Refusal::Transports)?;
    let backup_eligible = data.has(BACKUP_ELIGIBLE);
    let backed_up = data.has(BACKED_UP);
    let attested = data.attested.ok_or(Refusal::NoCredential)?;
    if let Attestation::Itself {
        algorithm,
        signature,
    } = attestation
    {
        let signed = signed_message(signed_data, &response.client_data_json);
        if algorithm != i128::from(attested.public_key.algorithm())
            || !attested.public_key.verifies(&signed, signature)
        {
            return Err(Refusal::Attestation);
        }
    }
    Ok(RegisteredPasskey {
        id: CredentialId::try_from(attested.id)
            .map_err(|_| Refusal::AuthenticatorData(AuthenticatorDataError::CredentialIdLength))?,
        public_key: attested.public_key,
        sign_count: data.sign_count,
        backup_eligible,
        backed_up,
        aaguid: attested.aaguid,
        transports,
    })
}

/// Verifies an assertion ceremony's `response` for `challenge` and `party` by the passkey
/// `asserted` (WebAuthn Level 3, section 7.2): the signature counter and backup state to keep for
/// it.
///
/// # Errors
///
/// The [`Refusal`] of the first check it fails.
pub fn verify_assertion(
    party: &RelyingParty,
    challenge: &Challenge,
    asserted: Asserted<'_>,
    response: &AssertionResponse,
) -> Result<VerifiedAssertion, Refusal> {
    if response.user_handle.as_deref() != Some(asserted.user_handle) {
        return Err(Refusal::UserHandle);
    }
    checked_client_data(&response.client_data_json, "webauthn.get", challenge, party)?;
    let data = checked_authenticator_data(&response.authenticator_data, party)?;
    if data.has(BACKUP_ELIGIBLE) != asserted.backup_eligible {
        return Err(Refusal::BackupEligibility);
    }
    let signed = signed_message(&response.authenticator_data, &response.client_data_json);
    if !asserted.public_key.verifies(&signed, &response.signature) {
        return Err(Refusal::Signature);
    }
    let both_zero = asserted.sign_count == 0 && data.sign_count == 0;
    if !both_zero && data.sign_count <= asserted.sign_count {
        return Err(Refusal::SignCount);
    }
    Ok(VerifiedAssertion {
        sign_count: data.sign_count,
        backed_up: data.has(BACKED_UP),
    })
}

#[cfg(test)]
mod tests {
    //! The published vectors are recordings of real authenticators kept as test data by
    //! webauthn-rs-core 0.6.3 (crates.io), `src/core.rs`, each named here by its test there, and
    //! those of `level_3` the examples of the WebAuthn specification itself.

    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;

    use super::*;
    use crate::domain::passkey::public_key::{EDDSA, ES256, RS256};

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
            .collect()
    }

    fn challenge(bytes: &[u8]) -> Challenge {
        Challenge::from_random(bytes.try_into().unwrap())
    }

    /// `test_win_hello_attest_none`: Windows Hello, RS256, attestation `none`, UV.
    mod windows_hello {
        pub const RP_ID: &str = "etools-dev.example.com";
        pub const ORIGIN: &str = "https://etools-dev.example.com:8080";
        pub const CREDENTIAL_ID: &str =
            "2b09440ce04205cf4fd585373568a160b09e63e23d2863213daa7dbf01db5682";
        pub const REGISTRATION_CHALLENGE: &str =
            "150932d05aa7995e4a62a154f7a13d680a52211b635e229c54551ff009bc8834";
        pub const ATTESTATION_OBJECT: &str = concat!(
            "a363666d74646e6f6e656761747453746d74a06861757468446174615901676c2981e8e7b2ac92c66600ffa0",
            "fadde38928c48ed0dd73f62fc6452da56b2a1b45000000000000000000000000000000000000000000202b09",
            "440ce04205cf4fd585373568a160b09e63e23d2863213daa7dbf01db5682a401030339010020590100a6a383",
            "e9614088cf6f275050e6132e3b0cf79771a79d8cc6e3a89fd3e87074d136941a9c3858381b7466ed58635141",
            "4f85f2c0191c2d748381fdb95b238123c12c405657892c134aef48b2f30bc387c2d86d3e54ac10b6528caa01",
            "ff5b50496401753d94b35fc7a9e4f4ae4536b90f6b05006e9b1cf37220b0dc5dc4ac9e16039a129414845ea6",
            "2d181b08ff6c1fe6c47a7df0d7db7650e0925c50db5bd3582d1c858753f4d41d798468bd03622ab40af9e83b",
            "accc6d40ce8b4cf7e62824474f0b8b54d3997d6c6c37c3cd055af8482a5e2888c15903666d1e41754c679604",
            "2c9b68cf7e5c10a1afdf77f6a97f480d53810ca4662a8dad668c34392b730cee592143010001",
        );
        pub const REGISTRATION_CLIENT_DATA: &str = concat!(
            "7b2274797065223a22776562617574686e2e637265617465222c226368616c6c656e6765223a2246516b7930",
            "46716e6d56354b5971465539364539614170534952746a58694b635646556638416d38694451222c226f7269",
            "67696e223a2268747470733a2f2f65746f6f6c732d6465762e6578616d706c652e636f6d3a38303830222c22",
            "63726f73734f726967696e223a66616c73657d",
        );
        pub const ASSERTION_CHALLENGE: &str =
            "bd747e6b4a1dd2b563b2add6a6d47cdb1da9093a1a1b78f657ada9d2f19996bd";
        pub const AUTHENTICATOR_DATA: &str =
            "6c2981e8e7b2ac92c66600ffa0fadde38928c48ed0dd73f62fc6452da56b2a1b0500000001";
        pub const ASSERTION_CLIENT_DATA: &str = concat!(
            "7b2274797065223a22776562617574686e2e676574222c226368616c6c656e6765223a227658522d61306f64",
            "3072566a73713357707452383278327043546f6147336a32563632703076475a6c7230222c226f726967696e",
            "223a2268747470733a2f2f65746f6f6c732d6465762e6578616d706c652e636f6d3a38303830222c2263726f",
            "73734f726967696e223a66616c73657d",
        );
        pub const SIGNATURE: &str = concat!(
            "4dfd9853b8c605104433b205e41494a8b603c93ba2b560dd4388e63dfc0026f48f62640ee2dfea3a4809e6be",
            "00bdb065acb09219dd754f0db063d0d3870f3cf56ae8c3d7254688c619ba9ce24dd855648b4949add2f47454",
            "6cb48a730fbb8cc66eda4eee6383d2e5f2b885dbb1eb60bb8f52f35878d6b67658c69de953cea5bb6f53d344",
            "9389b01cad244257e1fcc365b52c77c630d2babcbe144e0e314390834c55465f828984a821c471533b262e01",
            "a76bc8a8f2066a8dcb7bcb3245ad06b77576e5bc2778bc303675df0f997a0418da38fbada671f0e7af151ce4",
            "f80a0149de343948332c83ce04f342643d71eddd73b625bb1dfa67b26845992fd44cc8f2",
        );
        /// The user handle `mchan`.
        pub const USER_HANDLE: &str = "6d6368616e";
    }

    /// `test_edge_touchid_rk_verified`: Touch ID in Edge, ES256, attestation `packed`, UV.
    mod touch_id {
        pub const RP_ID: &str = "localhost";
        pub const ORIGIN: &str = "http://localhost:8080";
        pub const CHALLENGE: &str =
            "6c213ea7a2ea243fb0e7a13a29e9759dd2f47b1cc26422442001b7f064e1b630";
        pub const ATTESTATION_OBJECT: &str = concat!(
            "a363666d74667061636b65646761747453746d74a263616c67266373696758483046022100ea4280950a4e5a",
            "06b73aa37270922fccb01b56da4d877958285e7307ddf80d25022100bb3f4a11728133ef9180d87527bf8206",
            "ef4f0f503a34121839ae7dc6f82e8ab168617574684461746158a949960de5880e8c687434170f6476605b8f",
            "e4aeb9a28632c7995cf3ba831d976345624cdb1fadce000235bcc60a648b0b25f1f055030025016b53f8d498",
            "1cd9998cfd91f4901b066c1fdec58cc6cfcbe3f3b65e822f23c1d8fab18f8ca50102032620012158208fff33",
            "ee1c2682f51830a47531668e67192efd89e410dc8311e534a54be0daed22582073982b7828ab876e70fd1c8e",
            "9a0909955efe93eb2604d71ad933f59794c08da9",
        );
        pub const CLIENT_DATA: &str = concat!(
            "7b2274797065223a22776562617574686e2e637265617465222c226368616c6c656e6765223a226243452d70",
            "364c714a442d77353645364b656c316e644c3065787a435a434a454941473338475468746a41222c226f7269",
            "67696e223a22687474703a2f2f6c6f63616c686f73743a38303830222c2263726f73734f726967696e223a66",
            "616c73657d",
        );
    }

    /// `test_google_pixel_3a_none_attestation`: a Pixel 3a, ES256, attestation `none`, UV, its
    /// origin written with escaped slashes beside a member the specification does not name.
    mod pixel {
        pub const RP_ID: &str = "webauthn.firstyear.id.au";
        pub const ORIGIN: &str = "https://webauthn.firstyear.id.au";
        pub const CHALLENGE: &str = "55Wztjbgks9UkS5jYthawNFik0HSiYuCSB5pzNbT6k0";
        pub const ATTESTATION_OBJECT: &str = concat!(
            "o2NmbXRkbm9uZWdhdHRTdG10oGhhdXRoRGF0YVjFarm78N-aFvkduzO7sTL6-dF8eCxIJsbscOzuWNl-9SpF",
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAQQH8xIt1Dlb3mI8FMCBTt0LjfVdH6JhArwGKw__EuRQLFCarRm8KYAfW",
            "xH6YVTlEcxUKBLM5LlCyI-XzL505LenLpQECAyYgASFYII2OFisY2sjerzLYjLYvHsQh8V7cnpRcSL4A77wK",
            "qcRTIlggm7s0CUKEmkBBFp7Nng-9_pZ5Dm9y39uy6QJmDLgmgho",
        );
        pub const CLIENT_DATA: &str = concat!(
            "eyJ0eXBlIjoid2ViYXV0aG4uY3JlYXRlIiwiY2hhbGxlbmdlIjoiNTVXenRqYmdrczlVa1M1all0aGF3TkZp",
            "azBIU2lZdUNTQjVwek5iVDZrMCIsIm9yaWdpbiI6Imh0dHBzOlwvXC93ZWJhdXRobi5maXJzdHllYXIuaWQu",
            "YXUiLCJhbmRyb2lkUGFja2FnZU5hbWUiOiJjb20uYW5kcm9pZC5jaHJvbWUifQ",
        );
    }

    /// `test_yk5bio_fallback_alg_attest_none`: a YubiKey 5 Bio, EdDSA, attestation `none`, UV.
    mod yubikey_bio {
        pub const RP_ID: &str = "localhost";
        pub const ORIGIN: &str = "http://localhost:8080";
        pub const CHALLENGE: &str = "NE6dm0mgUe47-X0Yf5nRdhYokY3A8XAzs10KBLGlVY0";
        pub const ATTESTATION_OBJECT: &str = concat!(
            "o2NmbXRkbm9uZWdhdHRTdG10oGhhdXRoRGF0YVjhSZYN5YgOjGh0NBcPZHZgW4_krrmihjLHmVzzuoMdl2NF",
            "AAAAAQAAAAAAAAAAAAAAAAAAAAAAgJPPjd7G4EHv83ufLOW_eeYi0a6nIs5prPmDqhUE0GwW2yS0rbfQmkd7",
            "1GFxGo8uDttnwIHcmNWjr3Oh1vaNYpKoklnntgsV1yXtgxONG8iOPpuKHrB35s-Lq3zMZCKwHf-IvKYFhzS1",
            "ZU0jLQM4Qlx9emMOLlLHbJ7b9R6WIrvepAEBAycgBiFYICgd3qEI_iQqhYAi0y47WqeU2Bf2kVY4Mq02t1zg",
            "TzkV",
        );
        pub const CLIENT_DATA: &str = concat!(
            "eyJ0eXBlIjoid2ViYXV0aG4uY3JlYXRlIiwiY2hhbGxlbmdlIjoiTkU2ZG0wbWdVZTQ3LVgwWWY1blJkaFlv",
            "a1kzQThYQXpzMTBLQkxHbFZZMCIsIm9yaWdpbiI6Imh0dHA6Ly9sb2NhbGhvc3Q6ODA4MCIsImNyb3NzT3Jp",
            "Z2luIjpmYWxzZX0",
        );
    }

    /// The published vectors of WebAuthn Level 3, section 16 (W3C Recommendation of 25 August 2026,
    /// <https://www.w3.org/TR/2026/REC-webauthn-3-20260825/#sctn-test-vectors>), of the algorithms
    /// taken. Each names its own subsection.
    mod level_3 {
        pub const RP_ID: &str = "example.org";
        pub const ORIGIN: &str = "https://example.org";

        /// One credential's registration and authentication, in hex.
        pub struct Vector {
            pub section: &'static str,
            pub registration_challenge: &'static str,
            pub registration_client_data: &'static str,
            pub attestation_object: &'static str,
            pub assertion_challenge: &'static str,
            pub authenticator_data: &'static str,
            pub assertion_client_data: &'static str,
            pub signature: &'static str,
        }

        /// ES256, attestation `none`, no UV.
        pub const ES256_NONE: Vector = Vector {
            section: "16.2",
            registration_challenge: "00c30fb78531c464d2b6771dab8d7b603c01162f2fa486bea70f283ae556e130",
            registration_client_data: concat!(
                "7b2274797065223a22776562617574686e2e637265617465222c226368616c6c656e6765223a22414d4d",
                "507434557878475453746e63647134313759447742466938767049612d7077386f4f755657345441222c",
                "226f726967696e223a2268747470733a2f2f6578616d706c652e6f7267222c2263726f73734f72696769",
                "6e223a66616c73652c22657874726144617461223a22636c69656e74446174614a534f4e206d61792062",
                "6520657874656e6465642077697468206164646974696f6e616c206669656c647320696e207468652066",
                "75747572652c207375636820617320746869733a20426b5165446a646354427258426941774a544c4535",
                "51227d",
            ),
            attestation_object: concat!(
                "a363666d74646e6f6e656761747453746d74a068617574684461746158a4bfabc37432958b063360d3ad",
                "6461c9c4735ae7f8edd46592a5e0f01452b2e4b559000000008446ccb9ab1db374750b2367ff6f3a1f00",
                "20f91f391db4c9b2fde0ea70189cba3fb63f579ba6122b33ad94ff3ec330084be4a50102032620012158",
                "20afefa16f97ca9b2d23eb86ccb64098d20db90856062eb249c33a9b672f26df61225820930a56b87a2f",
                "ca66334b03458abf879717c12cc68ed73290af2e2664796b9220",
            ),
            assertion_challenge: "39c0e7521417ba54d43e8dc95174f423dee9bf3cd804ff6d65c857c9abf4d408",
            authenticator_data: "bfabc37432958b063360d3ad6461c9c4735ae7f8edd46592a5e0f01452b2e4b51900000000",
            assertion_client_data: concat!(
                "7b2274797065223a22776562617574686e2e676574222c226368616c6c656e6765223a224f63446e5568",
                "5158756c5455506f334a5558543049393770767a7a59425039745a63685879617630314167222c226f72",
                "6967696e223a2268747470733a2f2f6578616d706c652e6f7267222c2263726f73734f726967696e223a",
                "66616c73657d",
            ),
            signature: concat!(
                "3046022100f50a4e2e4409249c4a853ba361282f09841df4dd4547a13a87780218deffcd380221008480",
                "ac0f0b93538174f575bf11a1dd5d78c6e486013f937295ea13653e331e87",
            ),
        };

        /// ES256, self attestation, UV at the registration alone.
        pub const ES256_SELF: Vector = Vector {
            section: "16.3",
            registration_challenge: "7869c2b772d4b58eba9378cf8f29e26cf935aa77df0da89fa99c0bdc0a76f7e5",
            registration_client_data: concat!(
                "7b2274797065223a22776562617574686e2e637265617465222c226368616c6c656e6765223a2265476e",
                "4374334c55745936366b336a506a796e6962506b31716e666644616966715a774c33417032392d55222c",
                "226f726967696e223a2268747470733a2f2f6578616d706c652e6f7267222c2263726f73734f72696769",
                "6e223a66616c73652c22657874726144617461223a22636c69656e74446174614a534f4e206d61792062",
                "6520657874656e6465642077697468206164646974696f6e616c206669656c647320696e207468652066",
                "75747572652c207375636820617320746869733a205539685458764b453255526b4d6e625f3078594856",
                "67227d",
            ),
            attestation_object: concat!(
                "a363666d74667061636b65646761747453746d74a263616c672663736967584630440220067a20754ab9",
                "25005dbf378097c92120031581c73228d1fb4f5b881bcd7da98302207fc7b147558c7c0eba3af18bd9d1",
                "21fa3d3a26d17fe3f220272178f473b6006d68617574684461746158a4bfabc37432958b063360d3ad64",
                "61c9c4735ae7f8edd46592a5e0f01452b2e4b55d00000000df850e09db6afbdfab51697791506cfc0020",
                "455ef34e2043a87db3d4afeb39bbcb6cc32df9347c789a865ecdca129cbef58ca5010203262001215820",
                "eb151c8176b225cc651559fecf07af450fd85802046656b34c18f6cf193843c5225820927b8aa427a2be",
                "1b8834d233a2d34f61f13bfd44119c325d5896e183fee484f2",
            ),
            assertion_challenge: "4478a10b1352348dd160c1353b0d469b5db19eb91c27f7dfa6fed39fe26af20b",
            authenticator_data: "bfabc37432958b063360d3ad6461c9c4735ae7f8edd46592a5e0f01452b2e4b50900000000",
            assertion_client_data: concat!(
                "7b2274797065223a22776562617574686e2e676574222c226368616c6c656e6765223a22524869684378",
                "4e534e493352594d45314f7731476d3132786e726b634a5f6666707637546e2d4a71386773222c226f72",
                "6967696e223a2268747470733a2f2f6578616d706c652e6f7267222c2263726f73734f726967696e223a",
                "66616c73652c22657874726144617461223a22636c69656e74446174614a534f4e206d61792062652065",
                "7874656e6465642077697468206164646974696f6e616c206669656c647320696e207468652066757475",
                "72652c207375636820617320746869733a206754623533727a36456853576f6d58477a696d433151227d",
            ),
            signature: concat!(
                "304402203310b9431903c401f1be2bdc8d23a4007682dbbddcf846994947b7f465daf84002204e94dd00",
                "047b316061b3b99772b7efd95994a83ef584b3b6b825ea3550251b66",
            ),
        };

        /// ES256, attestation `none`, a credential id of 1023 bytes, UV at the authentication alone.
        pub const ES256_LONG_ID: Vector = Vector {
            section: "16.6",
            registration_challenge: "1113c7265ccf5e65124282fa1d7819a7a14cb8539aa4cdbec7487e5f35d8ec6c",
            registration_client_data: concat!(
                "7b2274797065223a22776562617574686e2e637265617465222c226368616c6c656e6765223a22455250",
                "484a6c7a50586d5553516f4c364858675a7036464d75464f61704d322d7830682d587a5859374777222c",
                "226f726967696e223a2268747470733a2f2f6578616d706c652e6f7267222c2263726f73734f72696769",
                "6e223a66616c73657d",
            ),
            attestation_object: concat!(
                "a363666d74646e6f6e656761747453746d74a0686175746844617461590483bfabc37432958b063360d3",
                "ad6461c9c4735ae7f8edd46592a5e0f01452b2e4b549000000008f3360c2cd1b0ac14ffe0795c5d2638e",
                "03ff3a761a4e1674ad6c4305869435c0eee9c286172c229bb91b48b4ada140c0863417031305cce5b4a2",
                "7a88d7fe728a5f5a627de771b4b40e77f187980c124f9fe832d7136010436a056cce716680587d23187c",
                "f1fc2c62ae86fc3e508ee9617ffc74fbc10488ec16ec5e9096328669a898709b655e549738c666c1ae62",
                "81dc3b5f733c251d3eefb76ee70a3805ca91bcc18e49c8dc7f63ebcb486ba8c3d6ab52b88ff72c6a5bb4",
                "7c32f3ee8683a3ddc8abf60870448ec8a21b5bdcb183c7dead870255575a6df96eb1b6a2a1019780cba9",
                "e4887b17ff1164bbbcc10eb0d86ed75984cd3fa3419103024507dfd9ce8f92c56af7914cb0bb50b87ba8",
                "2a312bb7dcd93028dbdcd6adb266979667158335171e3682d37755701edbf9d872846a291d49e57ef09d",
                "a1ec637f5052ed2aa7407f7e61827468e94b461844f4c67be5fa9c6055a566f8fdfc29d4bf78a9ff275f",
                "552cc68ba543fa3962eea36fd1ea8453764577d021d0a181efc1f6100ab2e4110039e21ee16970bda743",
                "2b6134492155afc126295b3a2eccd12c66a68e340969e995e3e8c9c476e395cfc21203414110779474f1",
                "c9797406637dbe414f132519d3bf0ce4f01734ef0e1a12c3ad604ff15d766b1624db6a5a7ccbff7bc35c",
                "9908df94aba277e0af48f04ff3d16381c47e5a37ed3988a67a3b1ecaa926336b33391fff04128f869991",
                "c9fabd905b6fe3ceef5f8b630ec1c5d2636d5b1961ad5ca5004170f6f5e482792aad989b0287fe91e5c4",
                "79403397152f1fa56aa79b156eb47e6c8ea3eb175c34cfb38ad8e772874639b1023d4d01395c94e55831",
                "671cc022aa6fa1e02a02c2e4abc776f6960e51f83b71a8c0f207b6a347573977812c9aa5480b0011aa73",
                "9bd4b76c18c000cc4757cceccb920f007c40c00e37e5ab21476cd9f6054a8fffb55a108f5c706e2cea20",
                "49d81fd321ff47d2a5761b0800955ab1d4f4889f55a84e2601c684f17a4ade7453ea49591d0b59c8d9a7",
                "65052f62219cf6ef4a5dd9539f0617d6ebbebce7c000455475d18449e25c49ef9a1e3efe18c09082ebe2",
                "058d7c347defaa92f0664553b805c7d76bbfce5f330aca220ac90a789380fc479ea0d8793205813cca59",
                "0a912f699ad52f991a1bc0a503c3ec4b2a696719e3c26591a87127f7305cc7e72f4c8e39355ebb06a5b1",
                "042990f38710ee7aa612ee4374bb82e878585a70a96c2a6b47f101a4ff154be4fd76a3167577a5cc54d9",
                "167c154c69ac35485e44cc898b719e1be3cc9c0fb5624b8f8a0dae10947a41bf848b6c1bb33d1006ec07",
                "7d7e286e3f2a7b4843716390119449fe2721e81a5ed2333d331c7120765da58fadae73c19d9a8c4509cf",
                "8ac1e9d98b799a5274509069739b5823f3fb496663820033426988eefca53e580e0f9e0dfe0992fc2e53",
                "a97e053639f98577058f995bdbd41cefdba50102032620012158203b8176b7504489cc593046d7988abb",
                "7905a742de6ac2cdc748a873c663e90cb12258201436d5edc9a75f23999eef9d5950a5c2455514ee1014",
                "084720f841a06b828a11",
            ),
            assertion_challenge: "ef1deba56dce48f674a447ccf63b9599258ce87648e5c396f2ef0ca1da460e3b",
            authenticator_data: "bfabc37432958b063360d3ad6461c9c4735ae7f8edd46592a5e0f01452b2e4b50d00000000",
            assertion_client_data: concat!(
                "7b2274797065223a22776562617574686e2e676574222c226368616c6c656e6765223a22377833727057",
                "334f53505a307045664d396a75566d53574d36485a4935634f573875384d6f647047446a73222c226f72",
                "6967696e223a2268747470733a2f2f6578616d706c652e6f7267222c2263726f73734f726967696e223a",
                "66616c73657d",
            ),
            signature: concat!(
                "304502203ecef83fb12a0cae7841055f9f87103a99fd14b424194bbf06c4623d3ee6e3fd022100d2ace3",
                "46db262b1374a6b70faa51f518a42ddca13a4125ce6f5052a75bac9fb6",
            ),
        };

        /// ES256, attestation `packed` with a certificate, UV at both.
        pub const ES256_PACKED: Vector = Vector {
            section: "16.7",
            registration_challenge: "c1184a5fddf8045e13dc47f54b61f5a656b666b59018f16d870e9256e9952012",
            registration_client_data: concat!(
                "7b2274797065223a22776562617574686e2e637265617465222c226368616c6c656e6765223a22775268",
                "4b58393334424634543345663153324831706c61325a725751475046746877365356756d56494249222c",
                "226f726967696e223a2268747470733a2f2f6578616d706c652e6f7267222c2263726f73734f72696769",
                "6e223a66616c73652c22657874726144617461223a22636c69656e74446174614a534f4e206d61792062",
                "6520657874656e6465642077697468206164646974696f6e616c206669656c647320696e207468652066",
                "75747572652c207375636820617320746869733a20396138624e596a4b436757724258552d66436c3161",
                "67227d",
            ),
            attestation_object: concat!(
                "a363666d74667061636b65646761747453746d74a363616c6726637369675847304502203f19ec4b229f",
                "46ab8c45eff29b904ff10c0390dc40bf1216f04a78f4ceba3425022100fe7041a32759aff05a0f9f26c7",
                "0a999c7a284451ba89234a1d3483c25e21925b637835638159022530820221308201c8a0030201020211",
                "0088c220f83c8ef1feafe94deae45faad0300a06082a8648ce3d0403023062311e301c06035504030c15",
                "576562417574686e207465737420766563746f7273310c300a060355040a0c0357334331253023060355",
                "040b0c1c41757468656e74696361746f72204174746573746174696f6e204341310b3009060355040613",
                "0241413020170d3234303130313030303030305a180f33303234303130313030303030305a305f311e30",
                "1c06035504030c15576562417574686e207465737420766563746f7273310c300a060355040a0c035733",
                "4331223020060355040b0c1941757468656e74696361746f72204174746573746174696f6e310b300906",
                "03550406130241413059301306072a8648ce3d020106082a8648ce3d03010703420004a91ba4389409dd",
                "38a428141940ca8feb1ac0d7b4350558104a3777a49322f3798440f378b3398ab2d3bb7bf91322c92eb2",
                "3556f59ad0a836fec4c7663b0e4dc3a360305e300c0603551d130101ff04023000300e0603551d0f0101",
                "ff040403020780301d0603551d0e04160414a589ba72d060842ab11f74fb246bdedab16f9b9b301f0603",
                "551d2304183016801445aff715b0dd786741fee996ebc16547a3931b1e300a06082a8648ce3d04030203",
                "4700304402201726b9d85ecd8a5ed51163722ca3a20886fd9b242a0aa0453d442116075defd502207ef4",
                "71e530ac87961a88a7f0d0c17b091ffc6b9238d30f79f635b417be5910e768617574684461746158a4bf",
                "abc37432958b063360d3ad6461c9c4735ae7f8edd46592a5e0f01452b2e4b54d00000000876ca4f52071",
                "c3e9b25509ef2cdf7ed60020c9a6f5b3462d02873fea0c56862234f99f081728084e511bb7760201a890",
                "54a5a50102032620012158201cf27f25da591208a4239c2e324f104f585525479a29edeedd830f48e77a",
                "eae522582059e4b7da6c0106e206ce390c93ab98a15a5ec3887e57f0cc2bece803b920c423",
            ),
            assertion_challenge: "b1106fa46a57bef1781511c0557dc898a03413d5f0f17d244630c194c7e1adb5",
            authenticator_data: "bfabc37432958b063360d3ad6461c9c4735ae7f8edd46592a5e0f01452b2e4b50d00000000",
            assertion_client_data: concat!(
                "7b2274797065223a22776562617574686e2e676574222c226368616c6c656e6765223a22735242767047",
                "70587676463446524841565833496d4b4130453958773858306b526a44426c4d6668726255222c226f72",
                "6967696e223a2268747470733a2f2f6578616d706c652e6f7267222c2263726f73734f726967696e223a",
                "66616c73652c22657874726144617461223a22636c69656e74446174614a534f4e206d61792062652065",
                "7874656e6465642077697468206164646974696f6e616c206669656c647320696e207468652066757475",
                "72652c207375636820617320746869733a20415a4d77794d78496244382d756775464e7036723851227d",
            ),
            signature: concat!(
                "30450220694969d3ee928de6f02ef23a9c644d7d779916451734a94b432542f498a1ebe90221008b0819",
                "c824218a97152cd099c55bfb1477b29d900a49a64018314f9bfccda163",
            ),
        };

        /// RS256, attestation `packed` with a certificate, UV at the registration alone.
        pub const RS256_PACKED: Vector = Vector {
            section: "16.10",
            registration_challenge: "bea8f0770009bd57f2c0df6fea9f743a27e4b61bbe923c862c7aad7a9fc8e4a6",
            registration_client_data: concat!(
                "7b2274797065223a22776562617574686e2e637265617465222c226368616c6c656e6765223a2276716a",
                "776477414a76566679774e3976367039304f69666b7468752d6b6a79474c48717465705f49354b59222c",
                "226f726967696e223a2268747470733a2f2f6578616d706c652e6f7267222c2263726f73734f72696769",
                "6e223a66616c73657d",
            ),
            attestation_object: concat!(
                "a363666d74667061636b65646761747453746d74a363616c672663736967584730450221008b8c5c6ea8",
                "c142c032e0be69e1353d44461c5c9109941cdda951b976eb95b6b302204d52f406c19e254b3ff9589bd1",
                "8070fb055ac8db12fdd0a6734bea9d7168e900637835638159022630820222308201c7a0030201020210",
                "1f6fb7a5ece81b45896b983a995da5f3300a06082a8648ce3d0403023062311e301c06035504030c1557",
                "6562417574686e207465737420766563746f7273310c300a060355040a0c035733433125302306035504",
                "0b0c1c41757468656e74696361746f72204174746573746174696f6e204341310b300906035504061302",
                "41413020170d3234303130313030303030305a180f33303234303130313030303030305a305f311e301c",
                "06035504030c15576562417574686e207465737420766563746f7273310c300a060355040a0c03573343",
                "31223020060355040b0c1941757468656e74696361746f72204174746573746174696f6e310b30090603",
                "550406130241413059301306072a8648ce3d020106082a8648ce3d03010703420004b7b36b7542a11120",
                "b443c794d0c99fdc25a06b76586413d81e086163ef6fe147a557afc34e2861d9057d6d465d4705a03105",
                "50bdeeb5f35ee35b9425ab859981a360305e300c0603551d130101ff04023000300e0603551d0f0101ff",
                "040403020780301d0603551d0e04160414fb37b647bccfb9e54d989eaaacc1633868703fb3301f060355",
                "1d2304183016801445aff715b0dd786741fee996ebc16547a3931b1e300a06082a8648ce3d0403020349",
                "003046022100b86bc129d92afca7d9869a39f70f139a305b4073a39eb654d81424bed5757d91022100cf",
                "9f7c60cab7c4a7d3e7f0020f281a93d4fd0a9f95121b989f56932a68885fba6861757468446174615902",
                "1bbfabc37432958b063360d3ad6461c9c4735ae7f8edd46592a5e0f01452b2e4b55d00000000428f8878",
                "298b9862a36ad8c7527bfef20020992a18acc83f67533600c1138a4b4c4bd236de13629cf025ed17cb00",
                "b00b74dfa4010303390100205901b403ffffffffffffffffffffffffffffffffffffffffffffffffffff",
                "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
                "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
                "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
                "fffffffffffffff7ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
                "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
                "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff800000",
                "000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
                "000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
                "000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
                "000000000000000000000000000000000000000000000000000000000000012143010001",
            ),
            assertion_challenge: "295f59f5fa8fe62c5aca9e27626c78c8da376ae6d8cd2dd29aebad601e1bc4c5",
            authenticator_data: "bfabc37432958b063360d3ad6461c9c4735ae7f8edd46592a5e0f01452b2e4b51900000000",
            assertion_client_data: concat!(
                "7b2274797065223a22776562617574686e2e676574222c226368616c6c656e6765223a224b56395a3966",
                "7150356978617970346e596d7834794e6f33617562597a5333536d75757459423462784d55222c226f72",
                "6967696e223a2268747470733a2f2f6578616d706c652e6f7267222c2263726f73734f726967696e223a",
                "66616c73657d",
            ),
            signature: concat!(
                "01063d52d7c39b4d432fc7063c5d93e582bdcb16889cd71f888d67d880ea730a428498d3bc8e1ee11f2b",
                "1ecbe6c292b118c55ffaaddefa8cad0a54dd137c51f1eec673f1bb6c4d1789d6826a222b22d0f585fc90",
                "1fdc933212e579d199b89d672aa44891333e6a1355536025e82b25590256c3538229b55737083b2f6b93",
                "77e49e2472f11952f79fdd0da180b5ffd901b4049a8f081bb40711bef76c62aed943571f2d0575304cb5",
                "49d68d8892f95086a30f93716aee818f8dc06e96c0d5e0ed4cfa9fd8773d90464b68cf140f7986666ff9",
                "c9e3302acd0535d60d769f465e2ab57ef8aabc89fccfef7ba32a64154a8b3d26be2298f470b8cc5377db",
                "e3dfd4b0b45f8f01e63bde6cfc76b62771f9b70aa27cf40152cad93aa5acd784fd4b90f676e2ea828d0b",
                "f2400aebbaae4153e5838f537f88b6228346782a93a899be66ec77de45b3efcf311da6321c92e6b0cd11",
                "bfe653bf3e98cee8e341f02d67dbb6f9c98d9e8178090cfb5b70fbc6d541599ac794ae2f1d4de1286ec8",
                "de8c2daf7b1d15c8438e90d924df5c19045220a4c8438c1b979bbe016cf3d0eeec23c3999d4882cc645b",
                "776de930756612cdc6dd398160ff02a6",
            ),
        };

        /// Ed25519, attestation `packed` with a certificate, no UV.
        pub const ED25519_PACKED: Vector = Vector {
            section: "16.11",
            registration_challenge: "a8abf9dabdc6b0df63466b39bda9e8a34a34e185337a59f1c579990676d3b3bd",
            registration_client_data: concat!(
                "7b2274797065223a22776562617574686e2e637265617465222c226368616c6c656e6765223a22714b76",
                "3532723347734e396a526d733576616e6f6f306f303459557a656c6e7878586d5a426e6254733730222c",
                "226f726967696e223a2268747470733a2f2f6578616d706c652e6f7267222c2263726f73734f72696769",
                "6e223a66616c73652c22657874726144617461223a22636c69656e74446174614a534f4e206d61792062",
                "6520657874656e6465642077697468206164646974696f6e616c206669656c647320696e207468652066",
                "75747572652c207375636820617320746869733a20425f44543567375a445f2d394f544c595835497645",
                "51227d",
            ),
            attestation_object: concat!(
                "a363666d74667061636b65646761747453746d74a363616c67266373696758483046022100d83f60bd80",
                "269537583218858aefb03ac57d45fa06e42feaae332d187f62da9f022100a02bd3cb6f7e1d283c93bad1",
                "f3f4b5a4c0494463da7fdbf256949116754d1f17637835638159022730820223308201c8a00302010202",
                "1100b2cfc9ea33c8643b0e1a760463eaf164300a06082a8648ce3d0403023062311e301c06035504030c",
                "15576562417574686e207465737420766563746f7273310c300a060355040a0c03573343312530230603",
                "55040b0c1c41757468656e74696361746f72204174746573746174696f6e204341310b30090603550406",
                "130241413020170d3234303130313030303030305a180f33303234303130313030303030305a305f311e",
                "301c06035504030c15576562417574686e207465737420766563746f7273310c300a060355040a0c0357",
                "334331223020060355040b0c1941757468656e74696361746f72204174746573746174696f6e310b3009",
                "0603550406130241413059301306072a8648ce3d020106082a8648ce3d03010703420004dd2b7a564b73",
                "b8c0b81c4c62e521925c4d1198ec9f583dbf1eebe364b65cd9c29a9bdf346aaa81fb6b9507e5249a52fd",
                "af8e39e26b0b7dc45992a7e233b70f70a360305e300c0603551d130101ff04023000300e0603551d0f01",
                "01ff040403020780301d0603551d0e041604140ae27546bc7eccb1b4b597bd354f0c0b1f1f8f8e301f06",
                "03551d2304183016801445aff715b0dd786741fee996ebc16547a3931b1e300a06082a8648ce3d040302",
                "0349003046022100a0d434ecb5fc3bfd7da5f41904517ad2836249f561bd834ba7a438a8ab7a4ce80221",
                "00fac845bb7a02513b58e9f319654dbe49b0f02b95835bac568c71f8a18cdde9ab686175746844617461",
                "5881bfabc37432958b063360d3ad6461c9c4735ae7f8edd46592a5e0f01452b2e4b54100000000d5aa33",
                "581e8ca478e20fe713f5d32ff20020ce9f840ed96599580cd140fbc7bb3230633f50f61041aff73308ae",
                "71caa8a2bda401010327200621582044e06ddd331c36a8dc667bab52bcae63486c916aa5e339e6acebaa",
                "84934bf832",
            ),
            assertion_challenge: "895957e01c633a698348a2d8a31a54b7db27e8c1c43b2080d79ae2190267bfd2",
            authenticator_data: "bfabc37432958b063360d3ad6461c9c4735ae7f8edd46592a5e0f01452b2e4b50100000000",
            assertion_client_data: concat!(
                "7b2274797065223a22776562617574686e2e676574222c226368616c6c656e6765223a2269566c583442",
                "786a4f6d6d44534b4c596f7870557439736e364d48454f7943413135726947514a6e763949222c226f72",
                "6967696e223a2268747470733a2f2f6578616d706c652e6f7267222c2263726f73734f726967696e223a",
                "66616c73657d",
            ),
            signature: concat!(
                "f5c59c7e46c34f6f8cc197101ddf9934fa2595f68eb1913a637e8419eb9ba4cfdfc48f85393bc0d40b01",
                "1f0d6fecb097d6607525713223a0dc0d453993dae00b",
            ),
        };
    }

    impl level_3::Vector {
        fn party() -> RelyingParty {
            RelyingParty::new(level_3::RP_ID, level_3::ORIGIN)
        }

        /// The registration of `attestation_object`.
        fn register(&self, attestation_object: Vec<u8>) -> Result<RegisteredPasskey, Refusal> {
            verify_registration(
                &Self::party(),
                &challenge(&hex(self.registration_challenge)),
                &RegistrationResponse {
                    client_data_json: hex(self.registration_client_data),
                    attestation_object,
                    transports: Vec::new(),
                },
            )
        }

        /// The authentication by the passkey of `public_key` with `signature`.
        fn sign_in(
            &self,
            public_key: &CredentialPublicKey,
            backup_eligible: bool,
            signature: Vec<u8>,
        ) -> Result<VerifiedAssertion, Refusal> {
            verify_assertion(
                &Self::party(),
                &challenge(&hex(self.assertion_challenge)),
                Asserted {
                    public_key,
                    user_handle: b"person",
                    sign_count: 0,
                    backup_eligible,
                },
                &AssertionResponse {
                    credential_id: Vec::new(),
                    client_data_json: hex(self.assertion_client_data),
                    authenticator_data: hex(self.authenticator_data),
                    signature,
                    user_handle: Some(b"person".to_vec()),
                },
            )
        }

        /// The signature with one byte changed.
        fn forged_signature(&self) -> Vec<u8> {
            let mut forged = hex(self.signature);
            *forged.last_mut().unwrap() ^= 0x01;
            forged
        }
    }

    fn base64(text: &str) -> Vec<u8> {
        URL_SAFE_NO_PAD.decode(text).unwrap()
    }

    #[test]
    fn registers_and_signs_in_with_the_rs256_passkey_of_the_windows_hello_vector() {
        use windows_hello::*;
        let party = RelyingParty::new(RP_ID, ORIGIN);
        let registered = verify_registration(
            &party,
            &challenge(&hex(REGISTRATION_CHALLENGE)),
            &RegistrationResponse {
                client_data_json: hex(REGISTRATION_CLIENT_DATA),
                attestation_object: hex(ATTESTATION_OBJECT),
                transports: Vec::new(),
            },
        )
        .unwrap();
        assert_eq!(registered.id.as_bytes(), hex(CREDENTIAL_ID));
        assert_eq!(registered.public_key.algorithm(), RS256);
        assert_eq!(registered.sign_count, 0);
        assert!(!registered.backup_eligible);
        assert!(!registered.backed_up);
        // Windows Hello reports no AAGUID under attestation `none`.
        assert_eq!(registered.aaguid, [0; 16]);

        let response = AssertionResponse {
            credential_id: hex(CREDENTIAL_ID),
            client_data_json: hex(ASSERTION_CLIENT_DATA),
            authenticator_data: hex(AUTHENTICATOR_DATA),
            signature: hex(SIGNATURE),
            user_handle: Some(hex(USER_HANDLE)),
        };
        let asserted = Asserted {
            public_key: &registered.public_key,
            user_handle: &hex(USER_HANDLE),
            sign_count: 0,
            backup_eligible: false,
        };
        let assertion_challenge = challenge(&hex(ASSERTION_CHALLENGE));
        assert_eq!(
            verify_assertion(&party, &assertion_challenge, asserted, &response),
            Ok(VerifiedAssertion {
                sign_count: 1,
                backed_up: false
            })
        );

        // The same assertion presented once its counter is kept is refused.
        let replayed = Asserted {
            sign_count: 1,
            ..asserted
        };
        assert_eq!(
            verify_assertion(&party, &assertion_challenge, replayed, &response),
            Err(Refusal::SignCount)
        );
        let mut tampered = response.clone();
        tampered.signature[0] ^= 1;
        assert_eq!(
            verify_assertion(&party, &assertion_challenge, asserted, &tampered),
            Err(Refusal::Signature)
        );
    }

    #[test]
    fn registers_the_es256_passkey_of_the_pixel_vector() {
        use pixel::*;
        let registered = verify_registration(
            &RelyingParty::new(RP_ID, ORIGIN),
            &challenge(&base64(CHALLENGE)),
            &RegistrationResponse {
                client_data_json: base64(CLIENT_DATA),
                attestation_object: base64(ATTESTATION_OBJECT),
                transports: Vec::new(),
            },
        )
        .unwrap();
        assert_eq!(registered.public_key.algorithm(), ES256);
        assert_eq!(registered.id.as_bytes().len(), 65);
    }

    #[test]
    fn registers_the_eddsa_passkey_of_the_yubikey_bio_vector() {
        use yubikey_bio::*;
        let registered = verify_registration(
            &RelyingParty::new(RP_ID, ORIGIN),
            &challenge(&base64(CHALLENGE)),
            &RegistrationResponse {
                client_data_json: base64(CLIENT_DATA),
                attestation_object: base64(ATTESTATION_OBJECT),
                transports: Vec::new(),
            },
        )
        .unwrap();
        assert_eq!(registered.public_key.algorithm(), EDDSA);
        assert_eq!(registered.sign_count, 1);
    }

    /// The attestation object `none` would give the authenticator data of `packed`.
    fn as_none(packed: &[u8]) -> Vec<u8> {
        let Ok(Value::Map(entries)) = cbor::read(packed) else {
            panic!("the vector is a map");
        };
        let Some((_, Value::Bytes(data))) = entries
            .iter()
            .find(|(key, _)| *key == Value::Text("authData"))
        else {
            panic!("the vector holds authData");
        };
        let mut object = vec![0xa3, 0x63];
        object.extend(b"fmt");
        object.push(0x64);
        object.extend(b"none");
        object.push(0x67);
        object.extend(b"attStmt");
        object.push(0xa0);
        object.push(0x68);
        object.extend(b"authData");
        object.push(0x59);
        object.extend(u16::try_from(data.len()).unwrap().to_be_bytes());
        object.extend(*data);
        object
    }

    #[test]
    fn takes_the_packed_self_attestation_of_the_touch_id_vector_only_as_its_key_signed_it() {
        use touch_id::*;
        let party = RelyingParty::new(RP_ID, ORIGIN);
        let packed = RegistrationResponse {
            client_data_json: hex(CLIENT_DATA),
            attestation_object: hex(ATTESTATION_OBJECT),
            transports: Vec::new(),
        };
        let verify = |response: &RegistrationResponse| {
            verify_registration(&party, &challenge(&hex(CHALLENGE)), response)
        };
        let registered = verify(&packed).unwrap();
        assert_eq!(registered.public_key.algorithm(), ES256);
        // The AAGUID Chrome's Touch ID authenticator reports.
        assert_eq!(
            registered.aaguid.as_slice(),
            hex("adce000235bcc60a648b0b25f1f05503")
        );

        // The last byte of the signature, which ends where "authData" starts.
        let mut forged = packed.clone();
        let auth_data = forged
            .attestation_object
            .windows(8)
            .position(|window| window == b"authData")
            .unwrap();
        forged.attestation_object[auth_data - 2] ^= 0x01;
        assert_eq!(verify(&forged), Err(Refusal::Attestation));

        let none = RegistrationResponse {
            attestation_object: as_none(&packed.attestation_object),
            ..packed
        };
        assert_eq!(verify(&none), Ok(registered));
    }

    #[test]
    fn registers_and_signs_in_with_the_specs_es256_vector_that_verifies_the_user() {
        let vector = &level_3::ES256_PACKED;
        let object = hex(vector.attestation_object);
        // Its attestation holds a certificate, which is not taken.
        assert_eq!(vector.register(object.clone()), Err(Refusal::Attestation));

        let registered = vector.register(as_none(&object)).unwrap();

        let (key, eligible) = (&registered.public_key, registered.backup_eligible);
        assert_eq!(key.algorithm(), ES256);
        assert!(vector.sign_in(key, eligible, hex(vector.signature)).is_ok());
        assert_eq!(
            vector.sign_in(key, eligible, vector.forged_signature()),
            Err(Refusal::Signature)
        );
    }

    #[test]
    fn registers_the_specs_self_attested_vector_only_as_its_key_signed_it() {
        let vector = &level_3::ES256_SELF;
        let mut object = hex(vector.attestation_object);
        assert_eq!(
            vector
                .register(object.clone())
                .unwrap()
                .public_key
                .algorithm(),
            ES256
        );
        // The last byte of the attestation's signature, before the text "authData" and its head.
        let auth_data = object.windows(8).position(|at| at == b"authData").unwrap();
        object[auth_data - 2] ^= 0x01;
        assert_eq!(vector.register(object), Err(Refusal::Attestation));
    }

    #[test]
    fn verifies_the_specs_signatures_whose_ceremonies_are_refused_for_no_user_verification() {
        for (vector, algorithm, verified_at_registration, verified_at_sign_in) in [
            (level_3::ES256_NONE, ES256, false, false),
            (level_3::ES256_SELF, ES256, true, false),
            (level_3::ES256_LONG_ID, ES256, false, true),
            (level_3::RS256_PACKED, RS256, true, false),
            (level_3::ED25519_PACKED, EDDSA, false, false),
        ] {
            let section = vector.section;
            let object = as_none(&hex(vector.attestation_object));
            let (data, _) = attestation_object(&object).unwrap();
            let data = AuthenticatorData::try_from(data).unwrap();
            let backup_eligible = data.has(BACKUP_ELIGIBLE);
            let key = data.attested.unwrap().public_key;
            assert_eq!(key.algorithm(), algorithm, "{section}");

            let registered = vector.register(object.clone()).map(drop);
            let refused = Err(Refusal::UserNotVerified);
            if verified_at_registration {
                assert_eq!(registered, Ok(()), "{section}");
            } else {
                assert_eq!(registered, refused, "{section}");
            }
            let signed_in = |signature| vector.sign_in(&key, backup_eligible, signature).map(drop);
            if verified_at_sign_in {
                assert_eq!(signed_in(hex(vector.signature)), Ok(()), "{section}");
                assert_eq!(
                    signed_in(vector.forged_signature()),
                    Err(Refusal::Signature),
                    "{section}"
                );
            } else {
                assert_eq!(signed_in(hex(vector.signature)), refused, "{section}");
            }

            let signed = signed_message(
                &hex(vector.authenticator_data),
                &hex(vector.assertion_client_data),
            );
            assert!(key.verifies(&signed, &hex(vector.signature)), "{section}");
            assert!(
                !key.verifies(&signed, &vector.forged_signature()),
                "{section}"
            );
        }
    }
}
