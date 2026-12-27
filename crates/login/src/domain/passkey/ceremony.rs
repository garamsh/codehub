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
    //! webauthn-rs-core 0.6.3 (crates.io), `src/core.rs`, each named here by its test there.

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
        object.extend([0x58, u8::try_from(data.len()).unwrap()]);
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
}
