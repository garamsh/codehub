//! The replicas' logs, taken where `--logs` names a folder: each replica's lines go to a file of
//! its own with tokens and signed URLs cut out, and the statuses of their requests and the causes
//! of their server errors are counted.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use serde::Serialize;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};

use crate::Failure;

/// What replaces a secret.
const REMOVED: &str = "[removed]";

/// The length from which a word holding a digit is taken for an identifier in a cause.
const IDENTIFIER: usize = 8;

/// `text` with what would let a reader act as someone cut out: a JWT, and everything from the
/// first `X-Amz-` parameter of a signed URL to its end.
pub fn redact(text: &str) -> String {
    let mut kept = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = [rest.find("eyJ"), rest.find("X-Amz-")]
        .into_iter()
        .flatten()
        .min()
    {
        let (before, secret) = rest.split_at(at);
        kept.push_str(before);
        kept.push_str(REMOVED);
        let end = secret
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '\\' | ')' | '<'))
            .unwrap_or(secret.len());
        rest = secret.split_at(end).1;
    }
    kept.push_str(rest);
    kept
}

/// `cause` with its identifiers replaced by `*`, so that the same failure of two requests has one
/// name.
fn name_of(cause: &str) -> String {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    let mut name = String::new();
    for piece in cause.split_inclusive(|c| !word(c)) {
        let (body, end) = match piece.char_indices().next_back() {
            Some((at, last)) if !word(last) => piece.split_at(at),
            _ => (piece, ""),
        };
        if body.len() >= IDENTIFIER && body.bytes().any(|byte| byte.is_ascii_digit()) {
            name.push('*');
        } else {
            name.push_str(body);
        }
        name.push_str(end);
    }
    name
}

/// Requests answered with one status.
#[derive(Serialize)]
pub struct Answered {
    status: u16,
    requests: u64,
}

/// Server errors of one status and cause.
#[derive(Serialize)]
pub struct Caused {
    status: u16,
    cause: String,
    errors: u64,
}

/// What the replicas logged over a period.
#[derive(Serialize)]
pub struct Logged {
    statuses: Vec<Answered>,
    causes: Vec<Caused>,
}

impl Logged {
    /// The lines a report prints.
    pub fn lines(&self) -> String {
        let statuses: Vec<String> = self
            .statuses
            .iter()
            .map(|answered| format!("{}: {}", answered.status, answered.requests))
            .collect();
        let mut text = format!(
            "  server log, requests by status: {}\n",
            statuses.join(", ")
        );
        for caused in &self.causes {
            text.push_str(&format!(
                "  server log, {} of status {}: {}\n",
                caused.errors, caused.status, caused.cause
            ));
        }
        text
    }
}

#[derive(Default)]
struct Counts {
    statuses: BTreeMap<u16, u64>,
    causes: BTreeMap<(u16, String), u64>,
}

impl Counts {
    /// Counts `line`, one of the server's JSON log lines; any other line counts as nothing.
    fn add(&mut self, line: &str) {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            return;
        };
        let text = |name: &str| value.get("fields")?.get(name)?.as_str();
        let Some(status) = value
            .get("fields")
            .and_then(|fields| fields.get("status"))
            .and_then(serde_json::Value::as_u64)
            .and_then(|status| u16::try_from(status).ok())
        else {
            return;
        };
        match text("message") {
            Some("request") => *self.statuses.entry(status).or_default() += 1,
            Some("the request failed") => {
                let cause = name_of(text("cause").unwrap_or_default());
                *self.causes.entry((status, cause)).or_default() += 1;
            }
            _ => {}
        }
    }
}

/// The counts the replicas' lines are added to.
#[derive(Clone, Default)]
pub struct Tally(Arc<Mutex<Counts>>);

impl Tally {
    /// What was counted since the last call.
    pub fn take(&self) -> Logged {
        let counts = std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner));
        Logged {
            statuses: counts
                .statuses
                .into_iter()
                .map(|(status, requests)| Answered { status, requests })
                .collect(),
            causes: counts
                .causes
                .into_iter()
                .map(|((status, cause), errors)| Caused {
                    status,
                    cause,
                    errors,
                })
                .collect(),
        }
    }
}

/// The file one replica's lines go to.
#[derive(Clone)]
pub struct Sink {
    file: Arc<Mutex<File>>,
    tally: Tally,
}

impl Sink {
    /// Creates the file at `path`, emptying one that is there, for lines counted in `tally`.
    ///
    /// # Errors
    ///
    /// Fails where the file cannot be created.
    pub fn create(path: &Path, tally: Tally) -> Result<Self, Failure> {
        Ok(Self {
            file: Arc::new(Mutex::new(File::create(path)?)),
            tally,
        })
    }

    /// Takes `line`: counts it and writes it redacted.
    fn take(&self, line: &str) -> std::io::Result<()> {
        let line = redact(line);
        self.tally
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .add(&line);
        self.file
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .write_all(format!("{line}\n").as_bytes())
    }
}

/// Reads `pipe` to its end, so that its writer never blocks, giving each line to `sink` where
/// there is one.
pub fn drain(pipe: impl AsyncRead + Unpin + Send + 'static, mut sink: Option<Sink>) {
    let mut lines = BufReader::new(pipe).split(b'\n');
    tokio::spawn(async move {
        while let Ok(Some(line)) = lines.next_segment().await {
            if let Some(open) = &sink
                && let Err(error) = open.take(&String::from_utf8_lossy(&line))
            {
                eprintln!("loadtest: a replica's log is no longer written: {error}");
                sink = None;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cuts_tokens_and_signed_urls_out_of_a_line() {
        let line = r#"{"cause":"for url (http://s3/b/k?X-Amz-Credential=a&X-Amz-Signature=f00) Bearer eyJhbGci.eyJzdWIi.c2ln","status":500}"#;
        assert_eq!(
            redact(line),
            r#"{"cause":"for url (http://s3/b/k?[removed]) Bearer [removed]","status":500}"#
        );
        // The control: a line with neither is kept as it is.
        assert_eq!(redact("the pool timed out"), "the pool timed out");
    }

    #[test]
    fn names_a_cause_without_its_identifiers() {
        assert_eq!(
            name_of("no object 3f9a0c1d2e of draft seed-99000 in 127.0.0.1: timed out"),
            "no object * of draft * in 127.0.0.1: timed out"
        );
    }

    #[test]
    fn counts_requests_by_status_and_server_errors_by_cause_and_starts_again_when_taken() {
        let tally = Tally::default();
        for line in [
            r#"{"fields":{"message":"request","status":200}}"#,
            r#"{"fields":{"message":"request","status":500}}"#,
            r#"{"fields":{"message":"request","status":500}}"#,
            r#"{"fields":{"message":"the request failed","status":500,"cause":"pool timed out"}}"#,
            r#"{"fields":{"message":"the request failed","status":500,"cause":"pool timed out"}}"#,
            "codehub: not a JSON line",
        ] {
            tally.0.lock().unwrap().add(line);
        }
        assert_eq!(
            tally.take().lines(),
            "  server log, requests by status: 200: 1, 500: 2\n  server log, 2 of status 500: pool timed out\n"
        );
        assert_eq!(tally.take().lines(), "  server log, requests by status: \n");
    }
}
