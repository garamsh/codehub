//! A claim learns each file's size and address without reading any blob's bytes, and a report
//! asks nothing of the files its job was sent.

#[cfg(test)]
pub mod common;

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use adapter_memory::MemoryObjectStore;
use app::domain::checks::check::{Command, Timeout};
use app::domain::checks::job::{End, JobId, JobResult, Outcome, Produced, ProducedFile};
use app::domain::checks::run::{ObjectCounts, RunOutcome, RunReport, RunSettings};
use app::domain::organisation::repository::RepositoryId;
use app::domain::store::address::Address;
use app::domain::store::file::{File, FileKind};
use app::domain::store::upload::HeldBy;
use app::port::driven::checks::check_definitions::CheckDefinitions;
use app::port::driven::store::content_holds::ContentHolds;
use app::port::driven::store::object_store::{
    Grant, Holder, ObjectStore, ObjectStoreError, Written,
};
use app::port::driving::checks::job_api::{AgentReport, JobApi};
use app::port::driving::checks::jobs::Jobs;
use app::port::driving::checks::runs::{Runs, StartRun};
use app::use_case::checks::jobs::{JobsAdapters, JobsService};
use app::use_case::checks::post_land_checks::{PostLandChecks, PostLandChecksAdapters};
use app::use_case::ledger::landing_attempts::LandingAttempts;
use common::Harness;
use test_support::contract::runner_deployment::{
    RunnerDeployment, Spec, check, definitions, land, land_checks_with, organisation, runner, text,
};
use test_support::contract::{Deployment, draft};

/// An object store that answers as the memory store does, counts the reads of bytes and records
/// the objects whose size is asked.
struct CountingObjects {
    inner: Arc<MemoryObjectStore>,
    gets: AtomicU32,
    sizes: Mutex<Vec<Address>>,
}

impl CountingObjects {
    fn new(inner: Arc<MemoryObjectStore>) -> Self {
        Self {
            inner,
            gets: AtomicU32::new(0),
            sizes: Mutex::default(),
        }
    }

    /// The reads of bytes and the sizes asked since the last call.
    fn take(&self) -> (u32, Vec<Address>) {
        let sizes = std::mem::take(&mut *self.sizes.lock().unwrap_or_else(PoisonError::into_inner));
        (self.gets.swap(0, Ordering::SeqCst), sizes)
    }
}

#[async_trait::async_trait]
impl ObjectStore for CountingObjects {
    async fn written(
        &self,
        repository: RepositoryId,
        after: Option<Address>,
        limit: usize,
    ) -> Result<Vec<Written>, ObjectStoreError> {
        self.inner.written(repository, after, limit).await
    }

    async fn remove(
        &self,
        repository: RepositoryId,
        addresses: &[Address],
    ) -> Result<(), ObjectStoreError> {
        self.inner.remove(repository, addresses).await
    }

    async fn put(
        &self,
        repository: RepositoryId,
        bytes: Vec<u8>,
    ) -> Result<Address, ObjectStoreError> {
        self.inner.put(repository, bytes).await
    }

