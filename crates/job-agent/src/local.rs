//! Runs a job's command as a process of the agent's machine, in a directory of its own, with the
//! job's files fetched into it, and collects what the command left.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chunking::ChunkList;
use layout_rule::disk::{self, Names};
use layout_rule::entry::{self, HeldBack, Kind, Layout};
use object_cache::ObjectCache;
use rustix::process::{Pid, Signal};
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use tokio::net::unix::pipe;
use tokio::process::Command;

use crate::executor::{End, Execution, ExecutorError, ObjectCounts, Stop};
use crate::identity::{IDENTITY_TOKEN_FILE, IDENTITY_TOKEN_LIMIT, IdentityFile};
use crate::job::{
    Address, Change, Download, Job, JobFile, Produced, ProducedFile, RelativePath, RunOutcome,
    RunWork, Stream,
};

/// How much of a command's output a report carries.
pub const OUTPUT_LIMIT: usize = 64 * 1024;

/// How much of each of a run's output streams is kept whole; past it, the last of it is kept.
pub const STREAM_LIMIT: usize = 64 * 1024 * 1024;

/// How long a stopped command has to end after it is asked to, before it is killed.
pub const STOP_GRACE: Duration = Duration::from_secs(5);

/// The modification time of a file restored from a cache, in seconds after the epoch (1970-01-01T00:00:01Z): earlier than any
/// source, so that a build tool comparing times always sees a source as newer.
const CACHE_FILE_SECONDS: u64 = 1;

/// How long the agent waits for the command's output to end once its shell has exited.
const DRAIN_WAIT: Duration = Duration::from_secs(5);

/// The end of a byte stream, at most `limit` bytes of it kept, with `margin` bytes more before
/// them so that a value as long as the margin that ends inside the kept bytes is kept whole.
struct Tail {
    bytes: Vec<u8>,
    limit: usize,
    margin: usize,
    cut: bool,
}

impl Default for Tail {
    fn default() -> Self {
        Self::with_limit(OUTPUT_LIMIT)
    }
}

impl Tail {
    const fn with_limit(limit: usize) -> Self {
        Self::with_margin(limit, 0)
    }

    const fn with_margin(limit: usize, margin: usize) -> Self {
        Self {
            bytes: Vec::new(),
            limit,
            margin,
            cut: false,
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
        let keep = self.limit + self.margin;
        if self.bytes.len() > 2 * keep {
            self.bytes.drain(..self.bytes.len() - keep);
            self.cut = true;
        }
    }

    /// The last `limit` bytes of the kept text with each of `values` in it replaced by `***`.
    ///
    /// Where each value lies and where the text is cut are both decided on the text as it was
    /// written, so that replacing a value, which shortens the text, never brings a part of a value
    /// cut off before the margin into the result. A value the cut falls inside is masked whole, and
    /// a cut no value covers moves forward to a character boundary. Values next to each other are
    /// one `***`.
    fn masked(&self, values: &[&str]) -> String {
        const MASK: &[u8] = b"***";
        let start = self.bytes.len().saturating_sub(self.limit + self.margin);
        let kept = self.bytes.get(start..).unwrap_or_default();
        let mut hidden = vec![false; kept.len()];
        for value in values.iter().map(|value| value.as_bytes()) {
            if value.is_empty() {
                continue;
            }
            for (at, window) in kept.windows(value.len()).enumerate() {
                if window == value {
                    hidden
                        .iter_mut()
                        .skip(at)
                        .take(value.len())
                        .for_each(|byte| *byte = true);
                }
            }
        }
        let mut cut = kept.len().saturating_sub(self.limit);
        let straddled = hidden.get(cut).copied().unwrap_or(false);
        if !straddled {
            while kept.get(cut).is_some_and(|byte| (byte & 0xC0) == 0x80) {
                cut += 1;
            }
        }
        let mut text = Vec::with_capacity(self.limit);
        let mut in_value = false;
        for (byte, is_hidden) in kept.iter().zip(&hidden).skip(cut) {
            if !*is_hidden {
                text.push(*byte);
            } else if !in_value {
                text.extend_from_slice(MASK);
            }
            in_value = *is_hidden;
        }
        // A short value replaced by the longer `***`, or one the cut falls inside, can make the
        // text longer than `limit`: it loses bytes from its front, after a leading `***` that
        // stands for a value the cut fell inside, and from a character boundary.
        let lead = if straddled { MASK.len() } else { 0 };
        let rest = text.get(lead..).unwrap_or_default();
        let mut from = rest.len().saturating_sub(self.limit.saturating_sub(lead));
        while rest.get(from).is_some_and(|byte| (byte & 0xC0) == 0x80) {
            from += 1;
        }
        let mut masked = String::from_utf8_lossy(text.get(..lead).unwrap_or_default()).into_owned();
        masked.push_str(&String::from_utf8_lossy(
            rest.get(from..).unwrap_or_default(),
        ));
        masked
    }

    /// The last `limit` bytes, and whether anything before them was dropped.
    fn into_stream(mut self) -> Stream {
        let cut = self.cut || self.bytes.len() > self.limit;
        self.bytes
            .drain(..self.bytes.len().saturating_sub(self.limit));
        Stream::new(self.bytes, cut)
    }
}

/// Runs jobs as processes of this machine.
pub struct LocalExecutor {
    work_dir: PathBuf,
    cache: Arc<ObjectCache>,
    http: reqwest::Client,
    grace: Duration,
}

impl LocalExecutor {
    /// An executor that makes each job's directory under `work_dir`, and keeps the objects its
    /// jobs take in `cache_dir`, at most `cache_limit` bytes of them between jobs.
    #[must_use]
    pub fn new(
        work_dir: PathBuf,
        cache_dir: PathBuf,
        cache_limit: u64,
        http: reqwest::Client,
    ) -> Self {
        Self {
            cache: Arc::new(ObjectCache::new(cache_dir, cache_limit)),
            work_dir,
            http,
            grace: STOP_GRACE,
        }
    }

