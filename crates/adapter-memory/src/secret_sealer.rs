use app::domain::checks::secret::{Sealed, SecretName, SecretValue};
use app::domain::organisation::repository::RepositoryId;
use app::port::driven::checks::secret_sealer::{SealerError, SecretSealer};

/// A sealer for tests: it keeps the value behind the repository and name it was sealed for, with
/// every byte inverted so that a test reading the store does not find the value in clear, and
/// opens it only for that repository and name. It protects nothing.
#[derive(Default)]
pub struct MemorySecretSealer;

/// What a value sealed for `repository`'s secret `name` starts with.
fn binding(repository: RepositoryId, name: &SecretName) -> Vec<u8> {
    let mut bound = repository.value().to_be_bytes().to_vec();
    bound.extend_from_slice(name.as_str().as_bytes());
    bound.push(0);
    bound
}

#[async_trait::async_trait]
impl SecretSealer for MemorySecretSealer {
    async fn seal(
        &self,
        repository: RepositoryId,
        name: &SecretName,
        value: &SecretValue,
    ) -> Result<Sealed, SealerError> {
        let mut sealed = binding(repository, name);
        sealed.extend(value.expose().bytes().map(|byte| !byte));
        Ok(Sealed::new(sealed))
    }

    async fn open(
        &self,
        repository: RepositoryId,
        name: &SecretName,
        sealed: &Sealed,
    ) -> Result<SecretValue, SealerError> {
        let rest = sealed
            .bytes()
            .strip_prefix(binding(repository, name).as_slice())
            .ok_or(SealerError::Unopened)?;
        let text = String::from_utf8(rest.iter().map(|byte| !byte).collect())
            .map_err(|_| SealerError::Unopened)?;
        SecretValue::new(text).map_err(|_| SealerError::Unopened)
    }
}
