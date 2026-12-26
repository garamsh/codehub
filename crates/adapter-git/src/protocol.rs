//! The server's side of `git-upload-pack` over smart HTTP, protocol versions 0 and 2: the
//! bodies of `GET info/refs?service=git-upload-pack` and `POST git-upload-pack`
//! (`Documentation/gitprotocol-http.adoc`, `gitprotocol-pack.adoc`, `gitprotocol-v2.adoc` and
//! `gitprotocol-common.adoc` in git/git).
//!
//! What is served is ADR 0112's rule: a `want` is taken for what a served ref points at, what a
//! tag leads to, and every commit reachable from those; nothing else, no shallow clone and no
//! partial-clone filter. A `have` is acknowledged only for a commit reachable from a served ref,
//! so a client learns nothing of an object that is stored but not served.

use std::collections::HashSet;
use std::fmt;

use git_object::{EntryKind, Object, ObjectFormat, ObjectName};

use crate::pack::{PackError, write_pack};

/// The media type of the body [`advertise`] returns.
pub const ADVERTISEMENT_TYPE: &str = "application/x-git-upload-pack-advertisement";
/// The media type of the body [`upload_pack`] returns.
pub const RESULT_TYPE: &str = "application/x-git-upload-pack-result";

const AGENT: &str = "agent=codehub";
/// The most data one pkt-line holds: 65,520 bytes less its four of length.
const MAX_DATA: usize = 65_516;

/// The protocol version a request speaks.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Version {
    /// The original protocol, which a client speaks unless it asks for another.
    V0,
    /// Protocol version 2.
    V2,
}

impl Version {
    /// The version a request asks for in its `Git-Protocol` header, which holds keys separated by
    /// `:`; version 0 where the header is absent or names no version this server speaks.
    #[must_use]
    pub fn requested(header: Option<&[u8]>) -> Self {
        let asks_v2 = header.is_some_and(|value| {
            value
                .split(|byte| *byte == b':')
                .any(|key| key == b"version=2")
        });
        if asks_v2 { Self::V2 } else { Self::V0 }
    }
}

/// A ref served to Git clients, under the full name a client sees.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ServedRef {
    /// The name, such as `refs/heads/main` or `refs/tags/v1`.
    pub name: Vec<u8>,
    /// The object it points at.
    pub target: ObjectName,
}

/// What is served: the refs, the one `HEAD` points at, and the repository's format.
#[derive(Clone, Copy, Debug)]
pub struct Served<'a> {
    /// The repository's format.
    pub format: ObjectFormat,
    /// The served refs.
    pub refs: &'a [ServedRef],
    /// The name of the ref `HEAD` points at, if one is served.
    pub head: Option<&'a [u8]>,
}

/// Why a request could not be answered.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum UploadPackError<E> {
    /// The request is not what the protocol allows; what is wrong, for the client.
    Request(String),
    /// A `want` names an object this server does not serve.
    NotServed(ObjectName),
    /// An object a served ref reaches is not in the store.
    Missing(ObjectName),
    /// The store could not be read.
    Lookup(E),
    /// The pack could not be written.
    Pack(PackError),
}

impl<E: fmt::Display> fmt::Display for UploadPackError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Request(reason) => write!(f, "malformed upload-pack request: {reason}"),
            Self::NotServed(name) => write!(f, "{name} is not served"),
            Self::Missing(name) => write!(f, "{name} is reachable but not stored"),
            Self::Lookup(error) => write!(f, "the store could not be read: {error}"),
            Self::Pack(error) => write!(f, "the pack could not be written: {error}"),
        }
    }
}

impl<E: fmt::Debug + fmt::Display> std::error::Error for UploadPackError<E> {}