    /// Removes the partial files an earlier agent left in the object cache. Call it once, before
    /// the first job.
    ///
    /// # Errors
    ///
    /// An I/O error while listing or removing.
    pub async fn clean(&self) -> std::io::Result<()> {
        self.cached(ObjectCache::clean).await
    }

    /// Runs `work` on the object cache, off the runtime's workers since its operations block.
    async fn cached<T: Send + 'static>(
        &self,
        work: impl FnOnce(&ObjectCache) -> std::io::Result<T> + Send + 'static,
    ) -> std::io::Result<T> {
        let cache = Arc::clone(&self.cache);
        tokio::task::spawn_blocking(move || work(&cache))
            .await
            .map_err(std::io::Error::other)?
    }

    /// The same executor, giving a stopped command `grace` to end before it is killed.
    #[must_use]
    pub const fn with_grace(mut self, grace: Duration) -> Self {
        self.grace = grace;
        self
    }

    async fn execute(
        &self,
        job: &Job,
        dir: &Path,
        stop: &mut Stop,
        counts: &mut ObjectCounts,
    ) -> Result<Execution, ExecutorError> {
        let fetched = tokio::select! {
            reason = stop.requested() => {
                return Ok(Execution {
                    end: End::Stopped(reason),
                    output: String::new(),
                    produced: Produced::default(),
                    objects: None,
                    run: None,
                });
            }
            fetched = self.fetch_all(job, dir, counts) => fetched,
        };
        let held = fetched?;
        // An entry held back fails nothing: the job's output and the agent's log name each one.
        let notices: Vec<String> = held
            .iter()
            .map(|(path, why)| {
                eprintln!("job {}: {path} was not laid out: {why}", job.id);
                format!("codehub: {path} was not laid out: {why}\n")
            })
            .collect();
        let held: HashSet<String> = held.iter().map(|(path, _)| path.to_string()).collect();
        let mut execution = self.command(job, dir, stop, &notices).await?;
        match (&job.run, execution.end) {
            (None, End::Exited(0)) => execution.produced = collect_produced(dir, job).await?,
            (Some(run), End::Exited(_)) => {
                execution.produced = collect_produced(dir, job).await?;
                let (changes, refused) = changes(dir, job, run, &held, &disk::Disk).await?;
                if let Some(outcome) = &mut execution.run {
                    outcome.changes = changes;
                    outcome.refused = refused;
                }
            }
            _ => {}
        }
        self.remember(job, &execution).await;
        Ok(execution)
    }

    /// Puts the objects the agent is about to upload, which the next job may be sent, into the
    /// object cache. The streams are not put there: no job is sent one.
    async fn remember(&self, job: &Job, execution: &Execution) {
        let produced = execution
            .produced
            .outputs
            .iter()
            .chain(&execution.produced.caches);
        let changed = execution
            .run
            .iter()
            .flat_map(|outcome| &outcome.changes)
            .filter_map(|change| match change {
                Change::Written(file) => Some(file),
                Change::Deleted(_) => None,
            });
        for file in produced.chain(changed) {
            for (address, bytes) in file.objects() {
                let bytes = bytes.into_owned();
                match self
                    .cached(move |cache| cache.keep_bytes(address, &bytes))
                    .await
                {
                    Ok(true) => {}
                    Ok(false) => eprintln!(
                        "job {}: {} does not match its address, not kept in the object cache",
                        job.id, file.path
                    ),
                    Err(error) => eprintln!(
                        "job {}: keeping {} in the object cache failed: {error}",
                        job.id, file.path
                    ),
                }
            }
        }
    }

