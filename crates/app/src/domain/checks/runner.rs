//! Runner registrations: the principals an organisation lets take checks, and which checks they
//! may take (ADR 0034).

use std::collections::BTreeSet;
use std::fmt;

use crate::domain::checks::job::Job;
use crate::domain::checks::pool::{
    Isolation, Pool, PoolKinds, PoolName, PoolRepositories, PoolRules,
};
use crate::domain::checks::run::NewRun;
use crate::domain::organisation::name::{Label, OrganisationName};
use crate::domain::organisation::principal::PrincipalId;
use crate::domain::organisation::repository::RepositoryId;

/// A registration: opaque, assigned by the runner registry.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct RegistrationId(u64);

impl RegistrationId {
    /// The identifier a registry assigns from `value`; distinct values are distinct
    /// registrations.
    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// The number the identifier was made from; [`RegistrationId::new`] of it is this
    /// identifier.
    #[must_use]
    pub const fn value(self) -> u64 {
        self.0
    }
}

impl fmt::Display for RegistrationId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// The pool a new registration joins.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Placement {
    /// A pool the organisation has.
    Pool(PoolName),
    /// No named pool, for every repository: the pool `default`, made where it is missing.
    Organisation,
    /// No named pool, for one repository: the pool `repository-<id>`, made where it is missing.
    Repository(RepositoryId),
}

impl Placement {
    /// The pool's name, and what it admits where the placement makes it.
    #[must_use]
    pub fn target(&self) -> (PoolName, Option<PoolRules>) {
        let rules = |repositories| PoolRules {
            repositories,
            kinds: PoolKinds::Both,
            least_isolation: Isolation::None,
        };
        match self {
            Self::Pool(name) => (name.clone(), None),
            Self::Organisation => (
                PoolName::organisation_wide(),
                Some(rules(PoolRepositories::All)),
            ),
            Self::Repository(repository) => (
                PoolName::of_repository(*repository),
                Some(rules(PoolRepositories::Listed(BTreeSet::from([
                    *repository,
                ])))),
            ),
        }
    }
}

/// What a registration says before the registry has given it an identifier.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct NewRegistration {
    /// The organisation whose jobs the principal may take.
    pub organisation: OrganisationName,
    /// The pool it joins.
    pub placement: Placement,
    /// The runner.
    pub principal: PrincipalId,
    /// What the runner offers; a job is taken only by a runner that offers all its labels.
    pub labels: BTreeSet<Label>,
}

/// A principal registered as a runner.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Registration {
    /// Names the registration.
    pub id: RegistrationId,
    /// The organisation it is registered in.
    pub organisation: OrganisationName,
    /// The runner.
    pub principal: PrincipalId,
    /// What the runner offers.
    pub labels: BTreeSet<Label>,
    /// The pool it serves, as the pool is now.
    pub pool: Pool,
}

impl Registration {
    /// Whether this registration may take `job`: the job is of its organisation, its pool admits
    /// checks and the job's repository, and the runner offers every label the check requires.
    #[must_use]
    pub fn matches(&self, job: &Job) -> bool {
        self.pool.rules.kinds.checks()
            && self.organisation == job.organisation
            && self.pool.rules.repositories.admits(job.repository)
            && job.check.labels.is_subset(&self.labels)
    }

