//! What a caller may record in `.gitmodules` (ADR 0112): nothing whose submodule name, URL, path
//! or update setting `git fsck` disallows, and nothing Git cannot read as a config file.
//!
//! The content is read as `git_parse_source` in Git's `config.c` reads a config file held in
//! memory, and each `submodule.<name>.<key>` is checked as `fsck_gitmodules_fn` in `fsck.c` checks
//! it. The ADR names the errors of Git 2.56.1, whose checks live in `submodule-config.c`. The URL
//! rules are those of the two Gits compared, 2.43.0 and 2.56.1: a URL that Git 2.43.0 refuses and
//! 2.56.1 takes is refused too, so that a clone by either takes what is recorded; the values
//! 2.43.0 reads differ only in the spaces inside them, which change no verdict.
//!
//! `fsck` reports a `.gitmodules` it cannot read (`gitmodulesParse`) without calling it an error;
//! recording refuses it, naming the line it could not read.
//!
//! These rules hold what a caller records or changes, through [`crate::check_record`]; what an
//! imported repository already holds is kept as it is, and nothing applies them to it.

use crate::RecordError;

/// Checks the content of a `.gitmodules` a caller would record.
///
/// # Errors
///
/// The [`RecordError`] of the first entry that breaks a rule, else
/// [`RecordError::GitmodulesParse`] where Git cannot read the content.
pub(crate) fn check(content: &[u8]) -> Result<(), RecordError> {
    // Where `char` is signed, as on x86-64, `config_buf_fgetc` returns the byte 0xff as EOF and
    // Git stops reading there; where it is unsigned, Git reads on.
    if let Some(at) = content.iter().position(|byte| *byte == 0xff) {
        let before = content.get(..at).unwrap_or_default();
        let line = 1 + before.iter().filter(|byte| **byte == b'\n').count();
        return Err(RecordError::GitmodulesParse { line });
    }
    check_entries(content)
}

/// Reads `content` as `git_parse_source` does and checks each variable, its full name and its
/// value, `None` for a key without `=`, as it is read: Git checks those it read before it fails.
///
/// Git skips a UTF-8 byte order mark only where `char` is unsigned. Where it is signed, it
/// compares a negative byte with 0xef, so a file that starts with the mark fails to parse, as it
/// does here.
fn check_entries(content: &[u8]) -> Result<(), RecordError> {
    let mut source = Source {
        rest: content,
        eof: false,
        line: 1,
        ended_line: false,
    };
    let mut var = Vec::new();
    let mut base_len = 0;
    let mut comment = false;
    loop {
        let c = source.next();
        if c == b'\n' {
            if source.eof {
                return Ok(());
            }
            comment = false;
            continue;
        }
        if comment || is_space(c) {
            continue;
        }
        if c == b'#' || c == b';' {
            comment = true;
            continue;
        }
        if c == b'[' {
            var.clear();
            source.base_var(&mut var)?;
            if var.is_empty() {
                return Err(source.unreadable());
            }
            var.push(b'.');
            base_len = var.len();
            continue;
        }
        if !c.is_ascii_alphabetic() {
            return Err(source.unreadable());
        }
        var.truncate(base_len);
        var.push(c.to_ascii_lowercase());
        let value = source.value(&mut var)?;
        check_entry(&var, value.as_deref())?;
    }
}

/// The content left to read.
struct Source<'a> {
    rest: &'a [u8],
    /// The end has been read.
    eof: bool,
    /// The line, counted from 1, of the byte read last; the end is on the last line.
    line: usize,
    /// The byte read last was a newline, so the next starts a line.
    ended_line: bool,
}