    /// Lays the job's files out into `dir`, and its run's caches at their paths, and says which
    /// were held back, and why: an entry not safe to write is skipped and the rest laid out
    /// (ADR 0112). A check's files under one of its cache paths are its cache's, laid out by a
    /// cache's rules after that path.
    async fn fetch_all(
        &self,
        job: &Job,
        dir: &Path,
        counts: &mut ObjectCounts,
    ) -> Result<Vec<(RelativePath, HeldBack)>, ExecutorError> {
        let mut made = Made::default();
        let mut held = Vec::new();
        for file in &job.files {
            let cache = job
                .caches
                .iter()
                .find(|cache| file.path.as_path().starts_with(cache.as_path()));
            let rule = match cache {
                Some(cache) if job.run.is_none() => {
                    Rule::UnderCache(cache.as_path().components().count())
                }
                Some(_) | None => Rule::Tree,
            };
            let fetched = self.fetch(job, file, dir, dir, rule, &mut made, counts);
            if let Some(why) = fetched.await? {
                held.push((file.path.clone(), why));
            }
        }
        for cache in job.run.iter().flat_map(|run| &run.caches) {
            // A link of the job's files in the cache path's place would lead its files elsewhere.
            match place(dir, &cache.path).await? {
                Place::Linked => return Err(download_failed(&cache.path, &THROUGH_A_LINK)),
                Place::Reached(Some(metadata)) if metadata.file_type().is_symlink() => {
                    return Err(download_failed(&cache.path, &THROUGH_A_LINK));
                }
                Place::Reached(_) => {}
            }
            let base = dir.join(cache.path.as_path());
            tokio::fs::create_dir_all(&base)
                .await
                .map_err(|error| ExecutorError::Download {
                    path: cache.path.to_string(),
                    reason: error.to_string(),
                })?;
            made.add(dir, &base);
            for file in &cache.files {
                let fetched = self.fetch(job, file, dir, &base, Rule::Cache, &mut made, counts);
                if let Some(why) = fetched.await? {
                    let path = format!("{}/{}", cache.path, file.path);
                    let path = path
                        .parse()
                        .map_err(|error| download_failed(&file.path, &error))?;
                    held.push((path, why));
                    continue;
                }
                if file.symlink {
                    // A link's own time is not set: setting it would set its target's.
                    continue;
                }
                let path = base.join(file.path.as_path());
                set_modified(&path, UNIX_EPOCH + Duration::from_secs(CACHE_FILE_SECONDS))
                    .await
                    .map_err(|error| ExecutorError::Download {
                        path: file.path.to_string(),
                        reason: error.to_string(),
                    })?;
            }
        }
        Ok(held)
    }

