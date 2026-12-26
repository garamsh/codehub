//! Where the runner gets the bearer token it sends to the server.

use std::fmt;
use std::path::PathBuf;

/// Why no token could be obtained.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct TokenError(pub String);

impl fmt::Display for TokenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for TokenError {}

/// Where a token comes from.
pub enum TokenSource {
    /// A file whose first line is the token, read again before each request.
    File(PathBuf),
    /// No token: the X.509-SVID the connection presents names the runner (ADR 0093).
    Svid,
}

impl TokenSource {
    /// A token to send now, none where the connection's SVID stands for one.
    ///
    /// # Errors
    ///
    /// A [`TokenError`] where the file cannot be read or holds no token.
    pub async fn token(&self) -> Result<Option<String>, TokenError> {
        match self {
            Self::File(path) => {
                let text = tokio::fs::read_to_string(path).await.map_err(|error| {
                    TokenError(format!(
                        "the token file {} is unreadable: {error}",
                        path.display()
                    ))
                })?;
                let token = text.lines().next().unwrap_or("").trim();
                if token.is_empty() {
                    return Err(TokenError(format!(
                        "the token file {} is empty",
                        path.display()
                    )));
                }
                Ok(Some(token.to_owned()))
            }
            Self::Svid => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_file_is_read_again_each_time() {
        let dir = std::env::temp_dir().join(format!("runner-token-{}", std::process::id()));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let path = dir.join("token");
        let source = TokenSource::File(path.clone());
        assert!(source.token().await.is_err());
        tokio::fs::write(&path, "one\n").await.unwrap();
        assert_eq!(source.token().await.unwrap().as_deref(), Some("one"));
        tokio::fs::write(&path, "two\n").await.unwrap();
        assert_eq!(source.token().await.unwrap().as_deref(), Some("two"));
        tokio::fs::write(&path, "\n").await.unwrap();
        assert!(source.token().await.is_err());
        tokio::fs::remove_dir_all(&dir).await.unwrap();
    }
}
