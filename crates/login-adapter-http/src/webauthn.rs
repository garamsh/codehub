//! The JSON the passkey script and the module exchange: the options of `navigator.credentials`
//! (WebAuthn Level 3, sections 5.4 and 5.5) with every byte string written in base64url without
//! padding, and the browser's responses read back the same way.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use login::domain::passkey::ceremony::{AssertionResponse, RegistrationResponse};
use login::domain::passkey::credential::CredentialId;
use login::port::driving::passkey::ceremonies::{CreationOptions, RequestOptions};
use serde_json::{Value, json};

/// The largest request a ceremony's response is read from: an attestation object is at most
/// 16 KiB, as its reader takes, and base64url grows it by a third.
pub(crate) const RESPONSE_LIMIT: usize = 32 * 1024;

/// `bytes` in base64url without padding.
pub(crate) fn text(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// What the script passes to `navigator.credentials.create()`.
pub(crate) fn creation(options: &CreationOptions) -> Value {
    let algorithms: Vec<Value> = options
        .algorithms
        .iter()
        .map(|algorithm| json!({ "type": "public-key", "alg": algorithm }))
        .collect();
    let exclude: Vec<Value> = options
        .exclude
        .iter()
        .map(|id| json!({ "type": "public-key", "id": text(id.as_bytes()) }))
        .collect();
    json!({
        "publicKey": {
            "challenge": text(options.challenge.as_bytes()),
            "rp": { "id": options.rp_id, "name": options.rp_id },
            "user": {
                "id": text(&options.user_id),
                "name": options.user_name.as_str(),
                "displayName": options.user_name.as_str(),
            },
            "pubKeyCredParams": algorithms,
            "excludeCredentials": exclude,
            "authenticatorSelection": {
                "residentKey": "required",
                "requireResidentKey": true,
                "userVerification": "required",
            },
            "attestation": "none",
            "timeout": u64::from(options.timeout) * 1_000,
        }
    })
}

/// What the script passes to `navigator.credentials.get()`.
pub(crate) fn request(options: &RequestOptions) -> Value {
    json!({
        "publicKey": {
            "challenge": text(options.challenge.as_bytes()),
            "rpId": options.rp_id,
            "userVerification": "required",
            "timeout": u64::from(options.timeout) * 1_000,
        }
    })
}

/// Why a response the script sent could not be read.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Unreadable;

/// The base64url bytes of the member `name` of `body`.
fn member(body: &Value, name: &str) -> Result<Vec<u8>, Unreadable> {
    body.get(name)
        .and_then(Value::as_str)
        .and_then(|written| URL_SAFE_NO_PAD.decode(written).ok())
        .ok_or(Unreadable)
}

/// The credential id [`text`] wrote as `written`.
pub(crate) fn credential_id(written: &str) -> Option<CredentialId> {
    CredentialId::try_from(URL_SAFE_NO_PAD.decode(written).ok()?).ok()
}

/// The text of the member `name` of `body`, empty where it is absent.
pub(crate) fn text_member<'a>(body: &'a Value, name: &str) -> Result<&'a str, Unreadable> {
    match body.get(name) {
        None => Ok(""),
        Some(value) => value.as_str().ok_or(Unreadable),
    }
}

/// The registration response of `body`: `clientDataJSON`, `attestationObject` and `transports`.
pub(crate) fn registration(body: &Value) -> Result<RegistrationResponse, Unreadable> {
    let transports = match body.get("transports") {
        None => Vec::new(),
        Some(Value::Array(transports)) => transports
            .iter()
            .map(|transport| transport.as_str().map(str::to_owned).ok_or(Unreadable))
            .collect::<Result<_, _>>()?,
        Some(_) => return Err(Unreadable),
    };
    Ok(RegistrationResponse {
        client_data_json: member(body, "clientDataJSON")?,
        attestation_object: member(body, "attestationObject")?,
        transports,
    })
}

/// The assertion response of `body`: `rawId`, `clientDataJSON`, `authenticatorData`,
/// `signature` and `userHandle`, which may be `null`.
pub(crate) fn assertion(body: &Value) -> Result<AssertionResponse, Unreadable> {
    let user_handle = match body.get("userHandle") {
        None | Some(Value::Null) => None,
        Some(_) => Some(member(body, "userHandle")?),
    };
    Ok(AssertionResponse {
        credential_id: member(body, "rawId")?,
        client_data_json: member(body, "clientDataJSON")?,
        authenticator_data: member(body, "authenticatorData")?,
        signature: member(body, "signature")?,
        user_handle,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_an_assertion_with_or_without_a_user_handle() {
        let body = json!({
            "rawId": "AQI",
            "clientDataJSON": "e30",
            "authenticatorData": "AA",
            "signature": "_w",
            "userHandle": null,
        });
        let read = assertion(&body).unwrap();
        assert_eq!(read.credential_id, vec![1, 2]);
        assert_eq!(read.client_data_json, b"{}".to_vec());
        assert_eq!(read.signature, vec![0xff]);
        assert_eq!(read.user_handle, None);

        let mut with_handle = body;
        with_handle["userHandle"] = json!("Bw");
        assert_eq!(assertion(&with_handle).unwrap().user_handle, Some(vec![7]));
    }

    #[test]
    fn refuses_padding_standard_base64_and_a_missing_member() {
        let good = json!({ "clientDataJSON": "e30", "attestationObject": "oA" });
        assert!(registration(&good).is_ok());
        for (name, written) in [
            ("clientDataJSON", json!("e30=")),
            ("attestationObject", json!("+/8")),
            ("attestationObject", json!(5)),
        ] {
            let mut bad = good.clone();
            bad[name] = written;
            assert_eq!(registration(&bad), Err(Unreadable), "{bad}");
        }
        assert_eq!(
            registration(&json!({ "clientDataJSON": "e30" })),
            Err(Unreadable)
        );
        assert_eq!(
            registration(
                &json!({ "clientDataJSON": "e30", "attestationObject": "oA", "transports": ["usb", 1] })
            ),
            Err(Unreadable)
        );
    }
}