    /// Writes the file into `base`, under the job's directory `dir`, putting a chunked one
    /// together from its chunks and making a link where it is one, unless the layout rules
    /// `rule` hold it back (ADR 0112), which it then says why. Nothing is written through a link,
    /// nor under a name the filesystem takes for one already laid out.
    #[expect(
        clippy::too_many_arguments,
        reason = "the rule is the one thing a cache's file is fetched by apart from the job's"
    )]
    async fn fetch(
        &self,
        job: &Job,
        file: &JobFile,
        dir: &Path,
        base: &Path,
        rule: Rule,
        made: &mut Made,
        counts: &mut ObjectCounts,
    ) -> Result<Option<HeldBack>, ExecutorError> {
        let target = base.join(file.path.as_path());
        let path = &file.path;
        let failed = |error: std::io::Error| download_failed(path, &error);
        let parts: Vec<&[u8]> = path
            .as_path()
            .components()
            .map(|part| part.as_os_str().as_bytes())
            .collect();
        let kind = match (file.symlink, file.executable) {
            (true, _) => Kind::Link,
            (false, true) => Kind::Executable,
            (false, false) => Kind::File,
        };
        if let Layout::HoldBack(why) = rule.lay_out(&parts, kind, None) {
            return Ok(Some(why));
        }
        if matches!(place(base, path).await?, Place::Linked) {
            return Ok(Some(HeldBack::ThroughALink));
        }
        let relative = target.strip_prefix(dir).unwrap_or(&target);
        if disk::taken(dir, relative, |at| made.holds(dir, at)).map_err(failed)? {
            return Ok(Some(HeldBack::Taken));
        }
        if let Some(parent) = target.parent() {
            tokio::fs::create_dir_all(parent).await.map_err(failed)?;
        }
        if file.symlink {
            let held = self
                .fetch_link(job, file, &parts, &target, rule, counts)
                .await?;
            if held.is_none() {
                made.add(dir, &target);
            }
            return Ok(held);
        }
        self.fetch_object(path, file.address, &file.download, &target, counts)
            .await?;
        made.add(dir, &target);
        if file.chunked {
            // Outside the job's directory, so that no file of the job can be in its place.
            let part = self.work_dir.join(format!("chunk-{}", job.id));
            let assembled = self.assemble(file, &target, &part, counts).await;
            match tokio::fs::remove_file(&part).await {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    eprintln!("job {}: removing a fetched chunk failed: {error}", job.id);
                }
                Ok(()) | Err(_) => {}
            }
            assembled?;
        }
        let mode = if file.executable { 0o755 } else { 0o644 };
        tokio::fs::set_permissions(&target, std::fs::Permissions::from_mode(mode))
            .await
            .map_err(failed)?;
        Ok(None)
    }

    /// Makes `target` the link `file` is, at `parts`, to the target its object holds. A target
    /// that breaks the rule (ADR 0107) is held back: it could lead out of the job's directory.
    async fn fetch_link(
        &self,
        job: &Job,
        file: &JobFile,
        parts: &[&[u8]],
        target: &Path,
        rule: Rule,
        counts: &mut ObjectCounts,
    ) -> Result<Option<HeldBack>, ExecutorError> {
        let path = &file.path;
        if file.chunked {
            return Err(download_failed(path, &"a symbolic link is never chunked"));
        }
        // Outside the job's directory, so that no file of the job can be in its place.
        let part = self.work_dir.join(format!("link-{}", job.id));
        self.fetch_object(path, file.address, &file.download, &part, counts)
            .await?;
        let read = tokio::fs::read(&part).await;
        if let Err(error) = tokio::fs::remove_file(&part).await {
            eprintln!(
                "job {}: removing a fetched link target failed: {error}",
                job.id
            );
        }
        let bytes = read.map_err(|error| download_failed(path, &error))?;
        if let Layout::HoldBack(why) = rule.lay_out(parts, Kind::Link, Some(&bytes)) {
            return Ok(Some(why));
        }
        tokio::fs::symlink(OsStr::from_bytes(&bytes), target)
            .await
            .map_err(|error| download_failed(path, &error))?;
        Ok(None)
    }

    /// Replaces the chunk list at `target` with the file it lists, by way of `part`. Each chunk
    /// the list names must be the one the job was granted at its place.
    async fn assemble(
        &self,
        file: &JobFile,
        target: &Path,
        part: &Path,
        counts: &mut ObjectCounts,
    ) -> Result<(), ExecutorError> {
        let path = &file.path;
        let failed = |error: std::io::Error| download_failed(path, &error);
        let mismatch = || ExecutorError::Mismatch {
            path: path.to_string(),
        };
        let bytes = tokio::fs::read(target).await.map_err(failed)?;
        let list = ChunkList::decode(&bytes).map_err(|error| download_failed(path, &error))?;
        if list.chunks().len() != file.chunks.len() {
            return Err(mismatch());
        }
        let mut out = tokio::fs::File::create(target).await.map_err(failed)?;
        for (chunk, granted) in list.chunks().iter().zip(&file.chunks) {
            if Address::new(chunk.digest) != granted.address {
                return Err(mismatch());
            }
            self.fetch_object(path, granted.address, &granted.download, part, counts)
                .await?;
            let mut source = tokio::fs::File::open(part).await.map_err(failed)?;
            tokio::io::copy(&mut source, &mut out)
                .await
                .map_err(failed)?;
        }
        out.flush().await.map_err(failed)
    }

    /// Writes the object at `address` to `target` from the object cache, or else from the
    /// server and then into the cache. `path` names the file it is fetched for.
    async fn fetch_object(
        &self,
        path: &RelativePath,
        address: Address,
        source: &Download,
        target: &Path,
        counts: &mut ObjectCounts,
    ) -> Result<(), ExecutorError> {
        let download = |reason: String| ExecutorError::Download {
            path: path.to_string(),
            reason,
        };
        let from_cache = target.to_path_buf();
        if self
            .cached(move |cache| cache.take(address, &from_cache))
            .await
            .map_err(|error| download(format!("the object cache failed: {error}")))?
        {
            counts.cached += 1;
            return Ok(());
        }
        let mut request = self.http.get(&source.url);
        for (name, value) in &source.headers {
            request = request.header(name, value);
        }
        let mut response = request
            .send()
            .await
            .map_err(|error| download(error.to_string()))?;
        if !response.status().is_success() {
            return Err(download(format!(
                "the server answered {}",
                response.status()
            )));
        }
        let mut out = tokio::fs::File::create(target)
            .await
            .map_err(|error| download(error.to_string()))?;
        let mut hash = Sha256::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| download(error.to_string()))?
        {
            hash.update(&chunk);
            out.write_all(&chunk)
                .await
                .map_err(|error| download(error.to_string()))?;
        }
        out.flush()
            .await
            .map_err(|error| download(error.to_string()))?;
        drop(out);
        if Address::new(hash.finalize().into()) != address {
            return Err(ExecutorError::Mismatch {
                path: path.to_string(),
            });
        }
        let downloaded = target.to_path_buf();
        self.cached(move |cache| cache.keep(address, &downloaded))
            .await
            .map_err(|error| download(format!("the object cache failed: {error}")))?;
        counts.downloaded += 1;
        Ok(())
    }

    /// Runs the job's command in `dir`, its output opened by `notices`: a check's in its output,
    /// a run's in its standard error.
    async fn command(
        &self,
        job: &Job,
        dir: &Path,
        stop: &mut Stop,
        notices: &[String],
    ) -> Result<Execution, ExecutorError> {
        let is_run = job.run.is_some();
        let (out_reader, out_writer) = std::io::pipe().map_err(ExecutorError::Spawn)?;
        // A check's streams share one pipe; a run's are kept apart.
        let (err_reader, err_writer) = if is_run {
            let (reader, writer) = std::io::pipe().map_err(ExecutorError::Spawn)?;
            (Some(reader), writer)
        } else {
            (None, out_writer.try_clone().map_err(ExecutorError::Spawn)?)
        };
        let mut command = Command::new("/bin/sh");
        command
            .arg("-c")
            .arg(&job.command)
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(out_writer)
            .stderr(err_writer)
            .process_group(0)
            .kill_on_drop(true);
        // The job's `env` is the whole of the command's CODEHUB_* variables; the agent's own, its
        // job token among them, stay out.
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("CODEHUB_") {
                command.env_remove(name);
            }
        }
        // A secret never overrides a CODEHUB_* variable, whose names it may not take anyway.
        command.envs(job.secrets.variables());
        command.envs(job.env.iter().map(|(name, value)| (name, value)));
        if let Some(identity) = &job.identity {
            command.env(IDENTITY_TOKEN_FILE, identity.path());
        }
        // The headers of a trace export may hold the collector's credential.
        for name in [
            "OTEL_EXPORTER_OTLP_HEADERS",
            "OTEL_EXPORTER_OTLP_TRACES_HEADERS",
        ] {
            command.env_remove(name);
        }
        let mut child = command.spawn().map_err(ExecutorError::Spawn)?;
        // The command object holds the write ends; they must close when the processes do.
        drop(command);

        let group = child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .and_then(Pid::from_raw);
        let limit = if is_run { STREAM_LIMIT } else { OUTPUT_LIMIT };
        // An identity token is written again while the command runs, so the margin is the
        // longest any of them may be.
        let longest_token = job.identity.as_ref().map_or(0, |_| IDENTITY_TOKEN_LIMIT);
        let margin = job
            .secrets
            .values()
            .first()
            .map_or(0, |longest| longest.len())
            .max(longest_token);
        let out_tail = Arc::new(Mutex::new(Tail::with_margin(limit, margin)));
        let err_tail = Arc::new(Mutex::new(Tail::with_limit(limit)));
        {
            let opened = if is_run { &err_tail } else { &out_tail };
            let mut opened = opened.lock().unwrap_or_else(PoisonError::into_inner);
            for notice in notices {
                opened.push(notice.as_bytes());
            }
        }
        let mut drains = vec![tokio::spawn(read_into(
            pipe::Receiver::from_owned_fd(OwnedFd::from(out_reader))
                .map_err(ExecutorError::Spawn)?,
            Arc::clone(&out_tail),
        ))];
        if let Some(reader) = err_reader {
            drains.push(tokio::spawn(read_into(
                pipe::Receiver::from_owned_fd(OwnedFd::from(reader))
                    .map_err(ExecutorError::Spawn)?,
                Arc::clone(&err_tail),
            )));
        }

        let end = tokio::select! {
            status = child.wait() => classify(status.map_err(ExecutorError::Spawn)?, is_run),
            reason = stop.requested() => {
                signal(group, Signal::TERM);
                if tokio::time::timeout(self.grace, child.wait()).await.is_err() {
                    signal(group, Signal::KILL);
                    child.wait().await.map_err(ExecutorError::Spawn)?;
                }
                End::Stopped(reason)
            }
        };
        // Whatever the command left running in its group goes with it.
        signal(group, Signal::KILL);
        let aborts: Vec<_> = drains
            .iter()
            .map(tokio::task::JoinHandle::abort_handle)
            .collect();
        let drained = async {
            for drain in drains {
                let _ = drain.await;
            }
        };
        if tokio::time::timeout(DRAIN_WAIT, drained).await.is_err() {
            for abort in aborts {
                abort.abort();
            }
        }
        let take = |tail: Arc<Mutex<Tail>>| {
            std::mem::replace(
                &mut *tail.lock().unwrap_or_else(PoisonError::into_inner),
                Tail::with_margin(limit, margin),
            )
        };
        let (output, run) = if is_run {
            let outcome = RunOutcome {
                stdout: Some(take(out_tail).into_stream()),
                stderr: Some(take(err_tail).into_stream()),
                ..RunOutcome::default()
            };
            (String::new(), Some(outcome))
        } else {
            let tokens = job.identity.as_ref().map(IdentityFile::tokens);
            let mut values = job.secrets.values();
            values.extend(tokens.iter().flatten().map(String::as_str));
            values.sort_by_key(|value| std::cmp::Reverse(value.len()));
            (take(out_tail).masked(&values), None)
        };
        Ok(Execution {
            end,
            output,
            produced: Produced::default(),
            objects: None,
            run,
        })
    }
}

