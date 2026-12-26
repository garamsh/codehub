//! The job secrets' sealer of a key held in a local file (ADR 0111): AES-256-GCM with a random
//! nonce per value, the repository and the secret's name as its associated data, so that a
//! sealed value moved to another row does not open there.

use std::path::Path;

use app::domain::checks::secret::{Sealed, SecretName, SecretValue};
use app::domain::organisation::repository::RepositoryId;
use app::port::driven::checks::secret_sealer::{SealerError, SecretSealer};
use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

/// The first byte of a value this sealer seals, which names its form: AES-256-GCM under a key
/// file, the nonce, then the ciphertext and its tag.
const FORM: u8 = 1;

/// The key's length in bytes.
const KEY_BYTES: usize = 32;

/// Seals with a 256-bit key read from a file holding its standard base64 form, such as
/// `openssl rand -base64 32` writes.
pub struct FileKeySecretSealer {
    key: LessSafeKey,
}

impl FileKeySecretSealer {
    /// The sealer of the key in the file at `path`.
    ///
    /// # Errors
    ///
    /// A description, which holds none of the file's content, where the file cannot be read or
    /// does not hold the base64 form of 32 bytes.
    pub fn read(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|error| format!("the secrets' key file {}: {error}", path.display()))?;
        Self::from_text(&text).map_err(|error| format!("{}: {error}", path.display()))
    }

    /// The sealer of the key whose standard base64 form is `text`, around which white space is
    /// ignored.
    ///
    /// # Errors
    ///
    /// A description, which holds none of `text`, where it is not the base64 form of 32 bytes.
    pub fn from_text(text: &str) -> Result<Self, String> {
        let bytes = STANDARD
            .decode(text.trim())
            .ok()
            .filter(|bytes| bytes.len() == KEY_BYTES)
            .ok_or_else(|| "the secrets' key is not the base64 form of 32 bytes".to_owned())?;
        let key = UnboundKey::new(&AES_256_GCM, &bytes)
            .map_err(|_| "the secrets' key is not an AES-256 key".to_owned())?;
        Ok(Self {
            key: LessSafeKey::new(key),
        })
    }
}

/// The associated data of `repository`'s secret `name`.
fn associated(repository: RepositoryId, name: &SecretName) -> Vec<u8> {
    let mut data = repository.value().to_be_bytes().to_vec();
    data.extend_from_slice(name.as_str().as_bytes());
    data
}

#[async_trait::async_trait]
impl SecretSealer for FileKeySecretSealer {
    async fn seal(
        &self,
        repository: RepositoryId,
        name: &SecretName,
        value: &SecretValue,
    ) -> Result<Sealed, SealerError> {
        let mut nonce = [0_u8; NONCE_LEN];
        aws_lc_rs::rand::fill(&mut nonce)
            .map_err(|_| SealerError::Unavailable("no random bytes for a nonce".to_owned()))?;
        let mut in_out = value.expose().as_bytes().to_vec();
        self.key
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(associated(repository, name)),
                &mut in_out,
            )
            .map_err(|_| SealerError::Unavailable("AES-256-GCM refused to seal".to_owned()))?;
        let mut sealed = Vec::with_capacity(1 + NONCE_LEN + in_out.len());
        sealed.push(FORM);
        sealed.extend_from_slice(&nonce);
        sealed.extend_from_slice(&in_out);
        Ok(Sealed::new(sealed))
    }

    async fn open(
        &self,
        repository: RepositoryId,
        name: &SecretName,
        sealed: &Sealed,
    ) -> Result<SecretValue, SealerError> {
        let Some((&FORM, rest)) = sealed.bytes().split_first() else {
            return Err(SealerError::Unopened);
        };
        let nonce = rest
            .get(..NONCE_LEN)
            .and_then(|nonce| <[u8; NONCE_LEN]>::try_from(nonce).ok())
            .ok_or(SealerError::Unopened)?;
        let mut in_out = rest.get(NONCE_LEN..).ok_or(SealerError::Unopened)?.to_vec();
        let clear = self
            .key
            .open_in_place(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(associated(repository, name)),
                &mut in_out,
            )
            .map_err(|_| SealerError::Unopened)?;
        let text = String::from_utf8(clear.to_vec()).map_err(|_| SealerError::Unopened)?;
        SecretValue::new(text).map_err(|_| SealerError::Unopened)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";
    const OTHER_KEY: &str = "Hx4dHBsaGRgXFhUUExIREA8ODQwLCgkIBwYFBAMCAQA=";

    fn name(text: &str) -> SecretName {
        text.parse().unwrap()
    }

    fn value(text: &str) -> SecretValue {
        SecretValue::new(text.to_owned()).unwrap()
    }

    #[tokio::test]
    async fn a_sealed_value_opens_for_its_repository_and_name_and_holds_no_clear_text() {
        let sealer = FileKeySecretSealer::from_text(&format!("{KEY}\n")).unwrap();
        let repository = RepositoryId::new(7);
        let sealed = sealer
            .seal(repository, &name("NPM_TOKEN"), &value("npm-value"))
            .await
            .unwrap();
        assert!(
            !sealed
                .bytes()
                .windows(9)
                .any(|window| window == b"npm-value")
        );
        assert_eq!(
            sealer.open(repository, &name("NPM_TOKEN"), &sealed).await,
            Ok(value("npm-value"))
        );
        // Two seals of one value differ, since each takes a nonce of its own.
        let again = sealer
            .seal(repository, &name("NPM_TOKEN"), &value("npm-value"))
            .await
            .unwrap();
        assert_ne!(again, sealed);
    }

    #[tokio::test]
    async fn a_sealed_value_does_not_open_for_another_row_or_under_another_key() {
        let sealer = FileKeySecretSealer::from_text(KEY).unwrap();
        let repository = RepositoryId::new(7);
        let sealed = sealer
            .seal(repository, &name("NPM_TOKEN"), &value("npm-value"))
            .await
            .unwrap();
        let other = FileKeySecretSealer::from_text(OTHER_KEY).unwrap();
        for (opener, repository, secret) in [
            (&sealer, RepositoryId::new(8), "NPM_TOKEN"),
            (&sealer, repository, "OTHER"),
            (&other, repository, "NPM_TOKEN"),
        ] {
            assert_eq!(
                opener.open(repository, &name(secret), &sealed).await,
                Err(SealerError::Unopened)
            );
        }
        let mut changed = sealed.bytes().to_vec();
        if let Some(last) = changed.last_mut() {
            *last ^= 1;
        }
        assert_eq!(
            sealer
                .open(repository, &name("NPM_TOKEN"), &Sealed::new(changed))
                .await,
            Err(SealerError::Unopened)
        );
        // The control: the row it was sealed for opens it.
        assert!(
            sealer
                .open(repository, &name("NPM_TOKEN"), &sealed)
                .await
                .is_ok()
        );
    }

    #[test]
    fn a_key_is_the_base64_form_of_32_bytes() {
        assert!(FileKeySecretSealer::from_text(KEY).is_ok());
        for bad in ["", "not base64!", "AAECAwQFBgcICQoLDA0ODw=="] {
            let error = FileKeySecretSealer::from_text(bad).err().unwrap();
            assert!(!error.contains(bad) || bad.is_empty(), "{error}");
        }
    }
}