/// The body of `GET info/refs?service=git-upload-pack`: the service line, and then in version 2
/// the capabilities, or in version 0 the refs with the capabilities on the first.
///
/// # Errors
///
/// [`UploadPackError::Lookup`] or [`UploadPackError::Missing`] where a served tag cannot be read
/// to give the object it leads to.
pub fn advertise<E>(
    version: Version,
    served: Served<'_>,
    mut lookup: impl FnMut(&ObjectName) -> Result<Option<Object>, E>,
) -> Result<Vec<u8>, UploadPackError<E>> {
    let mut out = Vec::new();
    pkt(&mut out, b"# service=git-upload-pack\n");
    flush(&mut out);
    match version {
        Version::V2 => {
            for line in [
                "version 2".to_owned(),
                AGENT.to_owned(),
                "ls-refs".to_owned(),
                "fetch".to_owned(),
                format!("object-format={}", git_word(served.format)),
            ] {
                pkt(&mut out, format!("{line}\n").as_bytes());
            }
        }
        Version::V0 => {
            let mut capabilities = format!(
                "multi_ack_detailed side-band-64k side-band no-progress include-tag \
                 object-format={} {AGENT}",
                git_word(served.format)
            );
            let mut lines = Vec::new();
            if let Some(head) = served.head
                && let Some(target) = target_of(served.refs, head)
            {
                capabilities = format!(
                    "{capabilities} symref=HEAD:{}",
                    String::from_utf8_lossy(head)
                );
                lines.push((b"HEAD".to_vec(), target));
            }
            for served_ref in served.refs {
                lines.push((served_ref.name.clone(), served_ref.target));
                if let Some(peeled) = peel(served_ref.target, &mut lookup)? {
                    let mut name = served_ref.name.clone();
                    name.extend_from_slice(b"^{}");
                    lines.push((name, peeled));
                }
            }
            if lines.is_empty() {
                let zero = match served.format {
                    ObjectFormat::Sha1 => ObjectName::Sha1([0; 20]),
                    ObjectFormat::Sha256 => ObjectName::Sha256([0; 32]),
                };
                lines.push((b"capabilities^{}".to_vec(), zero));
            }
            for (index, (name, target)) in lines.iter().enumerate() {
                let mut line = format!("{} ", target.to_hex()).into_bytes();
                line.extend_from_slice(name);
                if index == 0 {
                    line.push(0);
                    line.extend_from_slice(capabilities.as_bytes());
                }
                line.push(b'\n');
                pkt(&mut out, &line);
            }
        }
    }
    flush(&mut out);
    Ok(out)
}

/// The body answering `POST git-upload-pack` with `request` as its body.
///
/// # Errors
///
/// [`UploadPackError`] where the request is malformed, wants what is not served, or the store
/// cannot give what a served ref reaches.
pub fn upload_pack<E>(
    version: Version,
    served: Served<'_>,
    request: &[u8],
    mut lookup: impl FnMut(&ObjectName) -> Result<Option<Object>, E>,
) -> Result<Vec<u8>, UploadPackError<E>> {
    let packets = read_packets(request).map_err(UploadPackError::Request)?;
    match version {
        Version::V2 => v2(served, &packets, &mut lookup),
        Version::V0 => v0(served, &packets, &mut lookup),
    }
}