async fn set_modified(path: &Path, time: SystemTime) -> std::io::Result<()> {
    tokio::fs::File::options()
        .write(true)
        .open(path)
        .await?
        .into_std()
        .await
        .set_modified(time)
}

/// The regular files under each of `declared`, in the job's directory `dir`. A path the command
/// left no directory at has none; a link or another kind of file is not collected.
async fn collect(
    dir: &Path,
    declared: &[RelativePath],
) -> Result<Vec<ProducedFile>, ExecutorError> {
    let mut found = Vec::new();
    for path in declared {
        let mut pending = vec![(dir.join(path.as_path()), path.to_string())];
        while let Some((at, name)) = pending.pop() {
            let fail = |error: std::io::Error| ExecutorError::Collect {
                path: name.clone(),
                reason: error.to_string(),
            };
            let kind = match tokio::fs::symlink_metadata(&at).await {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(fail(error)),
            };
            if kind.is_dir() {
                let mut entries = tokio::fs::read_dir(&at).await.map_err(fail)?;
                while let Some(entry) = entries.next_entry().await.map_err(fail)? {
                    let child = entry.file_name().to_string_lossy().into_owned();
                    pending.push((entry.path(), format!("{name}/{child}")));
                }
            } else if kind.is_file() {
                let bytes = tokio::fs::read(&at).await.map_err(fail)?;
                let path = name.parse().map_err(|error| ExecutorError::Collect {
                    path: name.clone(),
                    reason: format!("{error}"),
                })?;
                let executable = kind.permissions().mode() & 0o111 != 0;
                found.push(ProducedFile::new(path, executable, bytes).map_err(fail)?);
            }
        }
    }
    found.sort_by_key(|file| file.path.to_string());
    found.dedup_by(|a, b| a.path == b.path);
    Ok(found)
}

