//! Seals job secrets under an OpenBao Transit key (ADR 0111), over the Transit session the
//! signer logs in with (ADR 0068), so that the key never enters codehub's processes. What Transit
//! encrypts is the repository and the secret's name ahead of the value, and opening checks them,
//! so that a sealed value moved to another row does not open there.

use std::sync::Arc;

use app::domain::checks::secret::{Sealed, SecretName, SecretValue};
use app::domain::organisation::repository::RepositoryId;
use app::port::driven::checks::secret_sealer::{SealerError, SecretSealer};
use jwt_signer::Transit;

/// The first byte of a value this sealer seals, which names its form: Transit's ciphertext, as
/// text, after it.
const FORM: u8 = 2;

/// Seals with the Transit key of one name.
pub struct TransitSecretSealer {
    transit: Arc<Transit>,
    key: String,
}

impl TransitSecretSealer {
    /// The sealer of the Transit key `key`, over the session `transit`.
    pub fn new(transit: Arc<Transit>, key: impl Into<String>) -> Self {
        Self {
            transit,
            key: key.into(),
        }
    }
}

/// What the plaintext of `repository`'s secret `name` starts with: the repository's id, the
/// name's length and the name.
fn binding(repository: RepositoryId, name: &SecretName) -> Vec<u8> {
    let name = name.as_str().as_bytes();
    let mut bound = repository.value().to_be_bytes().to_vec();
    // A name is at most 128 bytes, so its length is one byte.
    bound.push(u8::try_from(name.len()).unwrap_or(u8::MAX));
    bound.extend_from_slice(name);
    bound
}

#[async_trait::async_trait]
impl SecretSealer for TransitSecretSealer {
    async fn seal(
        &self,
        repository: RepositoryId,
        name: &SecretName,
        value: &SecretValue,
    ) -> Result<Sealed, SealerError> {
        let mut plaintext = binding(repository, name);
        plaintext.extend_from_slice(value.expose().as_bytes());
        let ciphertext = self
            .transit
            .encrypt(&self.key, &plaintext)
            .await
            .map_err(|error| SealerError::Unavailable(error.to_string()))?;
        let mut sealed = vec![FORM];
        sealed.extend_from_slice(ciphertext.as_bytes());
        Ok(Sealed::new(sealed))
    }

    async fn open(
        &self,
        repository: RepositoryId,
        name: &SecretName,
        sealed: &Sealed,
    ) -> Result<SecretValue, SealerError> {
        let Some((&FORM, ciphertext)) = sealed.bytes().split_first() else {
            return Err(SealerError::Unopened);
        };
        let ciphertext = std::str::from_utf8(ciphertext).map_err(|_| SealerError::Unopened)?;
        let plaintext = self
            .transit
            .decrypt(&self.key, ciphertext)
            .await
            .map_err(|error| SealerError::Unavailable(error.to_string()))?;
        let value = plaintext
            .strip_prefix(binding(repository, name).as_slice())
            .ok_or(SealerError::Unopened)?;
        let text = String::from_utf8(value.to_vec()).map_err(|_| SealerError::Unopened)?;
        SecretValue::new(text).map_err(|_| SealerError::Unopened)
    }
}