impl Source<'_> {
    /// The next byte, `\r\n` read as `\n` and the end as `\n` (`get_next_char`).
    fn next(&mut self) -> u8 {
        if self.ended_line {
            self.line += 1;
            self.ended_line = false;
        }
        let Some((&c, rest)) = self.rest.split_first() else {
            self.eof = true;
            return b'\n';
        };
        self.rest = rest;
        if c == b'\r'
            && let Some((b'\n', rest)) = self.rest.split_first()
        {
            self.rest = rest;
        } else if c != b'\n' {
            return c;
        }
        self.ended_line = true;
        b'\n'
    }

    /// The refusal of content Git cannot read, at the line of the byte read last. Git's own
    /// message (`bad config line`) counts one line more where a section header is not closed and
    /// that byte is the end of the content after `[` and before any space, or the newline or end
    /// in place of the `]` after a subsection: `get_next_char` has counted the next line there,
    /// and only its callers' other failures take it back.
    fn unreadable(&self) -> RecordError {
        RecordError::GitmodulesParse { line: self.line }
    }

    /// Reads a section header after its `[` into `name`, lowered but for a quoted subsection
    /// (`get_base_var`).
    fn base_var(&mut self, name: &mut Vec<u8>) -> Result<(), RecordError> {
        loop {
            let c = self.next();
            if self.eof {
                return Err(self.unreadable());
            }
            if c == b']' {
                return Ok(());
            }
            if is_space(c) {
                return self.extended_base_var(name, c);
            }
            if !is_key_char(c) && c != b'.' {
                return Err(self.unreadable());
            }
            name.push(c.to_ascii_lowercase());
        }
    }

    /// Reads the `"subsection"]` that follows a space in a section header
    /// (`get_extended_base_var`).
    fn extended_base_var(&mut self, name: &mut Vec<u8>, space: u8) -> Result<(), RecordError> {
        let mut c = space;
        while is_space(c) {
            if c == b'\n' {
                return Err(self.unreadable());
            }
            c = self.next();
        }
        if c != b'"' {
            return Err(self.unreadable());
        }
        name.push(b'.');
        loop {
            let mut c = self.next();
            if c == b'\n' {
                return Err(self.unreadable());
            }
            if c == b'"' {
                break;
            }
            if c == b'\\' {
                c = self.next();
                if c == b'\n' {
                    return Err(self.unreadable());
                }
            }
            name.push(c);
        }
        if self.next() != b']' {
            return Err(self.unreadable());
        }
        Ok(())
    }

    /// Reads the rest of a key, lowered, into `name`, and its value if `=` follows
    /// (`get_value`).
    fn value(&mut self, name: &mut Vec<u8>) -> Result<Option<Vec<u8>>, RecordError> {
        let mut c;
        loop {
            c = self.next();
            if self.eof || !is_key_char(c) {
                break;
            }
            name.push(c.to_ascii_lowercase());
        }
        while c == b' ' || c == b'\t' {
            c = self.next();
        }
        if c == b'\n' {
            return Ok(None);
        }
        if c != b'=' {
            return Err(self.unreadable());
        }
        self.parse_value().map(Some)
    }

    /// Reads a value up to its line's end: quotes and escapes read, a comment dropped, and the
    /// spaces around it trimmed (`parse_value`, Git 2.56.1).
    fn parse_value(&mut self) -> Result<Vec<u8>, RecordError> {
        let mut quote = false;
        let mut comment = false;
        // Where the spaces that end the value so far start, or 0.
        let mut trim_len = 0;
        let mut value = Vec::new();
        loop {
            let c = self.next();
            if c == b'\n' {
                if quote {
                    return Err(self.unreadable());
                }
                if trim_len != 0 {
                    value.truncate(trim_len);
                }
                return Ok(value);
            }
            if comment {
                continue;
            }
            if is_space(c) && !quote {
                if trim_len == 0 {
                    trim_len = value.len();
                }
                if !value.is_empty() {
                    value.push(c);
                }
                continue;
            }
            if !quote && (c == b';' || c == b'#') {
                comment = true;
                continue;
            }
            trim_len = 0;
            if c == b'\\' {
                let escaped = match self.next() {
                    b'\n' => continue,
                    b't' => b'\t',
                    b'b' => 0x08,
                    b'n' => b'\n',
                    c @ (b'\\' | b'"') => c,
                    _ => return Err(self.unreadable()),
                };
                value.push(escaped);
                continue;
            }
            if c == b'"' {
                quote = !quote;
                continue;
            }
            value.push(c);
        }
    }
}

/// Git's `isspace`, which takes no vertical tab or form feed.
fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r')
}

/// A byte of a section or key name (`iskeychar`).
fn is_key_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'-'
}