/// What lies at `path` under `dir`, looking at every component without following a link.
enum Place {
    /// The path leads only through directories; the last component's metadata, if it exists.
    Reached(Option<std::fs::Metadata>),
    /// A component before the last is a link.
    Linked,
}

async fn place(dir: &Path, path: &RelativePath) -> Result<Place, ExecutorError> {
    let mut at = dir.to_path_buf();
    let mut parts = path.as_path().components().peekable();
    while let Some(part) = parts.next() {
        at.push(part);
        let metadata = match tokio::fs::symlink_metadata(&at).await {
            Ok(metadata) => metadata,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                return Ok(Place::Reached(None));
            }
            Err(error) => {
                return Err(ExecutorError::Collect {
                    path: path.to_string(),
                    reason: error.to_string(),
                });
            }
        };
        if parts.peek().is_none() {
            return Ok(Place::Reached(Some(metadata)));
        }
        if metadata.file_type().is_symlink() {
            return Ok(Place::Linked);
        }
        if !metadata.is_dir() {
            return Ok(Place::Reached(None));
        }
    }
    Ok(Place::Reached(None))
}

/// The files the job declares as outputs and caches, none of them reached through a link.
async fn collect_produced(dir: &Path, job: &Job) -> Result<Produced, ExecutorError> {
    let mut outputs = Vec::new();
    let mut caches = Vec::new();
    for (declared, kept) in [(&job.outputs, &mut outputs), (&job.caches, &mut caches)] {
        let mut clear = Vec::new();
        for path in declared {
            if matches!(place(dir, path).await?, Place::Reached(_)) {
                clear.push(path.clone());
            }
        }
        *kept = collect(dir, &clear).await?;
    }
    Ok(Produced { outputs, caches })
}