    async fn get(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<Vec<u8>, ObjectStoreError> {
        self.gets.fetch_add(1, Ordering::SeqCst);
        self.inner.get(repository, address).await
    }

    async fn size(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<u64, ObjectStoreError> {
        self.sizes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(address);
        self.inner.size(repository, address).await
    }

    async fn exists(
        &self,
        repository: RepositoryId,
        address: Address,
    ) -> Result<bool, ObjectStoreError> {
        self.inner.exists(repository, address).await
    }

    async fn download_grant(
        &self,
        repository: RepositoryId,
        address: Address,
        holder: Holder,
    ) -> Result<Grant, ObjectStoreError> {
        self.inner.download_grant(repository, address, holder).await
    }

    async fn remove_batch(&self, repository: RepositoryId) -> Result<u64, ObjectStoreError> {
        self.inner.remove_batch(repository).await
    }
}

#[tokio::test]
async fn a_claim_reads_no_blob_bytes_and_carries_each_files_size_and_address() {
    let harness = Harness::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let specs = [check("unit")];
    let body = text(&specs);
    harness.teach(&body, Ok(definitions(&specs)));
    let file = harness.definitions().file().to_string();
    land(
        &repo,
        &ada,
        "work",
        &[(&file, &body), ("src/a.txt", "hello")],
    )
    .await
    .unwrap();
    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    let objects = Arc::new(CountingObjects::new(harness.objects.clone()));
    let jobs = jobs_over(&harness, objects.clone());
    let claimed = jobs.claim(&bot, 0).await.unwrap().unwrap();

    assert_eq!(claimed.files.len(), 2);
    let a = claimed
        .files
        .iter()
        .find(|f| f.path.to_string() == "src/a.txt")
        .unwrap();
    assert_eq!(a.size, 5);
    assert_eq!(a.address, Address::of(b"hello"));
    assert_eq!(objects.take().0, 0);
}

/// The jobs of `harness`, over `objects` in place of its store.
fn jobs_over(harness: &Harness, objects: Arc<CountingObjects>) -> JobsService {
    let checks = Arc::new(PostLandChecks::new(
        PostLandChecksAdapters {
            objects: objects.clone(),
            derived: harness.derived.clone(),
            commits: harness.commits.clone(),
            holds: harness.holds.clone(),
            landings: harness.landings(),
            log: harness.log.clone(),
            directory: harness.directory.clone(),
            queue: harness.queue.clone(),
            planning: harness.planning.clone(),
            definitions: harness.definitions.clone(),
            owed: harness.owed.clone(),
            positions: harness.positions.clone(),
        },
        LandingAttempts::default(),
    ));
    JobsService::new(
        JobsAdapters {
            registry: harness.registry.clone(),
            queue: harness.queue.clone(),
            planning: harness.planning.clone(),
            cache_refs: harness.cache_refs.clone(),
            objects,
            incoming: harness.objects.clone(),
            holds: harness.holds.clone(),
            derived: harness.derived.clone(),
            log: harness.log.clone(),
            drafts: harness.drafts.clone(),
            authorisation: harness.authorisation.clone(),
            directory: harness.directory.clone(),
            principals: harness.principals.clone(),
        },
        checks,
        30,
    )
}

/// The file at `path` holding `bytes`, which the store holds under an upload `job` accepted.
#[cfg(test)]
async fn made(
    harness: &Harness,
    repository: RepositoryId,
    job: JobId,
    path: &str,
    bytes: &[u8],
) -> ProducedFile {
    let content = harness
        .objects
        .put(repository, bytes.to_vec())
        .await
        .unwrap();
    harness
        .holds
        .hold(repository, &HeldBy::Job(job), &[content], 0)
        .await
        .unwrap();
    ProducedFile {
        path: path.parse().unwrap(),
        file: File {
            chunked: false,
            kind: FileKind::Regular,
            content,
        },
    }
}

/// A job agent's report asks the size of the files it names and of none it was sent; a runner's,
/// which names none, reads nothing of what its job was sent, its cache included (issue #502).
#[tokio::test]
async fn a_report_asks_nothing_of_the_files_its_job_was_sent() {
    let harness = Harness::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let folders: &[(&str, &[Spec])] = &[(
        "lib",
        &[check("build")
            .reading(&["src/**"])
            .producing(&["dist"])
            .caching(&["target"])],
    )];
    land_checks_with(
        &repo,
        &ada,
        "first",
        folders,
        &[("lib/src/a", "1\n"), ("lib/src/b", "2\n")],
    )
    .await;
    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    let objects = Arc::new(CountingObjects::new(harness.objects.clone()));
    let jobs = jobs_over(&harness, objects.clone());

    let first = jobs.claim(&bot, 0).await.unwrap().unwrap();
    assert_eq!(first.files.len(), 2);
    let produced = Produced {
        outputs: vec![made(&harness, repo.id, first.job.id, "lib/dist/out", b"out\n").await],
        caches: vec![
            made(
                &harness,
                repo.id,
                first.job.id,
                "lib/target/kept",
                b"kept\n",
            )
            .await,
        ],
    };
    let named: Vec<Address> = produced
        .outputs
        .iter()
        .chain(&produced.caches)
        .map(|file| file.file.content)
        .collect();
    objects.take();
    let report = AgentReport::Check {
        end: End::Exited(0),
        output: Vec::new(),
        produced,
    };
    jobs.report_job(first.job.id, &first.token, report, 1)
        .await
        .unwrap();
    let (_, sizes) = objects.take();
    assert_eq!(sizes, named, "only what the report names");

    land(&repo, &ada, "second", &[("lib/src/a", "3\n")])
        .await
        .unwrap();
    let second = jobs.claim(&bot, 2).await.unwrap().unwrap();
    // The control: the job is sent its cache, which a read of what it was sent walks.
    assert!(
        second
            .files
            .iter()
            .any(|file| file.path.to_string() == "lib/target/kept")
    );
    objects.take();
    let passed = JobResult {
        outcome: Outcome::Passed,
        exit_code: Some(0),
        output: Vec::new(),
    };
    jobs.report(&bot, second.job.id, passed, Produced::default(), 3)
        .await
        .unwrap();
    assert_eq!(objects.take(), (0, Vec::new()));
}

/// A runner's report of a run, which names no object, reads nothing of what the run was sent, its
/// cache included, as a runner's report of a check's job does not (issue #502).
#[tokio::test]
async fn a_runners_report_of_a_run_asks_nothing_of_what_it_was_sent() {
    let harness = Harness::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let run_file = "caches = [\"target\"]";
    repo.stage(&ada, &draft("work"), &[(".codehub/run.toml", run_file)])
        .await;
    harness.teach_run(
        run_file,
        Ok(RunSettings {
            caches: ["target".parse().unwrap()].into(),
            labels: Default::default(),
            timeout: Timeout::new(600).unwrap(),
        }),
    );
    let bot = runner(&harness, &ada, &organisation("acme"), "bot", &[]).await;
    let runs = harness.assembly().runs();
    let work = draft("work");
    let start = || {
        runs.start(
            &ada,
            repo.id,
            &work,
            StartRun {
                command: Command::new("make").unwrap(),
                prefix: None,
                add: Default::default(),
                outputs: Default::default(),
            },
        )
    };
    let report = |outcome, caches| RunReport {
        outcome,
        exit_code: None,
        stdout: None,
        stderr: None,
        objects: ObjectCounts::default(),
        outputs: Vec::new(),
        caches,
        changes: Default::default(),
        refused: Vec::new(),
    };
    let first = start().await.unwrap();
    harness.jobs().claim_run(&bot, 0).await.unwrap().unwrap();
    let kept = repo.upload_for_job(first.id.value(), "kept\n").await;
    let cache = vec![ProducedFile {
        path: "target/kept".parse().unwrap(),
        file: File {
            chunked: false,
            kind: FileKind::Regular,
            content: kept,
        },
    }];
    harness
        .jobs()
        .report_run(&bot, first.id, report(RunOutcome::Exited, cache), 1)
        .await
        .unwrap();

    let second = start().await.unwrap();
    let objects = Arc::new(CountingObjects::new(harness.objects.clone()));
    let jobs = jobs_over(&harness, objects.clone());
    let claimed = jobs.claim_run(&bot, 2).await.unwrap().unwrap();
    // The control: the run is sent its cache, which a read of what it was sent walks.
    assert_eq!(claimed.run.id, second.id);
    assert_eq!(claimed.caches.len(), 1);
    assert_eq!(claimed.caches[0].files.len(), 1);
    objects.take();
    jobs.report_run(
        &bot,
        second.id,
        report(RunOutcome::ExecutorFailed, Vec::new()),
        3,
    )
    .await
    .unwrap();
    assert_eq!(objects.take(), (0, Vec::new()));
}