fn v2<E>(
    served: Served<'_>,
    packets: &[Packet<'_>],
    lookup: &mut impl FnMut(&ObjectName) -> Result<Option<Object>, E>,
) -> Result<Vec<u8>, UploadPackError<E>> {
    let mut parts = packets.split(|packet| *packet == Packet::Delim);
    let head = parts.next().unwrap_or(&[]);
    let arguments: Vec<&[u8]> = parts
        .next()
        .unwrap_or(&[])
        .iter()
        .filter_map(Packet::data)
        .map(trim_newline)
        .collect();
    if parts.next().is_some() || packets.last() != Some(&Packet::Flush) {
        return Err(request("a command does not end with one flush"));
    }
    let mut command = None;
    for line in head.iter().filter_map(Packet::data).map(trim_newline) {
        if let Some(name) = line.strip_prefix(b"command=") {
            command = Some(name);
        } else if let Some(format) = line.strip_prefix(b"object-format=")
            && format != git_word(served.format).as_bytes()
        {
            return Err(request("the object format is not the repository's"));
        }
    }
    match command {
        Some(b"ls-refs") => ls_refs(served, &arguments, lookup),
        Some(b"fetch") => {
            let fetch = Fetch::parse(served.format, &arguments, false)?;
            fetch_v2(served, &fetch, lookup)
        }
        _ => Err(request("the command is neither ls-refs nor fetch")),
    }
}

fn ls_refs<E>(
    served: Served<'_>,
    arguments: &[&[u8]],
    lookup: &mut impl FnMut(&ObjectName) -> Result<Option<Object>, E>,
) -> Result<Vec<u8>, UploadPackError<E>> {
    let mut symrefs = false;
    let mut peeled = false;
    let mut prefixes = Vec::new();
    for argument in arguments {
        match *argument {
            b"symrefs" => symrefs = true,
            b"peel" => peeled = true,
            b"unborn" => {}
            other => match other.strip_prefix(b"ref-prefix ") {
                Some(prefix) => prefixes.push(prefix),
                None => return Err(request("an ls-refs argument is unknown")),
            },
        }
    }
    let wanted = |name: &[u8]| prefixes.is_empty() || prefixes.iter().any(|p| name.starts_with(p));
    let mut out = Vec::new();
    if let Some(head) = served.head
        && let Some(target) = target_of(served.refs, head)
        && wanted(b"HEAD")
    {
        let mut line = format!("{} HEAD", target.to_hex()).into_bytes();
        if symrefs {
            line.extend_from_slice(b" symref-target:");
            line.extend_from_slice(head);
        }
        line.push(b'\n');
        pkt(&mut out, &line);
    }
    for served_ref in served.refs.iter().filter(|r| wanted(&r.name)) {
        let mut line = format!("{} ", served_ref.target.to_hex()).into_bytes();
        line.extend_from_slice(&served_ref.name);
        if peeled && let Some(peeled) = peel(served_ref.target, lookup)? {
            line.extend_from_slice(format!(" peeled:{}", peeled.to_hex()).as_bytes());
        }
        line.push(b'\n');
        pkt(&mut out, &line);
    }
    flush(&mut out);
    Ok(out)
}

fn fetch_v2<E>(
    served: Served<'_>,
    fetch: &Fetch,
    lookup: &mut impl FnMut(&ObjectName) -> Result<Option<Object>, E>,
) -> Result<Vec<u8>, UploadPackError<E>> {
    let reach = Reach::of(served, lookup)?;
    reach.check_wants(&fetch.wants)?;
    let common = reach.common(&fetch.haves);
    let mut out = Vec::new();
    if !fetch.done {
        pkt(&mut out, b"acknowledgments\n");
        if common.is_empty() {
            pkt(&mut out, b"NAK\n");
            flush(&mut out);
            return Ok(out);
        }
        for have in &common {
            pkt(&mut out, format!("ACK {}\n", have.to_hex()).as_bytes());
        }
        pkt(&mut out, b"ready\n");
        delim(&mut out);
    }
    pkt(&mut out, b"packfile\n");
    let pack = reach.pack(served, fetch, &common, lookup)?;
    sideband(&mut out, &pack, MAX_DATA - 1);
    flush(&mut out);
    Ok(out)
}

fn v0<E>(
    served: Served<'_>,
    packets: &[Packet<'_>],
    lookup: &mut impl FnMut(&ObjectName) -> Result<Option<Object>, E>,
) -> Result<Vec<u8>, UploadPackError<E>> {
    let lines: Vec<&[u8]> = packets
        .iter()
        .filter_map(Packet::data)
        .map(trim_newline)
        .collect();
    let fetch = Fetch::parse(served.format, &lines, true)?;
    let reach = Reach::of(served, lookup)?;
    reach.check_wants(&fetch.wants)?;
    let common = reach.common(&fetch.haves);
    let mut out = Vec::new();
    if !fetch.done {
        // A request without `done` is one round of negotiation; the client sends `done` once it
        // reads `ready` or has no more to say.
        for have in &common {
            pkt(
                &mut out,
                format!("ACK {} common\n", have.to_hex()).as_bytes(),
            );
        }
        if let Some(last) = common.last() {
            pkt(
                &mut out,
                format!("ACK {} ready\n", last.to_hex()).as_bytes(),
            );
        }
        pkt(&mut out, b"NAK\n");
        return Ok(out);
    }
    match common.last() {
        Some(last) => pkt(&mut out, format!("ACK {}\n", last.to_hex()).as_bytes()),
        None => pkt(&mut out, b"NAK\n"),
    }
    let pack = reach.pack(served, &fetch, &common, lookup)?;
    if fetch.capabilities.iter().any(|c| c == b"side-band-64k") {
        sideband(&mut out, &pack, MAX_DATA - 1);
        flush(&mut out);
    } else if fetch.capabilities.iter().any(|c| c == b"side-band") {
        sideband(&mut out, &pack, 999);
        flush(&mut out);
    } else {
        out.extend_from_slice(&pack);
    }
    Ok(out)
}

/// What a `fetch` asks for.
struct Fetch {
    wants: Vec<ObjectName>,
    haves: Vec<ObjectName>,
    done: bool,
    include_tag: bool,
    capabilities: Vec<Vec<u8>>,
}

impl Fetch {
    /// Reads the lines of a fetch, in version 0 with capabilities after the first `want`.
    fn parse<E>(
        format: ObjectFormat,
        lines: &[&[u8]],
        capabilities_after_want: bool,
    ) -> Result<Self, UploadPackError<E>> {
        let mut fetch = Self {
            wants: Vec::new(),
            haves: Vec::new(),
            done: false,
            include_tag: false,
            capabilities: Vec::new(),
        };
        for line in lines {
            if let Some(rest) = line.strip_prefix(b"want ") {
                let mut words = rest.split(|byte| *byte == b' ');
                let name = words.next().unwrap_or(&[]);
                fetch.wants.push(
                    ObjectName::from_hex(format, name)
                        .map_err(|_| request("a want is not a name of the repository's format"))?,
                );
                if capabilities_after_want {
                    fetch.capabilities.extend(words.map(<[u8]>::to_vec));
                }
            } else if let Some(name) = line.strip_prefix(b"have ") {
                fetch.haves.push(
                    ObjectName::from_hex(format, name)
                        .map_err(|_| request("a have is not a name of the repository's format"))?,
                );
            } else {
                match *line {
                    b"done" => fetch.done = true,
                    b"include-tag" => fetch.include_tag = true,
                    b"thin-pack" | b"ofs-delta" | b"no-progress" => {}
                    _ => return Err(request("an argument is not one this server takes")),
                }
            }
        }
        if fetch.capabilities.iter().any(|c| c == b"include-tag") {
            fetch.include_tag = true;
        }
        if let Some(asked) = fetch
            .capabilities
            .iter()
            .find_map(|c| c.strip_prefix(b"object-format="))
            && asked != git_word(format).as_bytes()
        {
            return Err(request("the object format is not the repository's"));
        }
        if fetch.wants.is_empty() {
            return Err(request("a fetch wants nothing"));
        }
        Ok(fetch)
    }
}

/// What the served refs reach: their targets, what tags among them lead to, and every commit
/// reachable from those.
struct Reach {
    tips: HashSet<ObjectName>,
    commits: HashSet<ObjectName>,
}

impl Reach {
    fn of<E>(
        served: Served<'_>,
        lookup: &mut impl FnMut(&ObjectName) -> Result<Option<Object>, E>,
    ) -> Result<Self, UploadPackError<E>> {
        let mut tips = HashSet::new();
        let mut commits = HashSet::new();
        let mut stack = Vec::new();
        for served_ref in served.refs {
            let mut name = served_ref.target;
            loop {
                tips.insert(name);
                match fetch_object(&name, lookup)? {
                    Object::Tag(tag) => name = tag.object(),
                    Object::Commit(_) => {
                        stack.push(name);
                        break;
                    }
                    Object::File(_) | Object::Folder(_) => break,
                }
            }
        }
        while let Some(name) = stack.pop() {
            if !commits.insert(name) {
                continue;
            }
            if let Object::Commit(commit) = fetch_object(&name, lookup)? {
                stack.extend(commit.parents().iter().filter(|p| !commits.contains(p)));
            }
        }
        Ok(Self { tips, commits })
    }

    fn check_wants<E>(&self, wants: &[ObjectName]) -> Result<(), UploadPackError<E>> {
        match wants
            .iter()
            .find(|want| !self.tips.contains(want) && !self.commits.contains(want))
        {
            Some(want) => Err(UploadPackError::NotServed(*want)),
            None => Ok(()),
        }
    }

    /// The haves that are served commits, in the order given, each once.
    fn common(&self, haves: &[ObjectName]) -> Vec<ObjectName> {
        let mut seen = HashSet::new();
        haves
            .iter()
            .filter(|have| self.commits.contains(have) && seen.insert(**have))
            .copied()
            .collect()
    }

    /// A pack of what `fetch` wants and the client does not have, which is taken to be every
    /// commit reachable from a common commit and the folders and files of the common commits.
    fn pack<E>(
        &self,
        served: Served<'_>,
        fetch: &Fetch,
        common: &[ObjectName],
        lookup: &mut impl FnMut(&ObjectName) -> Result<Option<Object>, E>,
    ) -> Result<Vec<u8>, UploadPackError<E>> {
        let mut excluded = HashSet::new();
        let mut stack: Vec<ObjectName> = common.to_vec();
        while let Some(name) = stack.pop() {
            if !excluded.insert(name) {
                continue;
            }
            if let Object::Commit(commit) = fetch_object(&name, lookup)? {
                stack.extend(commit.parents());
            }
        }
        for have in common {
            if let Object::Commit(commit) = fetch_object(have, lookup)? {
                walk(commit.tree(), &mut excluded, &mut Vec::new(), lookup)?;
            }
        }
        let mut sent = Vec::new();
        for want in &fetch.wants {
            walk(*want, &mut excluded, &mut sent, lookup)?;
        }
        if fetch.include_tag {
            let sent_names: HashSet<ObjectName> = sent.iter().map(|(name, _)| *name).collect();
            for served_ref in served.refs {
                if let Object::Tag(tag) = fetch_object(&served_ref.target, lookup)?
                    && sent_names.contains(&tag.object())
                {
                    walk(served_ref.target, &mut excluded, &mut sent, lookup)?;
                }
            }
        }
        write_pack(served.format, sent.iter().map(|(_, object)| object))
            .map_err(UploadPackError::Pack)
    }
}

/// Adds `root` and everything it reaches that is not in `seen` to `sent`, skipping submodules,
/// whose commits are not in the repository.
fn walk<E>(
    root: ObjectName,
    seen: &mut HashSet<ObjectName>,
    sent: &mut Vec<(ObjectName, Object)>,
    lookup: &mut impl FnMut(&ObjectName) -> Result<Option<Object>, E>,
) -> Result<(), UploadPackError<E>> {
    let mut stack = vec![root];
    while let Some(name) = stack.pop() {
        if !seen.insert(name) {
            continue;
        }
        let object = fetch_object(&name, lookup)?;
        match &object {
            Object::File(_) => {}
            Object::Folder(folder) => stack.extend(
                folder
                    .entries()
                    .iter()
                    .filter(|entry| entry.kind() != EntryKind::Submodule)
                    .map(git_object::Entry::object),
            ),
            Object::Commit(commit) => {
                stack.extend(commit.parents());
                stack.push(commit.tree());
            }
            Object::Tag(tag) => stack.push(tag.object()),
        }
        sent.push((name, object));
    }
    Ok(())
}

fn fetch_object<E>(
    name: &ObjectName,
    lookup: &mut impl FnMut(&ObjectName) -> Result<Option<Object>, E>,
) -> Result<Object, UploadPackError<E>> {
    lookup(name)
        .map_err(UploadPackError::Lookup)?
        .ok_or(UploadPackError::Missing(*name))
}

/// The object a tag leads to, through every tag, or `None` where `name` is not a tag.
fn peel<E>(
    name: ObjectName,
    lookup: &mut impl FnMut(&ObjectName) -> Result<Option<Object>, E>,
) -> Result<Option<ObjectName>, UploadPackError<E>> {
    let mut current = name;
    let mut peeled = None;
    let mut seen = HashSet::new();
    while seen.insert(current) {
        match fetch_object(&current, lookup)? {
            Object::Tag(tag) => {
                current = tag.object();
                peeled = Some(current);
            }
            Object::File(_) | Object::Folder(_) | Object::Commit(_) => break,
        }
    }
    Ok(peeled)
}

fn target_of(refs: &[ServedRef], name: &[u8]) -> Option<ObjectName> {
    refs.iter()
        .find(|served_ref| served_ref.name == name)
        .map(|served_ref| served_ref.target)
}

fn git_word(format: ObjectFormat) -> &'static str {
    match format {
        ObjectFormat::Sha1 => "sha1",
        ObjectFormat::Sha256 => "sha256",
    }
}

fn request<E>(reason: &str) -> UploadPackError<E> {
    UploadPackError::Request(reason.to_owned())
}

fn trim_newline(line: &[u8]) -> &[u8] {
    line.strip_suffix(b"\n").unwrap_or(line)
}

/// One pkt-line.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Packet<'a> {
    Data(&'a [u8]),
    Flush,
    Delim,
    ResponseEnd,
}

impl<'a> Packet<'a> {
    fn data(&self) -> Option<&'a [u8]> {
        match self {
            Self::Data(data) => Some(data),
            Self::Flush | Self::Delim | Self::ResponseEnd => None,
        }
    }
}