/// The run's changes to the workspace's files, and what it left that cannot be a change.
/// A path under a cache path is never a change, nor a file `held` back that is not in its folder
/// under its own name, which `names` says: it was never laid out, so its absence is no deletion,
/// and what its path reaches on a filesystem that folds names is another file (ADR 0112).
async fn changes(
    dir: &Path,
    job: &Job,
    run: &RunWork,
    held: &HashSet<String>,
    names: &impl Names,
) -> Result<(Vec<Change>, Vec<String>), ExecutorError> {
    let under_cache = |path: &Path| {
        job.caches
            .iter()
            .any(|cache| path.starts_with(cache.as_path()))
    };
    let mut changes = Vec::new();
    let mut refused = Vec::new();
    for declared in job.outputs.iter().chain(&job.caches) {
        if matches!(place(dir, declared).await?, Place::Linked) {
            refused.push(declared.to_string());
        }
    }
    let sent: std::collections::HashSet<String> =
        job.files.iter().map(|file| file.path.to_string()).collect();
    for file in &job.files {
        if under_cache(file.path.as_path()) {
            continue;
        }
        if held.contains(&file.path.to_string())
            && disk::taken_on(names, dir, file.path.as_path(), |_| false)
                .map_err(|error| collect_failed(&file.path, &error))?
        {
            continue;
        }
        match place(dir, &file.path).await? {
            Place::Reached(None) if held.contains(&file.path.to_string()) => {}
            Place::Reached(None) => changes.push(Change::Deleted(file.path.clone())),
            Place::Linked => refused.push(file.path.to_string()),
            // A link is never written back (ADR 0051); one the run left as it was sent is no
            // change.
            Place::Reached(Some(metadata)) if metadata.file_type().is_symlink() => {
                let at = dir.join(file.path.as_path());
                let target = tokio::fs::read_link(&at)
                    .await
                    .map_err(|error| collect_failed(&file.path, &error))?;
                let unchanged = file.symlink
                    && Address::new(Sha256::digest(target.as_os_str().as_bytes()).into())
                        == file.address;
                if !unchanged {
                    refused.push(file.path.to_string());
                }
            }
            Place::Reached(Some(metadata)) if metadata.is_file() => {
                let executable = metadata.permissions().mode() & 0o111 != 0;
                let bytes = read_file(dir, &file.path).await?;
                // A large blob stored whole before chunking is unchanged while its bytes are.
                let same_blob =
                    !file.chunked && Address::new(Sha256::digest(&bytes).into()) == file.address;
                if same_blob && executable == file.executable {
                    continue;
                }
                let written = ProducedFile::new(file.path.clone(), executable, bytes)
                    .map_err(|error| collect_failed(&file.path, &error))?;
                if written.address != file.address || executable != file.executable {
                    changes.push(Change::Written(written));
                }
            }
            Place::Reached(Some(_)) => refused.push(file.path.to_string()),
        }
    }
    let mut written = std::collections::HashSet::new();
    for added in &run.add {
        let mut pending = vec![(dir.join(added.as_path()), added.to_string())];
        if matches!(place(dir, added).await?, Place::Linked) {
            refused.push(added.to_string());
            continue;
        }
        while let Some((at, name)) = pending.pop() {
            if under_cache(Path::new(&name)) {
                continue;
            }
            let fail = |error: std::io::Error| ExecutorError::Collect {
                path: name.clone(),
                reason: error.to_string(),
            };
            let metadata = match tokio::fs::symlink_metadata(&at).await {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(fail(error)),
            };
            if metadata.is_dir() {
                let mut entries = tokio::fs::read_dir(&at).await.map_err(fail)?;
                while let Some(entry) = entries.next_entry().await.map_err(fail)? {
                    let child = entry.file_name().to_string_lossy().into_owned();
                    pending.push((entry.path(), format!("{name}/{child}")));
                }
            } else if metadata.is_file() {
                if sent.contains(&name) || !written.insert(name.clone()) {
                    continue;
                }
                let path: RelativePath = name.parse().map_err(|error| ExecutorError::Collect {
                    path: name.clone(),
                    reason: format!("{error}"),
                })?;
                let bytes = tokio::fs::read(&at).await.map_err(fail)?;
                let executable = metadata.permissions().mode() & 0o111 != 0;
                let file = ProducedFile::new(path, executable, bytes).map_err(fail)?;
                changes.push(Change::Written(file));
            } else {
                refused.push(name);
            }
        }
    }
    refused.sort();
    refused.dedup();
    Ok((changes, refused))
}

/// The paths a layout wrote, files and the folders made for them, under the job's directory, by
/// which [`disk::taken`] knows them without looking again.
#[derive(Default)]
struct Made(HashSet<PathBuf>);

impl Made {
    /// Records `target`, under `dir`, and every folder between them.
    fn add(&mut self, dir: &Path, target: &Path) {
        let mut at = target;
        while at != dir && at.starts_with(dir) {
            if !self.0.insert(at.to_path_buf()) {
                break;
            }
            match at.parent() {
                Some(parent) => at = parent,
                None => break,
            }
        }
    }

    /// Whether `relative`, under `dir`, was written by the layout.
    fn holds(&self, dir: &Path, relative: &Path) -> bool {
        self.0.contains(&dir.join(relative))
    }
}

/// The layout rules an entry is laid out by (ADR 0112).
#[derive(Clone, Copy)]
enum Rule {
    /// The tree's, [`entry::lay_out`].
    Tree,
    /// A cache's, [`entry::lay_out_in_cache`], for an entry whose parts are from its cache's path.
    Cache,
    /// A cache's for an entry whose parts are from the job's root, the first so many of them a
    /// cache path: the tree's for those, and a cache's for the whole path, so that its length and
    /// a link's target are judged from the job's root.
    UnderCache(usize),
}