/// Checks one variable as `fsck_gitmodules_fn` does. Git hands both on as C strings, so each
/// ends at its first NUL.
fn check_entry(var: &[u8], value: Option<&[u8]>) -> Result<(), RecordError> {
    let Some((name, key)) = submodule_key(until_nul(var)) else {
        return Ok(());
    };
    if !is_allowed_name(name) {
        return Err(RecordError::GitmodulesName);
    }
    let Some(value) = value.map(until_nul) else {
        return Ok(());
    };
    match key {
        b"url" if !is_allowed_url(value) => Err(RecordError::GitmodulesUrl),
        // `looks_like_command_line_option`.
        b"path" if value.first() == Some(&b'-') => Err(RecordError::GitmodulesPath),
        // `parse_submodule_update_type` reads a value starting with `!` as a command: none of the
        // words it takes starts so.
        b"update" if value.first() == Some(&b'!') => Err(RecordError::GitmodulesUpdate),
        _ => Ok(()),
    }
}

fn until_nul(bytes: &[u8]) -> &[u8] {
    bytes
        .iter()
        .position(|byte| *byte == 0)
        .and_then(|end| bytes.get(..end))
        .unwrap_or(bytes)
}

/// The name and the key of `submodule.<name>.<key>`, the key after the last dot
/// (`parse_config_key`), or `None` for another section or one with no name.
fn submodule_key(var: &[u8]) -> Option<(&[u8], &[u8])> {
    let rest = var.strip_prefix(b"submodule.")?;
    let dot = rest.iter().rposition(|byte| *byte == b'.')?;
    Some((rest.get(..dot)?, rest.get(dot + 1..)?))
}

/// A name that is not empty and has no part `..` between `/` or `\` (`check_submodule_name`).
fn is_allowed_name(name: &[u8]) -> bool {
    !name.is_empty()
        && !name
            .split(|byte| matches!(byte, b'/' | b'\\'))
            .any(|part| part == b"..")
}

/// `check_submodule_url` of Git 2.56.1, and Git 2.43.0's check of a URL `git-remote-curl` would
/// take: a URL either Git refuses is refused. The rules for a leading `-` and for a relative or
/// `git://` URL are the same in both.
fn is_allowed_url(url: &[u8]) -> bool {
    if url.first() == Some(&b'-') {
        return false;
    }
    if is_relative(url) || url.starts_with(b"git://") {
        if url_decode(url).contains(&b'\n') {
            return false;
        }
        // A relative URL whose `../` reach past its root may overwrite the host it is resolved
        // against (CVE-2020-11008).
        let (dot_dots, next) = strip_leading_dots(url);
        return dot_dots == 0 || !matches!(next.first(), Some(b':' | b'/'));
    }
    let Some(curl_url) = curl_url(url) else {
        return true;
    };
    url_normalize(curl_url).is_some_and(|normalized| !url_decode(&normalized).contains(&b'\n'))
        && is_credential_url(curl_url)
}

fn strip_dot_slash(url: &[u8]) -> Option<&[u8]> {
    let rest = url.strip_prefix(b".")?;
    rest.strip_prefix(b"/").or_else(|| rest.strip_prefix(b"\\"))
}

fn strip_dot_dot_slash(url: &[u8]) -> Option<&[u8]> {
    strip_dot_slash(url.strip_prefix(b".")?)
}

/// Starts with `./` or `../`, either with `\` for `/` (`submodule_url_is_relative`).
fn is_relative(url: &[u8]) -> bool {
    strip_dot_slash(url).is_some() || strip_dot_dot_slash(url).is_some()
}

/// The number of leading `../` and what follows them and any `./` (`count_leading_dotdots`).
fn strip_leading_dots(mut url: &[u8]) -> (usize, &[u8]) {
    let mut dot_dots = 0;
    loop {
        if let Some(rest) = strip_dot_dot_slash(url) {
            dot_dots += 1;
            url = rest;
        } else if let Some(rest) = strip_dot_slash(url) {
            url = rest;
        } else {
            return (dot_dots, url);
        }
    }
}

/// The URL `git-remote-curl` would be given, where it would be (`url_to_curl_url`).
fn curl_url(url: &[u8]) -> Option<&[u8]> {
    [&b"http::"[..], b"https::", b"ftp::", b"ftps::"]
        .iter()
        .find_map(|prefix| url.strip_prefix(*prefix))
        .or_else(|| {
            [&b"http://"[..], b"https://", b"ftp://", b"ftps://"]
                .iter()
                .any(|scheme| url.starts_with(scheme))
                .then_some(url)
        })
}

