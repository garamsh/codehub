//! Passkeys through the use cases (ADR 0108, step 2; issue #470, lead decision of 2026-12-26):
//! registering one while signed in and signing in with it, each check of a ceremony refusing the
//! response that fails it alone, beside the same response passing without the fault.

#[cfg(test)]
pub mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use aws_lc_rs::digest::{SHA256, digest};
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::rsa::KeySize;
use aws_lc_rs::signature::{
    ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, Ed25519KeyPair, KeyPair as _, RSA_PKCS1_SHA256,
    RsaKeyPair,
};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use common::{NOW, PasskeyHarness, here, passkeys_over};
use login::domain::passkey::authenticator_data::AuthenticatorDataError;
use login::domain::passkey::cbor::CborError;
use login::domain::passkey::ceremony::{
    AssertionResponse, Challenge, PendingCeremony, Refusal, RegistrationResponse,
};
use login::domain::passkey::credential::{
    Credential, CredentialId, InvalidTransports, PasskeyName,
};
use login::domain::passkey::public_key::{ALGORITHMS, EDDSA, ES256, PublicKeyError, RS256};
use login::domain::provider::id::Subject;
use login::domain::provider::secret::SecretHash;
use login::port::driven::passkey::passkey_store::{Deletion, PasskeyStore, PasskeyStoreError};
use login::port::driving::passkey::ceremonies::{Ceremonies, PasskeyError};
use login::port::driving::passkey::own_passkeys::OwnPasskeys;
use login::port::driving::people::accounts::People;
use login_adapter_memory::MemoryPasskeyStore;

/// The RP ID and origin of the tests' issuer, `https://login.example.com`.
const RP_ID: &str = "login.example.com";
const ORIGIN: &str = "https://login.example.com";

/// Flags UP, UV, BE, BS and AT.
const UP: u8 = 0x01;
const UV: u8 = 0x04;
const BE: u8 = 0x08;
const BS: u8 = 0x10;
const AT: u8 = 0x40;

/// A software authenticator holding one key.
enum Key {
    Es256(EcdsaKeyPair),
    Ed25519(Ed25519KeyPair),
    Rs256(RsaKeyPair),
}

struct Authenticator {
    key: Key,
    id: Vec<u8>,
}

impl Authenticator {
    #[cfg(test)]
    fn es256(seed: u8) -> Self {
        Self {
            key: Key::Es256(EcdsaKeyPair::generate(&ECDSA_P256_SHA256_ASN1_SIGNING).unwrap()),
            id: vec![seed; 16],
        }
    }

    #[cfg(test)]
    fn ed25519(seed: u8) -> Self {
        Self {
            key: Key::Ed25519(Ed25519KeyPair::generate().unwrap()),
            id: vec![seed; 16],
        }
    }

    #[cfg(test)]
    fn rs256(seed: u8) -> Self {
        Self {
            key: Key::Rs256(RsaKeyPair::generate(KeySize::Rsa2048).unwrap()),
            id: vec![seed; 16],
        }
    }

    /// The COSE_Key of its public key.
    #[cfg(test)]
    fn cose_key(&self) -> Vec<u8> {
        match &self.key {
            Key::Es256(pair) => {
                let point = pair.public_key().as_ref();
                let mut key = vec![0xa5, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01, 0x21, 0x58, 0x20];
                key.extend(&point[1..33]);
                key.extend([0x22, 0x58, 0x20]);
                key.extend(&point[33..65]);
                key
            }
            Key::Ed25519(pair) => {
                let mut key = vec![0xa4, 0x01, 0x01, 0x03, 0x27, 0x20, 0x06, 0x21, 0x58, 0x20];
                key.extend(pair.public_key().as_ref());
                key
            }
            Key::Rs256(pair) => {
                // {1: 3, 3: -257, -1: n, -2: 65537}.
                let mut key = vec![
                    0xa4, 0x01, 0x03, 0x03, 0x39, 0x01, 0x00, 0x20, 0x59, 0x01, 0x00,
                ];
                key.extend(
                    pair.public_key()
                        .modulus()
                        .big_endian_without_leading_zero(),
                );
                key.extend([0x21, 0x43, 0x01, 0x00, 0x01]);
                key
            }
        }
    }

    #[cfg(test)]
    fn sign(&self, message: &[u8]) -> Vec<u8> {
        match &self.key {
            Key::Es256(pair) => pair
                .sign(&SystemRandom::new(), message)
                .unwrap()
                .as_ref()
                .to_vec(),
            Key::Ed25519(pair) => pair.sign(message).as_ref().to_vec(),
            Key::Rs256(pair) => {
                let mut signature = vec![0; pair.public_modulus_len()];
                pair.sign(
                    &RSA_PKCS1_SHA256,
                    &SystemRandom::new(),
                    message,
                    &mut signature,
                )
                .unwrap();
                signature
            }
        }
    }
}

/// What a response is made of; [`Ceremony::registration`] and [`Ceremony::assertion`] start from
/// what a well-behaved browser and authenticator send, and a test changes one field.
#[derive(Clone)]
struct Ceremony {
    kind: &'static str,
    challenge: Vec<u8>,
    origin: String,
    cross_origin: bool,
    top_origin: Option<&'static str>,
    rp_id: String,
    flags: u8,
    sign_count: u32,
    format: &'static str,
    statement: Vec<u8>,
    cose_key: Option<Vec<u8>>,
    after_data: Vec<u8>,
    user_handle: Option<Vec<u8>>,
    aaguid: [u8; 16],
    transports: Vec<String>,
}

/// The AAGUID the tests' authenticators report.
const AAGUID: [u8; 16] = [0xad; 16];