impl Rule {
    /// What becomes of the entry at `parts`, of `kind`, holding `target` where it is a link.
    fn lay_out(self, parts: &[&[u8]], kind: Kind, target: Option<&[u8]>) -> Layout {
        match self {
            Self::Tree => entry::lay_out(parts, kind, target),
            Self::Cache => entry::lay_out_in_cache(parts, kind, target),
            Self::UnderCache(depth) => {
                let cache = parts.get(..depth).unwrap_or(parts);
                match entry::lay_out(cache, Kind::Folder, None) {
                    Layout::HoldBack(why) => Layout::HoldBack(why),
                    Layout::Write(_) | Layout::Folder | Layout::EmptyDirectory => {
                        entry::lay_out_in_cache(parts, kind, target)
                    }
                }
            }
        }
    }
}

/// Why a file is not written where a link stands in the way.
const THROUGH_A_LINK: &str = "a directory on its way is a symbolic link";

fn download_failed(path: &RelativePath, reason: &dyn std::fmt::Display) -> ExecutorError {
    ExecutorError::Download {
        path: path.to_string(),
        reason: reason.to_string(),
    }
}

fn collect_failed(path: &RelativePath, reason: &dyn std::fmt::Display) -> ExecutorError {
    ExecutorError::Collect {
        path: path.to_string(),
        reason: reason.to_string(),
    }
}

async fn read_file(dir: &Path, path: &RelativePath) -> Result<Vec<u8>, ExecutorError> {
    tokio::fs::read(dir.join(path.as_path()))
        .await
        .map_err(|error| ExecutorError::Collect {
            path: path.to_string(),
            reason: error.to_string(),
        })
}

async fn read_into(mut receiver: pipe::Receiver, tail: Arc<Mutex<Tail>>) {
    let mut buffer = vec![0_u8; 16 * 1024];
    loop {
        match receiver.read(&mut buffer).await {
            Ok(0) | Err(_) => return,
            Ok(count) => tail
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(buffer.get(..count).unwrap_or_default()),
        }
    }
}

/// A run reports a signal as the shell does, 128 plus its number; a check reports none.
fn classify(status: ExitStatus, is_run: bool) -> End {
    match (status.code(), status.signal()) {
        (Some(code), _) => End::Exited(code),
        (None, Some(number)) if is_run => End::Exited(128 + number),
        // A status with neither a code nor a signal does not occur once the child was waited on.
        (None, number) => End::Signalled(
            number
                .and_then(|number| u8::try_from(number).ok())
                .unwrap_or(u8::MAX),
        ),
    }
}

/// Sends `signal` to every process of `group`, ignoring that none is left.
fn signal(group: Option<Pid>, signal: Signal) {
    if let Some(group) = group {
        let _ = rustix::process::kill_process_group(group, signal);
    }
}

impl LocalExecutor {
    /// Runs the job and counts the objects it took, from the server and from the cache.
    async fn run_counted(
        &self,
        job: &Job,
        mut stop: Stop,
    ) -> (Result<Execution, ExecutorError>, ObjectCounts) {
        let mut counts = ObjectCounts::default();
        let result = self.run_in_directory(job, &mut stop, &mut counts).await;
        // Partial files a killed agent left go first, then the least recently used objects.
        if let Err(error) = self.cached(ObjectCache::clean).await {
            eprintln!(
                "job {}: removing partial files from the object cache failed: {error}",
                job.id
            );
        }
        if let Err(error) = self.cached(ObjectCache::evict).await {
            eprintln!(
                "job {}: evicting from the object cache failed: {error}",
                job.id
            );
        }
        (result, counts)
    }

    async fn run_in_directory(
        &self,
        job: &Job,
        stop: &mut Stop,
        counts: &mut ObjectCounts,
    ) -> Result<Execution, ExecutorError> {
        tokio::fs::create_dir_all(&self.work_dir)
            .await
            .map_err(ExecutorError::Directory)?;
        let dir = self
            .work_dir
            .join(format!("codehub-job-{}-{}", std::process::id(), job.id));
        tokio::fs::create_dir(&dir)
            .await
            .map_err(ExecutorError::Directory)?;
        let result = self.execute(job, &dir, stop, counts).await;
        let removed = tokio::fs::remove_dir_all(&dir).await;
        match (result, removed) {
            (Ok(execution), Err(error)) => {
                eprintln!("job {}: removing {} failed: {error}", job.id, dir.display());
                Ok(execution)
            }
            (result, _) => result,
        }
    }
}

impl LocalExecutor {
    /// Makes the job's directory, fetches its files, runs its command and collects what it left,
    /// and removes the directory. Where `stop` requests one, ends the command and returns
    /// [`End::Stopped`].
    ///
    /// # Errors
    ///
    /// An [`ExecutorError`] where the directory could not be made, a file not fetched or the
    /// command not started.
    pub async fn run(&self, job: &Job, stop: Stop) -> Result<Execution, ExecutorError> {
        let (result, counts) = self.run_counted(job, stop).await;
        result.map(|execution| Execution {
            objects: Some(counts),
            ..execution
        })
    }
}

#[cfg(test)]
mod tests;