/// `url_decode` in Git's `url.c`: `%` and two hex digits become their byte, unless it is a NUL.
/// What comes before the first `:`, if anything does, is kept as it is.
fn url_decode(url: &[u8]) -> Vec<u8> {
    let (mut out, mut rest) = match url.iter().position(|byte| *byte == b':') {
        Some(colon) if colon > 0 => url
            .split_at_checked(colon)
            .map_or((Vec::new(), url), |(head, rest)| (head.to_vec(), rest)),
        _ => (Vec::new(), url),
    };
    while let Some((&c, tail)) = rest.split_first() {
        if c == b'%'
            && let Some(byte) = hex_byte(tail).filter(|byte| *byte != 0)
        {
            out.push(byte);
            rest = tail.get(2..).unwrap_or_default();
            continue;
        }
        out.push(c);
        rest = tail;
    }
    out
}

/// The byte two leading hex digits spell (`hex2chr`).
fn hex_byte(digits: &[u8]) -> Option<u8> {
    let digit = |index| {
        digits
            .get(index)
            .and_then(|digit| char::from(*digit).to_digit(16))
            .and_then(|value| u8::try_from(value).ok())
    };
    Some((digit(0)? << 4) | digit(1)?)
}

/// `url_normalize` in Git's `urlmatch.c`, which Git 2.56.1 asks of a URL `git-remote-curl` would
/// take: the URL with its scheme and host lowered, its escapes normalized, a default port
/// dropped and its dot segments resolved, or `None` where Git finds it invalid.
fn url_normalize(url: &[u8]) -> Option<Vec<u8>> {
    let scheme_len = url
        .iter()
        .take_while(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'.' | b'-'))
        .count();
    if scheme_len == 0
        || !url.first().is_some_and(u8::is_ascii_alphabetic)
        || url.get(scheme_len..scheme_len + 3) != Some(b"://")
    {
        return None;
    }
    let mut norm = url.get(..scheme_len + 3)?.to_ascii_lowercase();
    let mut pos = scheme_len + 3;
    let slash = end_of_part(url, pos);

    if let Some(at) = position(url, pos, b'@').filter(|at| *at < slash) {
        append_normalized_escapes(&mut norm, url.get(pos..at)?)?;
        norm.push(b'@');
        pos = at + 1;
    }

    let has_host = !matches!(url.get(pos), None | Some(b':' | b'/' | b'?' | b'#'));
    if !has_host && !norm.starts_with(b"file:") {
        return None;
    }
    // The last `:` of the host, unless a `]` comes after it, else `slash`.
    let colon = url
        .get(pos..slash)?
        .iter()
        .rposition(|byte| matches!(byte, b':' | b']'))
        .map(|index| pos + index)
        .filter(|index| url.get(*index) == Some(&b':'))
        .unwrap_or(slash);
    if !has_host && colon < slash && colon + 1 != slash {
        // A `file:` URL with a port.
        return None;
    }
    let host_chars = url
        .get(pos..)?
        .iter()
        .take_while(|byte| byte.is_ascii_alphanumeric() || b".-_[:]".contains(byte))
        .count();
    if host_chars < colon.checked_sub(pos)? {
        return None;
    }
    norm.extend(url.get(pos..colon)?.to_ascii_lowercase());

    if colon < slash {
        let mut start = colon + 1;
        while start < slash && url.get(start) == Some(&b'0') {
            start += 1;
        }
        if start == slash && url.get(start - 1) == Some(&b'0') {
            start -= 1;
        }
        let port = url.get(start..slash)?;
        let default = port.is_empty()
            || (port == b"80" && norm.starts_with(b"http:"))
            || (port == b"443" && norm.starts_with(b"https:"));
        if !default {
            if !port.iter().all(u8::is_ascii_digit) || port.len() > 5 {
                return None;
            }
            let number: u32 = std::str::from_utf8(port).ok()?.parse().ok()?;
            if number == 0 || number > 65535 {
                return None;
            }
            norm.push(b':');
            norm.extend(port);
        }
    }
    pos = slash;

    let path_start = norm.len();
    norm.push(b'/');
    if url.get(pos) == Some(&b'/') {
        pos += 1;
    }
    loop {
        let segment_start = norm.len();
        let next = end_of_part(url, pos);
        append_normalized_escapes(&mut norm, url.get(pos..next)?)?;
        let mut skip_slash = false;
        let segment = norm.get(segment_start..)?;
        if segment == b"." {
            if segment_start == path_start + 1 {
                norm.truncate(segment_start);
                skip_slash = true;
            } else {
                norm.truncate(segment_start.checked_sub(1)?);
            }
        } else if segment == b".." {
            // `..` takes the segment before it away; with none, the URL is invalid.
            let mut previous = segment_start.checked_sub(1)?;
            if previous == path_start {
                return None;
            }
            previous = norm
                .get(..previous)?
                .iter()
                .rposition(|byte| *byte == b'/')?;
            if previous == path_start {
                norm.truncate(previous + 1);
                skip_slash = true;
            } else {
                norm.truncate(previous);
            }
        }
        pos = next;
        if url.get(pos) != Some(&b'/') {
            break;
        }
        pos += 1;
        if !skip_slash {
            norm.push(b'/');
        }
    }
    append_normalized_escapes(&mut norm, url.get(pos..)?)?;
    Some(norm)
}