    /// Whether this registration may take `run`, by the rule of [`Registration::matches`] with
    /// the pool admitting runs.
    #[must_use]
    pub fn takes_run(&self, run: &NewRun) -> bool {
        self.pool.rules.kinds.runs()
            && self.organisation == run.organisation
            && self.pool.rules.repositories.admits(run.repository)
            && run.labels.is_subset(&self.labels)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::checks::check::{CheckDefinition, Command, Timeout};
    use crate::domain::checks::job::{JobState, JobTimes};
    use crate::domain::checks::pool::{Isolation, PoolId, PoolKinds, PoolRepositories, PoolRules};
    use crate::domain::checks::run::NewRun;
    use crate::domain::store::address::Address;
    use crate::domain::store::path::Prefix;

    fn job(organisation: &str, repository: u64, labels: &[&str]) -> Job {
        Job {
            id: crate::domain::checks::job::JobId::new(1),
            organisation: organisation.parse().unwrap(),
            repository: RepositoryId::new(repository),
            changeset: Address::of(b"x"),
            check: CheckDefinition::new(
                "unit".parse().unwrap(),
                Command::new("true").unwrap(),
                labels.iter().map(|l| l.parse().unwrap()).collect(),
                true,
                Timeout::default_timeout(),
            ),
            state: JobState::Queued,
            key: None,
            output_tree: None,
            runner: None,
            exit_code: None,
            output: Vec::new(),
            revert: None,
            times: JobTimes::default(),
        }
    }

    fn registration(repository: Option<u64>, labels: &[&str]) -> Registration {
        let repositories = repository.map_or(PoolRepositories::All, |id| {
            PoolRepositories::Listed(BTreeSet::from([RepositoryId::new(id)]))
        });
        Registration {
            id: RegistrationId::new(1),
            organisation: "acme".parse().unwrap(),
            principal: PrincipalId::new_v7(1, [1; 10]),
            labels: labels.iter().map(|l| l.parse().unwrap()).collect(),
            pool: Pool {
                id: PoolId::new(1),
                name: PoolName::organisation_wide(),
                rules: PoolRules {
                    repositories,
                    kinds: PoolKinds::Both,
                    least_isolation: Isolation::None,
                },
            },
        }
    }

    #[test]
    fn a_pool_of_one_kind_admits_only_it() {
        let mut checks = registration(None, &[]);
        checks.pool.rules.kinds = PoolKinds::Checks;
        assert!(checks.matches(&job("acme", 1, &[])));
        assert!(!checks.takes_run(&run("acme", 1, &[])));
        let mut runs = registration(None, &[]);
        runs.pool.rules.kinds = PoolKinds::Runs;
        assert!(!runs.matches(&job("acme", 1, &[])));
        assert!(runs.takes_run(&run("acme", 1, &[])));
    }

    #[test]
    fn a_registration_takes_jobs_of_its_organisation_whose_labels_it_offers() {
        let all = registration(None, &["linux", "gpu"]);
        assert!(all.matches(&job("acme", 1, &[])));
        assert!(all.matches(&job("acme", 2, &["linux"])));
        assert!(!all.matches(&job("acme", 2, &["linux", "arm"])));
        assert!(!all.matches(&job("other", 1, &[])));
    }

    #[test]
    fn a_registration_of_one_repository_takes_only_its_jobs() {
        let one = registration(Some(1), &[]);
        assert!(one.matches(&job("acme", 1, &[])));
        assert!(!one.matches(&job("acme", 2, &[])));
    }

    fn run(organisation: &str, repository: u64, labels: &[&str]) -> NewRun {
        NewRun {
            organisation: organisation.parse().unwrap(),
            repository: RepositoryId::new(repository),
            principal: PrincipalId::new_v7(1, [2; 10]),
            actor: None,
            scope: None,
            draft: "work".parse().unwrap(),
            instance: crate::domain::workspaces::draft::Instance::new(1),
            version: 0,
            base: None,
            command: Command::new("true").unwrap(),
            prefix: Prefix::whole(),
            add: BTreeSet::new(),
            outputs: BTreeSet::new(),
            labels: labels.iter().map(|l| l.parse().unwrap()).collect(),
            timeout: Timeout::default_timeout(),
            files: std::collections::BTreeMap::new(),
            caches: std::collections::BTreeMap::new(),
        }
    }

    #[test]
    fn a_registration_takes_runs_of_its_organisation_whose_labels_it_offers() {
        let all = registration(None, &["linux", "gpu"]);
        assert!(all.takes_run(&run("acme", 1, &[])));
        assert!(all.takes_run(&run("acme", 2, &["linux"])));
        assert!(!all.takes_run(&run("acme", 2, &["linux", "arm"])));
        assert!(!all.takes_run(&run("other", 1, &[])));
    }

    #[test]
    fn a_registration_of_one_repository_takes_only_its_runs() {
        let one = registration(Some(1), &["linux"]);
        assert!(one.takes_run(&run("acme", 1, &["linux"])));
        assert!(!one.takes_run(&run("acme", 2, &["linux"])));
        assert!(!one.takes_run(&run("other", 1, &["linux"])));
        assert!(!one.takes_run(&run("acme", 1, &["arm"])));
    }
}
