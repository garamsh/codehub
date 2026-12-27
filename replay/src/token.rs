//! Where the replay takes its access token from: a file someone keeps fresh, or the login of
//! `ch`.

use std::path::PathBuf;

use ch::state::StateFile;
use tokio::process::Command;

use crate::Stop;

/// A source of access tokens, read anew before each use.
pub enum Token {
    /// A file holding the token alone.
    File(PathBuf),
    /// The login of `ch login`, which only `ch` renews: a refresh token may be good for one use.
    Ch {
        /// The `ch` to run.
        program: PathBuf,
        /// Its state file.
        state: PathBuf,
    },
}

impl Token {
    /// The token as it is now.
    ///
    /// # Errors
    ///
    /// Fails where the file cannot be read, `ch` fails or it holds no login.
    pub async fn read(&self) -> Result<String, Stop> {
        match self {
            Self::File(path) => Ok(std::fs::read_to_string(path)?.trim().to_owned()),
            Self::Ch { program, state } => {
                // `ch` renews a due token before any verb; a token source of its own in the
                // environment would have it leave the login alone.
                let output = Command::new(program)
                    .arg("refs")
                    .env_remove("CH_TOKEN_FILE")
                    .env_remove("CH_TOKEN_ENV")
                    .output()
                    .await?;
                if !output.status.success() {
                    return Err(Stop::Unavailable(format!(
                        "ch refs: {}",
                        String::from_utf8_lossy(&output.stderr).trim()
                    )));
                }
                StateFile::at(state.clone())
                    .require()
                    .map_err(|failure| Stop::Failed(failure.to_string()))?
                    .token
                    .ok_or_else(|| Stop::Failed("ch holds no token; run `ch login`".to_owned()))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    #[tokio::test]
    async fn has_ch_renew_before_reading_its_login() {
        let directory = std::env::temp_dir().join(format!("replay-ch-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let state = directory.join("state.json");
        std::fs::write(&state, r#"{"server":"http://x","token":"old"}"#).unwrap();
        let program = directory.join("ch");
        let renewed = r#"{"server":"http://x","token":"renewed"}"#;
        std::fs::write(
            &program,
            format!("#!/bin/sh\necho '{renewed}' > '{}'\n", state.display()),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let token = Token::Ch { program, state }.read().await.unwrap();
        std::fs::remove_dir_all(&directory).unwrap();
        assert_eq!(token, "renewed");
    }
}