/// Where the part from `from` ends: at its first `/`, `?` or `#`, else at the end.
fn end_of_part(url: &[u8], from: usize) -> usize {
    url.get(from..)
        .and_then(|rest| {
            rest.iter()
                .position(|byte| matches!(byte, b'/' | b'?' | b'#'))
        })
        .map_or(url.len(), |index| from + index)
}

/// Where `wanted` first comes at or after `from`.
fn position(url: &[u8], from: usize, wanted: u8) -> Option<usize> {
    url.get(from..)?
        .iter()
        .position(|byte| *byte == wanted)
        .map(|index| from + index)
}

/// Appends `from` with each byte that must be escaped escaped, each delimiter left as it came
/// and each other escape undone, or `None` for a `%` without two hex digits
/// (`append_normalized_escapes`, with the arguments every caller in `url_normalize` gives).
fn append_normalized_escapes(norm: &mut Vec<u8>, from: &[u8]) -> Option<()> {
    const UNSAFE: &[u8] = b" <>\"%{}|\\^`";
    const RESERVED: &[u8] = b":/?#[]@!$&'()*+,;=";
    let mut rest = from;
    while let Some((&c, tail)) = rest.split_first() {
        let (byte, escaped) = if c == b'%' {
            let byte = hex_byte(tail)?;
            rest = tail.get(2..)?;
            (byte, true)
        } else {
            rest = tail;
            (c, false)
        };
        if byte <= 0x1f
            || byte >= 0x7f
            || UNSAFE.contains(&byte)
            || (escaped && RESERVED.contains(&byte))
        {
            norm.extend(format!("%{byte:02X}").bytes());
        } else {
            norm.push(byte);
        }
    }
    Some(())
}

/// Git 2.43.0's check of a URL `git-remote-curl` would take, which 2.56.1 replaced: refused where
/// `credential_from_url_gently` in `credential.c` finds no scheme, a newline in a part once
/// decoded, or no host.
fn is_credential_url(url: &[u8]) -> bool {
    let Some(scheme_end) = url
        .windows(3)
        .position(|window| window == b"://")
        .filter(|end| *end > 0)
    else {
        return false;
    };
    let (Some(scheme), Some(rest)) = (url.get(..scheme_end), url.get(scheme_end + 3..)) else {
        return false;
    };
    let slash = end_of_part(rest, 0);
    let at = position(rest, 0, b'@').filter(|at| *at < slash);
    let colon = position(rest, 0, b':');
    let (user, password, host_start) = match (at, colon) {
        (None, _) => (None, None, 0),
        (Some(at), Some(colon)) if colon < at => {
            (rest.get(..colon), rest.get(colon + 1..at), at + 1)
        }
        (Some(at), _) => (rest.get(..at), None, at + 1),
    };
    let Some(host) = rest.get(host_start..slash) else {
        return false;
    };
    let path = rest.get(slash..).and_then(|path| {
        path.iter()
            .position(|byte| *byte != b'/')
            .and_then(|start| path.get(start..))
    });
    let has_newline =
        |part: Option<&[u8]>| part.is_some_and(|part| url_decode(part).contains(&b'\n'));
    !host.is_empty()
        && !scheme.contains(&b'\n')
        && !has_newline(user)
        && !has_newline(password)
        && !has_newline(Some(host))
        && !has_newline(path)
}