fn read_packets(mut input: &[u8]) -> Result<Vec<Packet<'_>>, String> {
    let mut packets = Vec::new();
    while !input.is_empty() {
        let length = input
            .get(..4)
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| usize::from_str_radix(hex, 16).ok())
            .ok_or("a pkt-line's length is not four hexadecimal digits")?;
        let packet = match length {
            0 => Packet::Flush,
            1 => Packet::Delim,
            2 => Packet::ResponseEnd,
            3 => return Err("a pkt-line's length is 3".to_owned()),
            _ => Packet::Data(input.get(4..length).ok_or("a pkt-line ends early")?),
        };
        packets.push(packet);
        input = input.get(length.max(4)..).unwrap_or(&[]);
    }
    Ok(packets)
}

fn pkt(out: &mut Vec<u8>, data: &[u8]) {
    out.extend_from_slice(format!("{:04x}", data.len() + 4).as_bytes());
    out.extend_from_slice(data);
}

fn flush(out: &mut Vec<u8>) {
    out.extend_from_slice(b"0000");
}

fn delim(out: &mut Vec<u8>) {
    out.extend_from_slice(b"0001");
}

/// Writes `pack` on band 1, at most `chunk` bytes of it to a pkt-line.
fn sideband(out: &mut Vec<u8>, pack: &[u8], chunk: usize) {
    for part in pack.chunks(chunk) {
        let mut data = Vec::with_capacity(part.len() + 1);
        data.push(1);
        data.extend_from_slice(part);
        pkt(out, &data);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_version_a_client_asks_for() {
        assert_eq!(Version::requested(None), Version::V0);
        assert_eq!(Version::requested(Some(b"version=2")), Version::V2);
        assert_eq!(
            Version::requested(Some(b"object-format=sha1:version=2")),
            Version::V2
        );
        assert_eq!(Version::requested(Some(b"version=1")), Version::V0);
    }

    #[test]
    fn reads_pkt_lines_and_the_special_packets() {
        assert_eq!(
            read_packets(b"0009done\n000000010002"),
            Ok(vec![
                Packet::Data(b"done\n"),
                Packet::Flush,
                Packet::Delim,
                Packet::ResponseEnd
            ])
        );
        assert!(read_packets(b"0003").is_err());
        assert!(read_packets(b"0010done").is_err());
        assert!(read_packets(b"zzzz").is_err());
    }

    #[test]
    fn splits_a_pack_into_band_one_lines() {
        let mut out = Vec::new();
        sideband(&mut out, b"abc", 2);
        assert_eq!(out, b"0007\x01ab0006\x01c");
    }
}