impl Ceremony {
    #[cfg(test)]
    fn registration(challenge: &Challenge) -> Self {
        Self {
            kind: "webauthn.create",
            challenge: challenge.as_bytes().to_vec(),
            origin: ORIGIN.to_owned(),
            cross_origin: false,
            top_origin: None,
            rp_id: RP_ID.to_owned(),
            flags: UP | UV | AT,
            sign_count: 0,
            format: "none",
            statement: vec![0xa0],
            cose_key: None,
            after_data: vec![],
            user_handle: None,
            aaguid: AAGUID,
            transports: vec!["internal".to_owned(), "hybrid".to_owned()],
        }
    }

    #[cfg(test)]
    fn assertion(challenge: &Challenge, subject: &Subject, sign_count: u32) -> Self {
        Self {
            kind: "webauthn.get",
            flags: UP | UV,
            sign_count,
            user_handle: Some(subject.to_bytes().to_vec()),
            ..Self::registration(challenge)
        }
    }

    #[cfg(test)]
    fn client_data(&self) -> Vec<u8> {
        let top_origin = self
            .top_origin
            .map(|origin| format!(r#","topOrigin":"{origin}""#))
            .unwrap_or_default();
        format!(
            r#"{{"type":"{}","challenge":"{}","origin":"{}","crossOrigin":{}{top_origin}}}"#,
            self.kind,
            URL_SAFE_NO_PAD.encode(&self.challenge),
            self.origin,
            self.cross_origin
        )
        .into_bytes()
    }

    #[cfg(test)]
    fn authenticator_data(&self, authenticator: &Authenticator) -> Vec<u8> {
        let mut data = digest(&SHA256, self.rp_id.as_bytes()).as_ref().to_vec();
        data.push(self.flags);
        data.extend(self.sign_count.to_be_bytes());
        if self.flags & AT == AT {
            data.extend(self.aaguid);
            data.extend(u16::try_from(authenticator.id.len()).unwrap().to_be_bytes());
            data.extend(&authenticator.id);
            data.extend(
                self.cose_key
                    .clone()
                    .unwrap_or_else(|| authenticator.cose_key()),
            );
        }
        data.extend(&self.after_data);
        data
    }

    #[cfg(test)]
    fn make_registration(&self, authenticator: &Authenticator) -> RegistrationResponse {
        let data = self.authenticator_data(authenticator);
        let mut object = vec![0xa3, 0x63];
        object.extend(b"fmt");
        object.push(0x60 | u8::try_from(self.format.len()).unwrap());
        object.extend(self.format.as_bytes());
        object.push(0x67);
        object.extend(b"attStmt");
        object.extend(&self.statement);
        object.push(0x68);
        object.extend(b"authData");
        object.push(0x59);
        object.extend(u16::try_from(data.len()).unwrap().to_be_bytes());
        object.extend(data);
        RegistrationResponse {
            client_data_json: self.client_data(),
            attestation_object: object,
            transports: self.transports.clone(),
        }
    }

    #[cfg(test)]
    fn make_assertion(&self, authenticator: &Authenticator) -> AssertionResponse {
        let client_data_json = self.client_data();
        let authenticator_data = self.authenticator_data(authenticator);
        let signed = [
            authenticator_data.as_slice(),
            digest(&SHA256, &client_data_json).as_ref(),
        ]
        .concat();
        AssertionResponse {
            credential_id: authenticator.id.clone(),
            signature: authenticator.sign(&signed),
            client_data_json,
            authenticator_data,
            user_handle: self.user_handle.clone(),
        }
    }
}

/// A harness over an in-memory passkey store.
#[cfg(test)]
async fn harness() -> PasskeyHarness {
    passkeys_over(|store| Arc::new(store)).await
}

/// A new person, invited by the harness's admin, and their session.
#[cfg(test)]
async fn person(harness: &PasskeyHarness, name: &str) -> (Subject, String) {
    let invitation = harness
        .accounts
        .invite(&harness.admin, name, false, NOW)
        .await
        .unwrap();
    let accepted = harness
        .accounts
        .accept(invitation.as_str(), NOW)
        .await
        .unwrap();
    (
        accepted.person.subject,
        accepted.session.as_str().to_owned(),
    )
}

/// Registers `authenticator` for the person of `session`, with the response `change` makes of a
/// well-behaved one.
#[cfg(test)]
async fn register(
    harness: &PasskeyHarness,
    session: &str,
    authenticator: &Authenticator,
    change: impl FnOnce(&mut Ceremony),
) -> Result<CredentialId, PasskeyError> {
    let options = harness
        .passkeys
        .begin_registration(session, NOW)
        .await
        .unwrap();
    let mut ceremony = Ceremony::registration(&options.challenge);
    change(&mut ceremony);
    harness
        .passkeys
        .finish_registration(
            session,
            &ceremony.make_registration(authenticator),
            &PasskeyName::default(),
            NOW + 1,
        )
        .await
}

/// Signs in with `authenticator`, for `subject`, at counter `sign_count`, with the response
/// `change` makes of a well-behaved one.
#[cfg(test)]
async fn sign_in(
    harness: &PasskeyHarness,
    authenticator: &Authenticator,
    subject: &Subject,
    sign_count: u32,
    change: impl FnOnce(&mut Ceremony),
) -> Result<String, PasskeyError> {
    let start = harness.passkeys.begin_sign_in(here(), NOW).await.unwrap();
    let mut ceremony = Ceremony::assertion(&start.options.challenge, subject, sign_count);
    change(&mut ceremony);
    harness
        .passkeys
        .finish_sign_in(
            start.ceremony.as_str(),
            &ceremony.make_assertion(authenticator),
            None,
            NOW + 1,
        )
        .await
        .map(|session| session.as_str().to_owned())
}

#[tokio::test]
async fn a_signed_in_person_registers_a_passkey_and_signs_in_with_it() {
    for (authenticator, algorithm) in [
        (Authenticator::es256(1), ES256),
        (Authenticator::ed25519(2), EDDSA),
        (Authenticator::rs256(3), RS256),
    ] {
        let harness = harness().await;
        let (subject, session) = person(&harness, "Ada").await;

        let options = harness
            .passkeys
            .begin_registration(&session, NOW)
            .await
            .unwrap();
        assert_eq!(options.rp_id, RP_ID);
        assert_eq!(options.user_id, subject.to_bytes());
        assert_eq!(options.user_name.as_str(), "Ada");
        assert_eq!(options.algorithms, ALGORITHMS);
        assert_eq!(options.exclude, vec![]);
        assert_eq!(options.timeout, 300);
        let response = Ceremony::registration(&options.challenge).make_registration(&authenticator);
        let id = harness
            .passkeys
            .finish_registration(&session, &response, &"Laptop".parse().unwrap(), NOW + 1)
            .await
            .unwrap();
        assert_eq!(id.as_bytes(), authenticator.id);
        let kept = harness.store.credential(&id).await.unwrap().unwrap();
        assert_eq!(kept.subject, subject);
        assert_eq!(kept.public_key.algorithm(), algorithm);
        // What only a registration reports is kept with it.
        assert_eq!(kept.aaguid, AAGUID);
        assert_eq!(kept.transports.as_slice(), ["internal", "hybrid"]);
        assert_eq!(kept.name.as_str(), "Laptop");
        assert!(!kept.backed_up);

        let signed_in = sign_in(&harness, &authenticator, &subject, 1, |_| {})
            .await
            .unwrap();
        let holder = harness
            .accounts
            .signed_in(&signed_in, NOW + 2)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(holder.person.subject, subject);
        assert_eq!(
            harness
                .store
                .credential(&id)
                .await
                .unwrap()
                .unwrap()
                .sign_count,
            1
        );
    }
}

#[tokio::test]
async fn a_passkeys_backup_state_is_kept_at_registration_and_rewritten_at_each_sign_in() {
    let harness = harness().await;
    let (subject, session) = person(&harness, "Ada").await;
    let authenticator = Authenticator::es256(1);
    let id = register(&harness, &session, &authenticator, |c| c.flags |= BE | BS)
        .await
        .unwrap();
    let backed_up = || async {
        harness
            .store
            .credential(&id)
            .await
            .unwrap()
            .unwrap()
            .backed_up
    };
    assert!(backed_up().await);

    sign_in(&harness, &authenticator, &subject, 1, |c| c.flags |= BE)
        .await
        .unwrap();
    assert!(!backed_up().await);
    sign_in(&harness, &authenticator, &subject, 2, |c| {
        c.flags |= BE | BS
    })
    .await
    .unwrap();
    assert!(backed_up().await);
}

#[tokio::test]
async fn a_registration_refuses_more_transports_or_a_longer_one_than_a_passkey_keeps() {
    let harness = harness().await;
    let (_, session) = person(&harness, "Ada").await;
    for transports in [vec!["usb".to_owned(); 17], vec!["u".repeat(33)]] {
        assert_eq!(
            register(&harness, &session, &Authenticator::es256(1), |c| {
                c.transports = transports;
            })
            .await,
            Err(PasskeyError::Refused(Refusal::Transports(
                InvalidTransports
            )))
        );
    }
    // The control: sixteen of 32 bytes, unknown to the login module, are kept as they came.
    let kept = vec!["u".repeat(32); 16];
    let id = register(&harness, &session, &Authenticator::es256(1), |c| {
        c.transports = kept.clone();
    })
    .await
    .unwrap();
    assert_eq!(
        harness
            .store
            .credential(&id)
            .await
            .unwrap()
            .unwrap()
            .transports
            .as_slice(),
        kept.as_slice()
    );
}

#[tokio::test]
async fn registration_excludes_the_persons_passkeys_and_refuses_one_kept_already() {
    let harness = harness().await;
    let (_, ada) = person(&harness, "Ada").await;
    let authenticator = Authenticator::es256(1);
    let id = register(&harness, &ada, &authenticator, |_| {})
        .await
        .unwrap();

    let options = harness
        .passkeys
        .begin_registration(&ada, NOW)
        .await
        .unwrap();
    assert_eq!(options.exclude, vec![id]);

    let (_, grace) = person(&harness, "Grace").await;
    assert_eq!(
        register(&harness, &grace, &authenticator, |_| {}).await,
        Err(PasskeyError::CredentialTaken)
    );
    assert!(
        register(&harness, &grace, &Authenticator::es256(2), |_| {})
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn a_registration_finishes_only_under_the_session_that_started_it() {
    let harness = harness().await;
    let (_, session) = person(&harness, "Ada").await;
    let other = harness
        .accounts
        .replace_recovery_codes(&session, NOW)
        .await
        .unwrap();
    let second_session = harness
        .accounts
        .recover(other[0].as_str(), common::source("10.0.0.2"), None, NOW)
        .await
        .unwrap();
    let authenticator = Authenticator::es256(1);

    assert_eq!(
        harness.passkeys.begin_registration("no session", NOW).await,
        Err(PasskeyError::NotSignedIn)
    );
    let options = harness
        .passkeys
        .begin_registration(&session, NOW)
        .await
        .unwrap();
    let response = Ceremony::registration(&options.challenge).make_registration(&authenticator);
    assert_eq!(
        harness
            .passkeys
            .finish_registration(
                second_session.as_str(),
                &response,
                &PasskeyName::default(),
                NOW + 1
            )
            .await,
        Err(PasskeyError::UnknownCeremony)
    );
    assert!(
        harness
            .passkeys
            .finish_registration(&session, &response, &PasskeyName::default(), NOW + 1)
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn a_ceremony_is_finished_once_whether_or_not_its_response_passes() {
    let harness = harness().await;
    let (subject, session) = person(&harness, "Ada").await;
    let authenticator = Authenticator::es256(1);

    let options = harness
        .passkeys
        .begin_registration(&session, NOW)
        .await
        .unwrap();
    let mut wrong = Ceremony::registration(&options.challenge);
    wrong.origin = "https://evil.example.com".to_owned();
    assert_eq!(
        harness
            .passkeys
            .finish_registration(
                &session,
                &wrong.make_registration(&authenticator),
                &PasskeyName::default(),
                NOW + 1
            )
            .await,
        Err(PasskeyError::Refused(Refusal::Origin))
    );
    let right = Ceremony::registration(&options.challenge).make_registration(&authenticator);
    assert_eq!(
        harness
            .passkeys
            .finish_registration(&session, &right, &PasskeyName::default(), NOW + 1)
            .await,
        Err(PasskeyError::UnknownCeremony)
    );
    register(&harness, &session, &authenticator, |_| {})
        .await
        .unwrap();

    let start = harness.passkeys.begin_sign_in(here(), NOW).await.unwrap();
    let assertion =
        Ceremony::assertion(&start.options.challenge, &subject, 1).make_assertion(&authenticator);
    assert!(
        harness
            .passkeys
            .finish_sign_in(start.ceremony.as_str(), &assertion, None, NOW + 1)
            .await
            .is_ok()
    );
    let again =
        Ceremony::assertion(&start.options.challenge, &subject, 2).make_assertion(&authenticator);
    assert_eq!(
        harness
            .passkeys
            .finish_sign_in(start.ceremony.as_str(), &again, None, NOW + 1)
            .await,
        Err(PasskeyError::UnknownCeremony)
    );
}

#[tokio::test]
async fn a_ceremony_expires_after_its_lifetime() {
    let harness = harness().await;
    let (subject, session) = person(&harness, "Ada").await;
    let authenticator = Authenticator::es256(1);
    register(&harness, &session, &authenticator, |_| {})
        .await
        .unwrap();

    for (finished_at, sign_count) in [(NOW + 300, 1), (NOW + 299, 1)] {
        let start = harness.passkeys.begin_sign_in(here(), NOW).await.unwrap();
        let assertion = Ceremony::assertion(&start.options.challenge, &subject, sign_count)
            .make_assertion(&authenticator);
        let finished = harness
            .passkeys
            .finish_sign_in(start.ceremony.as_str(), &assertion, None, finished_at)
            .await;
        if finished_at == NOW + 300 {
            assert_eq!(finished, Err(PasskeyError::UnknownCeremony));
        } else {
            assert!(finished.is_ok());
        }
    }
}

#[tokio::test]
async fn a_sign_in_finishes_only_with_its_own_token_and_challenge() {
    let harness = harness().await;
    let (subject, session) = person(&harness, "Ada").await;
    let authenticator = Authenticator::es256(1);
    register(&harness, &session, &authenticator, |_| {})
        .await
        .unwrap();
    let first = harness.passkeys.begin_sign_in(here(), NOW).await.unwrap();
    let second = harness.passkeys.begin_sign_in(here(), NOW).await.unwrap();
    let for_first =
        Ceremony::assertion(&first.options.challenge, &subject, 1).make_assertion(&authenticator);

    assert_eq!(
        harness
            .passkeys
            .finish_sign_in("no ceremony", &for_first, None, NOW + 1)
            .await,
        Err(PasskeyError::UnknownCeremony)
    );
    // A registration's ceremony, kept under the session, is no sign-in's.
    harness
        .passkeys
        .begin_registration(&session, NOW)
        .await
        .unwrap();
    assert_eq!(
        harness
            .passkeys
            .finish_sign_in(&session, &for_first, None, NOW + 1)
            .await,
        Err(PasskeyError::UnknownCeremony)
    );
    assert_eq!(
        harness
            .passkeys
            .finish_sign_in(second.ceremony.as_str(), &for_first, None, NOW + 1)
            .await,
        Err(PasskeyError::Refused(Refusal::Challenge))
    );
    assert!(
        harness
            .passkeys
            .finish_sign_in(first.ceremony.as_str(), &for_first, None, NOW + 1)
            .await
            .is_ok()
    );
}

/// Asserts that a registration changed by `change` is refused with `refusal`, and that the same
/// registration unchanged passes.
#[cfg(test)]
async fn registration_refuses(change: impl FnOnce(&mut Ceremony), refusal: Refusal) {
    let harness = harness().await;
    let (_, session) = person(&harness, "Ada").await;
    let authenticator = Authenticator::es256(1);
    assert_eq!(
        register(&harness, &session, &authenticator, change).await,
        Err(PasskeyError::Refused(refusal))
    );
    assert!(
        register(&harness, &session, &authenticator, |_| {})
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn a_registration_of_another_ceremony_type_is_refused() {
    registration_refuses(|c| c.kind = "webauthn.get", Refusal::Type).await;
}

#[tokio::test]
async fn a_registration_for_another_challenge_is_refused() {
    registration_refuses(|c| c.challenge[0] ^= 1, Refusal::Challenge).await;
}

#[tokio::test]
async fn a_registration_from_another_origin_is_refused() {
    registration_refuses(
        |c| c.origin = "https://login.example.com:443".to_owned(),
        Refusal::Origin,
    )
    .await;
}

#[tokio::test]
async fn a_registration_in_a_frame_of_another_origin_is_refused() {
    registration_refuses(|c| c.cross_origin = true, Refusal::CrossOrigin).await;
}

#[tokio::test]
async fn a_registration_naming_a_top_origin_is_refused() {
    registration_refuses(
        |c| c.top_origin = Some("https://evil.example.com"),
        Refusal::CrossOrigin,
    )
    .await;
}

#[tokio::test]
async fn a_registration_for_another_rp_id_is_refused() {
    registration_refuses(|c| c.rp_id = "example.com".to_owned(), Refusal::RpId).await;
}

#[tokio::test]
async fn a_registration_without_the_user_present_is_refused() {
    registration_refuses(|c| c.flags &= !UP, Refusal::UserNotPresent).await;
}

#[tokio::test]
async fn a_registration_without_the_user_verified_is_refused() {
    registration_refuses(|c| c.flags &= !UV, Refusal::UserNotVerified).await;
}

#[tokio::test]
async fn a_registration_backed_up_but_not_eligible_for_it_is_refused() {
    registration_refuses(|c| c.flags |= BS, Refusal::BackupState).await;
}

#[tokio::test]
async fn a_registration_with_an_attestation_neither_none_nor_its_own_is_refused() {
    // `packed` with an empty statement.
    registration_refuses(|c| c.format = "packed", Refusal::Attestation).await;
    // `none` with a statement that is not empty: {"alg": -7}.
    registration_refuses(
        |c| c.statement = vec![0xa1, 0x63, b'a', b'l', b'g', 0x26],
        Refusal::Attestation,
    )
    .await;
}

#[tokio::test]
async fn a_registration_without_attested_credential_data_is_refused() {
    registration_refuses(|c| c.flags &= !AT, Refusal::NoCredential).await;
}

#[tokio::test]
async fn a_registration_of_a_key_of_another_algorithm_is_refused() {
    // An ES256 key under alg -35, ES384.
    let mut es384 = Authenticator::es256(9).cose_key();
    es384.splice(4..5, [0x38, 0x22]);
    registration_refuses(
        |c| c.cose_key = Some(es384),
        Refusal::AuthenticatorData(AuthenticatorDataError::PublicKey(
            PublicKeyError::UnsupportedAlgorithm,
        )),
    )
    .await;
}

#[tokio::test]
async fn authenticator_data_longer_than_its_parts_is_refused() {
    registration_refuses(
        |c| c.after_data = vec![0x00],
        Refusal::AuthenticatorData(AuthenticatorDataError::TrailingBytes),
    )
    .await;
}

/// A change that makes an attestation object malformed, and the error it is refused with.
type Malformation = (fn(&mut Vec<u8>), CborError);

#[tokio::test]
async fn a_malformed_attestation_object_is_refused() {
    let harness = harness().await;
    let (_, session) = person(&harness, "Ada").await;
    let authenticator = Authenticator::es256(1);
    let malformations: [Malformation; 3] = [
        (|object| object.push(0x00), CborError::TrailingBytes),
        (
            |object| {
                object[0] = 0xbf;
                object.push(0xff);
            },
            CborError::IndefiniteLength,
        ),
        // A fourth entry repeating "fmt".
        (
            |object| {
                object[0] = 0xa4;
                object.extend([0x63, b'f', b'm', b't', 0x64, b'n', b'o', b'n', b'e']);
            },
            CborError::DuplicateKey,
        ),
    ];
    for (malform, error) in malformations {
        let options = harness
            .passkeys
            .begin_registration(&session, NOW)
            .await
            .unwrap();
        let mut response =
            Ceremony::registration(&options.challenge).make_registration(&authenticator);
        malform(&mut response.attestation_object);
        assert_eq!(
            harness
                .passkeys
                .finish_registration(&session, &response, &PasskeyName::default(), NOW + 1)
                .await,
            Err(PasskeyError::Refused(Refusal::AttestationObject(error)))
        );
    }
    assert!(
        register(&harness, &session, &authenticator, |_| {})
            .await
            .is_ok()
    );
}

/// A harness holding one person with `authenticator` registered at counter `sign_count`: the
/// harness and the person's subject.
#[cfg(test)]
async fn registered(authenticator: &Authenticator, sign_count: u32) -> (PasskeyHarness, Subject) {
    let harness = harness().await;
    let (subject, session) = person(&harness, "Ada").await;
    register(&harness, &session, authenticator, |c| {
        c.sign_count = sign_count
    })
    .await
    .unwrap();
    (harness, subject)
}

/// Asserts that a sign-in changed by `change` is refused with `refusal`, and that the same
/// sign-in unchanged passes.
#[cfg(test)]
async fn sign_in_refuses(change: impl FnOnce(&mut Ceremony), refusal: Refusal) {
    let authenticator = Authenticator::es256(1);
    let (harness, subject) = registered(&authenticator, 0).await;
    assert_eq!(
        sign_in(&harness, &authenticator, &subject, 1, change).await,
        Err(PasskeyError::Refused(refusal))
    );
    assert!(
        sign_in(&harness, &authenticator, &subject, 1, |_| {})
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn a_sign_in_of_another_ceremony_type_is_refused() {
    sign_in_refuses(|c| c.kind = "webauthn.create", Refusal::Type).await;
}

#[tokio::test]
async fn a_sign_in_for_another_challenge_is_refused() {
    sign_in_refuses(|c| c.challenge[31] ^= 1, Refusal::Challenge).await;
}

#[tokio::test]
async fn a_sign_in_from_another_origin_is_refused() {
    sign_in_refuses(
        |c| c.origin = "https://sub.login.example.com".to_owned(),
        Refusal::Origin,
    )
    .await;
}

#[tokio::test]
async fn a_sign_in_in_a_frame_of_another_origin_is_refused() {
    sign_in_refuses(|c| c.cross_origin = true, Refusal::CrossOrigin).await;
}

#[tokio::test]
async fn a_sign_in_naming_a_top_origin_is_refused() {
    sign_in_refuses(
        |c| c.top_origin = Some("https://evil.example.com"),
        Refusal::CrossOrigin,
    )
    .await;
}

#[tokio::test]
async fn a_sign_in_whose_origin_is_written_otherwise_is_refused() {
    sign_in_refuses(
        |c| c.origin = "https://LOGIN.example.com".to_owned(),
        Refusal::Origin,
    )
    .await;
    sign_in_refuses(
        |c| c.origin = "https://login.example.com/".to_owned(),
        Refusal::Origin,
    )
    .await;
}

#[tokio::test]
async fn a_sign_in_for_another_rp_id_is_refused() {
    sign_in_refuses(
        |c| c.rp_id = "sub.login.example.com".to_owned(),
        Refusal::RpId,
    )
    .await;
}

#[tokio::test]
async fn a_sign_in_without_the_user_present_is_refused() {
    sign_in_refuses(|c| c.flags &= !UP, Refusal::UserNotPresent).await;
}

#[tokio::test]
async fn a_sign_in_without_the_user_verified_is_refused() {
    sign_in_refuses(|c| c.flags &= !UV, Refusal::UserNotVerified).await;
}

#[tokio::test]
async fn a_sign_in_backed_up_but_not_eligible_for_it_is_refused() {
    sign_in_refuses(|c| c.flags |= BS, Refusal::BackupState).await;
}

#[tokio::test]
async fn a_sign_in_whose_backup_eligibility_changed_is_refused() {
    sign_in_refuses(|c| c.flags |= BE, Refusal::BackupEligibility).await;
}

#[tokio::test]
async fn a_sign_in_without_the_persons_user_handle_is_refused() {
    sign_in_refuses(|c| c.user_handle = None, Refusal::UserHandle).await;
    sign_in_refuses(|c| c.user_handle = Some(vec![0; 16]), Refusal::UserHandle).await;
}

#[tokio::test]
async fn a_sign_in_signed_by_another_key_is_refused() {
    let authenticator = Authenticator::es256(1);
    let (harness, subject) = registered(&authenticator, 0).await;
    let impostor = Authenticator {
        id: authenticator.id.clone(),
        ..Authenticator::es256(1)
    };
    assert_eq!(
        sign_in(&harness, &impostor, &subject, 1, |_| {}).await,
        Err(PasskeyError::Refused(Refusal::Signature))
    );
    assert!(
        sign_in(&harness, &authenticator, &subject, 1, |_| {})
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn a_signature_counter_that_does_not_increase_is_refused_unless_both_are_zero() {
    let authenticator = Authenticator::es256(1);
    let (harness, subject) = registered(&authenticator, 5).await;
    for lower_or_equal in [4, 5, 0] {
        assert_eq!(
            sign_in(&harness, &authenticator, &subject, lower_or_equal, |_| {}).await,
            Err(PasskeyError::Refused(Refusal::SignCount))
        );
    }
    assert!(
        sign_in(&harness, &authenticator, &subject, 6, |_| {})
            .await
            .is_ok()
    );

    let counterless = Authenticator::es256(2);
    let (harness, subject) = registered(&counterless, 0).await;
    for _ in 0..2 {
        assert!(
            sign_in(&harness, &counterless, &subject, 0, |_| {})
                .await
                .is_ok()
        );
    }
}

#[tokio::test]
async fn an_unknown_passkey_signs_nobody_in() {
    let authenticator = Authenticator::es256(1);
    let (harness, subject) = registered(&authenticator, 0).await;
    assert_eq!(
        sign_in(&harness, &Authenticator::es256(2), &subject, 1, |_| {}).await,
        Err(PasskeyError::UnknownCredential)
    );
    assert!(
        sign_in(&harness, &authenticator, &subject, 1, |_| {})
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn a_suspended_persons_passkey_signs_them_in_only_once_the_suspension_ends() {
    let authenticator = Authenticator::es256(1);
    let (harness, subject) = registered(&authenticator, 0).await;
    harness
        .accounts
        .suspend(&harness.admin, &subject, NOW)
        .await
        .unwrap();
    assert_eq!(
        sign_in(&harness, &authenticator, &subject, 1, |_| {}).await,
        Err(PasskeyError::UnknownCredential)
    );

    harness
        .accounts
        .unsuspend(&harness.admin, &subject, NOW)
        .await
        .unwrap();
    // The refused sign-in kept its counter, so the next one passes at 2.
    assert!(
        sign_in(&harness, &authenticator, &subject, 2, |_| {})
            .await
            .is_ok()
    );
}

/// A passkey store whose counter another assertion moves right after this one reads it; once.
struct Racing {
    inner: MemoryPasskeyStore,
    raced: AtomicBool,
}

#[async_trait::async_trait]
impl PasskeyStore for Racing {
    async fn put_ceremony(
        &self,
        ceremony: &PendingCeremony,
        now: i64,
    ) -> Result<(), PasskeyStoreError> {
        self.inner.put_ceremony(ceremony, now).await
    }

    async fn take_ceremony(
        &self,
        key: &SecretHash,
        now: i64,
    ) -> Result<Option<PendingCeremony>, PasskeyStoreError> {
        self.inner.take_ceremony(key, now).await
    }

    async fn credentials(&self, subject: &Subject) -> Result<Vec<Credential>, PasskeyStoreError> {
        self.inner.credentials(subject).await
    }

    async fn rename_credential(
        &self,
        subject: &Subject,
        id: &CredentialId,
        name: &PasskeyName,
    ) -> Result<bool, PasskeyStoreError> {
        self.inner.rename_credential(subject, id, name).await
    }

    async fn delete_credential(
        &self,
        subject: &Subject,
        id: &CredentialId,
    ) -> Result<Deletion, PasskeyStoreError> {
        self.inner.delete_credential(subject, id).await
    }

    async fn put_credential(&self, credential: &Credential) -> Result<bool, PasskeyStoreError> {
        self.inner.put_credential(credential).await
    }

    async fn credential(&self, id: &CredentialId) -> Result<Option<Credential>, PasskeyStoreError> {
        let read = self.inner.credential(id).await?;
        if let Some(credential) = &read
            && !self.raced.swap(true, Ordering::SeqCst)
        {
            self.inner
                .advance_sign_count(
                    id,
                    credential.sign_count,
                    credential.sign_count + 1,
                    credential.backed_up,
                )
                .await?;
        }
        Ok(read)
    }

    async fn advance_sign_count(
        &self,
        id: &CredentialId,
        from: u32,
        to: u32,
        backed_up: bool,
    ) -> Result<bool, PasskeyStoreError> {
        self.inner.advance_sign_count(id, from, to, backed_up).await
    }
}

#[tokio::test]
async fn of_two_assertions_read_against_one_counter_only_the_first_signs_in() {
    let authenticator = Authenticator::es256(1);
    let harness = passkeys_over(|inner| {
        Arc::new(Racing {
            inner,
            raced: AtomicBool::new(false),
        })
    })
    .await;
    let (subject, session) = person(&harness, "Ada").await;
    register(&harness, &session, &authenticator, |_| {})
        .await
        .unwrap();

    // The other assertion moves the counter from 0 to 1 once this one has read 0.
    assert_eq!(
        sign_in(&harness, &authenticator, &subject, 1, |_| {}).await,
        Err(PasskeyError::Refused(Refusal::SignCount))
    );
    assert!(
        sign_in(&harness, &authenticator, &subject, 2, |_| {})
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn one_source_starts_sixty_sign_ins_in_five_minutes_and_no_more() {
    let harness = harness().await;
    for _ in 0..60 {
        assert!(harness.passkeys.begin_sign_in(here(), NOW).await.is_ok());
    }

    assert_eq!(
        harness.passkeys.begin_sign_in(here(), NOW + 299).await,
        Err(PasskeyError::TooManyRequests { window: 300 })
    );
    assert!(
        harness
            .passkeys
            .begin_sign_in(common::source("192.0.2.8"), NOW + 299)
            .await
            .is_ok()
    );
    assert!(
        harness
            .passkeys
            .begin_sign_in(here(), NOW + 300)
            .await
            .is_ok()
    );
}

/// The statement {"alg": `algorithm`, "sig": `signature`} and the entries of `more`, in CBOR, of
/// which there are `more_entries`.
#[cfg(test)]
fn packed_statement(algorithm: u8, signature: &[u8], more: &[u8], more_entries: u8) -> Vec<u8> {
    let mut statement = vec![0xa2 + more_entries, 0x63];
    statement.extend(b"alg");
    statement.push(algorithm);
    statement.push(0x63);
    statement.extend(b"sig");
    statement.extend([0x58, u8::try_from(signature.len()).unwrap()]);
    statement.extend(signature);
    statement.extend(more);
    statement
}

/// What makes an attestation statement of a registration.
#[cfg(test)]
type Statement<'a> = &'a dyn Fn(&Ceremony) -> Vec<u8>;

/// The signature `signer` makes of the registration `ceremony` of `authenticator`.
#[cfg(test)]
fn attesting(
    ceremony: &Ceremony,
    authenticator: &Authenticator,
    signer: &Authenticator,
) -> Vec<u8> {
    let signed = [
        ceremony.authenticator_data(authenticator).as_slice(),
        digest(&SHA256, &ceremony.client_data()).as_ref(),
    ]
    .concat();
    signer.sign(&signed)
}

#[tokio::test]
async fn a_packed_attestation_is_taken_only_as_the_passkeys_own_signature() {
    // COSE algorithms -7, ES256, and -8, EdDSA, in CBOR.
    let (es256, eddsa) = (0x26, 0x27);
    for (authenticator, own, other) in [
        (Authenticator::es256(1), es256, eddsa),
        (Authenticator::ed25519(2), eddsa, es256),
    ] {
        let harness = harness().await;
        let (_, session) = person(&harness, "Ada").await;
        let stranger = Authenticator::es256(9);
        // "x5c": [h'00'], which makes the attestation a certificate's.
        let x5c = [0x63, b'x', b'5', b'c', 0x81, 0x41, 0x00];
        let refused: [Statement<'_>; 5] = [
            &|c| packed_statement(other, &attesting(c, &authenticator, &authenticator), &[], 0),
            &|c| packed_statement(own, &attesting(c, &authenticator, &stranger), &[], 0),
            &|c| packed_statement(own, &attesting(c, &authenticator, &authenticator), &x5c, 1),
            &|c| {
                let another = Ceremony {
                    sign_count: 7,
                    ..c.clone()
                };
                let signature = attesting(&another, &authenticator, &authenticator);
                packed_statement(own, &signature, &[], 0)
            },
            // {"sig": h'00'}, which names no algorithm.
            &|_| vec![0xa1, 0x63, b's', b'i', b'g', 0x41, 0x00],
        ];
        for (index, statement) in refused.iter().enumerate() {
            assert_eq!(
                register(&harness, &session, &authenticator, |c| {
                    c.format = "packed";
                    c.statement = statement(c);
                })
                .await,
                Err(PasskeyError::Refused(Refusal::Attestation)),
                "{index}"
            );
        }
        // The control: its own key's signature under its own algorithm.
        register(&harness, &session, &authenticator, |c| {
            c.format = "packed";
            let signature = attesting(c, &authenticator, &authenticator);
            c.statement = packed_statement(own, &signature, &[], 0);
        })
        .await
        .unwrap();
    }
}

/// How long after a sign-in its session changes what its person signs in with, in seconds.
const RECENT: i64 = 600;

#[tokio::test]
async fn a_person_lists_and_renames_their_own_passkeys_alone() {
    let harness = harness().await;
    let (_, ada) = person(&harness, "Ada").await;
    let (_, grace) = person(&harness, "Grace").await;
    let first = register(&harness, &ada, &Authenticator::es256(2), |_| {})
        .await
        .unwrap();
    let second = register(&harness, &ada, &Authenticator::es256(3), |_| {})
        .await
        .unwrap();
    let hers = register(&harness, &grace, &Authenticator::es256(1), |_| {})
        .await
        .unwrap();
    let names = |session: String| {
        let passkeys = &harness.passkeys;
        async move {
            passkeys
                .list(&session, NOW)
                .await
                .unwrap()
                .into_iter()
                .map(|credential| (credential.id, credential.name.as_str().to_owned()))
                .collect::<Vec<_>>()
        }
    };
    let laptop: PasskeyName = "Laptop".parse().unwrap();

    // Renaming takes an old session too.
    harness
        .passkeys
        .rename(&ada, &second, &laptop, NOW + RECENT + 1)
        .await
        .unwrap();

    assert_eq!(
        names(ada.clone()).await,
        [(first, String::new()), (second, "Laptop".to_owned())]
    );
    for session in [&ada, "nobody's"] {
        let refused = harness.passkeys.rename(session, &hers, &laptop, NOW).await;
        assert!(refused.is_err(), "{session}");
        let refused = harness.passkeys.delete(session, &hers, NOW).await;
        assert!(refused.is_err(), "{session}");
    }
    assert_eq!(names(grace).await, [(hers, String::new())]);
    assert_eq!(
        harness.passkeys.list("nobody's", NOW).await,
        Err(PasskeyError::NotSignedIn)
    );
}

#[tokio::test]
async fn deleting_a_passkey_ends_the_sessions_signed_in_with_it_alone() {
    let harness = harness().await;
    let (subject, session) = person(&harness, "Ada").await;
    let (lost, kept) = (Authenticator::es256(1), Authenticator::es256(2));
    let id = register(&harness, &session, &lost, |_| {}).await.unwrap();
    register(&harness, &session, &kept, |_| {}).await.unwrap();
    let by_lost = sign_in(&harness, &lost, &subject, 1, |_| {}).await.unwrap();
    let by_kept = sign_in(&harness, &kept, &subject, 1, |_| {}).await.unwrap();

    harness
        .passkeys
        .delete(&session, &id, NOW + 1)
        .await
        .unwrap();

    let signed_in = |token: String| {
        let accounts = &harness.accounts;
        async move { accounts.signed_in(&token, NOW + 2).await.unwrap().is_some() }
    };
    assert!(!signed_in(by_lost).await);
    // The controls: the session of the other passkey, and the one the invitation started.
    assert!(signed_in(by_kept).await);
    assert!(signed_in(session.clone()).await);
    assert_eq!(
        sign_in(&harness, &lost, &subject, 2, |_| {}).await,
        Err(PasskeyError::UnknownCredential)
    );
    assert_eq!(
        harness.passkeys.delete(&session, &id, NOW + 1).await,
        Err(PasskeyError::UnknownCredential)
    );
}

#[tokio::test]
async fn the_last_passkey_is_deleted_only_while_a_recovery_code_is_unused() {
    let harness = harness().await;
    let admin = &harness.admin;
    // The admin's one recovery code signed them in, so none is left.
    let first = register(&harness, admin, &Authenticator::es256(1), |_| {})
        .await
        .unwrap();
    assert_eq!(
        harness.passkeys.delete(admin, &first, NOW).await,
        Err(PasskeyError::LastPasskey)
    );
    let second = register(&harness, admin, &Authenticator::es256(2), |_| {})
        .await
        .unwrap();
    harness.passkeys.delete(admin, &first, NOW).await.unwrap();
    assert_eq!(
        harness.passkeys.delete(admin, &second, NOW).await,
        Err(PasskeyError::LastPasskey)
    );

    harness
        .accounts
        .replace_recovery_codes(admin, NOW)
        .await
        .unwrap();

    harness.passkeys.delete(admin, &second, NOW).await.unwrap();
    assert_eq!(harness.passkeys.list(admin, NOW).await, Ok(vec![]));
}

#[tokio::test]
async fn a_registration_starts_and_a_passkey_is_deleted_only_within_ten_minutes_of_signing_in() {
    let harness = harness().await;
    let (_, session) = person(&harness, "Ada").await;
    let id = register(&harness, &session, &Authenticator::es256(1), |_| {})
        .await
        .unwrap();
    let passkeys = &harness.passkeys;

    let late = NOW + RECENT + 1;
    assert_eq!(
        passkeys.begin_registration(&session, late).await,
        Err(PasskeyError::NotRecent)
    );
    assert_eq!(
        passkeys.delete(&session, &id, late).await,
        Err(PasskeyError::NotRecent)
    );
    // The controls, each at the last second it is taken; a registration started then is finished
    // while its ceremony lasts and its session does.
    passkeys.delete(&session, &id, NOW + RECENT).await.unwrap();
    let options = passkeys
        .begin_registration(&session, NOW + RECENT)
        .await
        .unwrap();
    let response =
        Ceremony::registration(&options.challenge).make_registration(&Authenticator::es256(2));
    let name = PasskeyName::default();
    passkeys
        .finish_registration(&session, &response, &name, late)
        .await
        .unwrap();

    let options = passkeys
        .begin_registration(&session, NOW + RECENT)
        .await
        .unwrap();
    let response =
        Ceremony::registration(&options.challenge).make_registration(&Authenticator::es256(3));
    harness.accounts.sign_out(&session).await.unwrap();
    assert_eq!(
        passkeys
            .finish_registration(&session, &response, &name, late)
            .await,
        Err(PasskeyError::NotSignedIn)
    );
}
