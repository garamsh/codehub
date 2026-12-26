//! Runner pools: which jobs an organisation lets a group of runners take (ADR 0080).

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use crate::domain::checks::job::JobId;
use crate::domain::checks::runner::RegistrationId;
use crate::domain::organisation::name::{NameError, OrganisationName};
use crate::domain::organisation::repository::RepositoryId;

/// A pool: opaque, assigned by the runner registry.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct PoolId(u64);

impl PoolId {
    /// The identifier a registry assigns from `value`.
    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// The number the identifier was made from.
    #[must_use]
    pub const fn value(self) -> u64 {
        self.0
    }
}

/// The name of a pool inside its organisation: the form of an [`OrganisationName`].
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct PoolName(String);

impl PoolName {
    /// The name as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The pool of the runners registered for the whole organisation and no named pool.
    #[must_use]
    pub fn organisation_wide() -> Self {
        Self("default".to_owned())
    }

    /// The pool of the runners registered for `repository` alone and no named pool.
    #[must_use]
    pub fn of_repository(repository: RepositoryId) -> Self {
        Self(format!("repository-{}", repository.value()))
    }
}

impl FromStr for PoolName {
    type Err = NameError;

    fn from_str(text: &str) -> Result<Self, NameError> {
        // One rule for every name the outside chooses.
        let name: OrganisationName = text.parse()?;
        Ok(Self(name.as_str().to_owned()))
    }
}

impl fmt::Display for PoolName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// How far an executor separates a job from its host, weakest first.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Default)]
pub enum Isolation {
    /// The job runs in the runner's own environment.
    #[default]
    None,
    /// The job runs in a container.
    Container,
    /// The job runs in a virtual machine.
    Vm,
}

impl Isolation {
    /// The word the API and the stores use.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Container => "container",
            Self::Vm => "vm",
        }
    }
}

impl FromStr for Isolation {
    type Err = PoolWordError;

    fn from_str(text: &str) -> Result<Self, PoolWordError> {
        match text {
            "none" => Ok(Self::None),
            "container" => Ok(Self::Container),
            "vm" => Ok(Self::Vm),
            _ => Err(PoolWordError("an isolation is none, container or vm")),
        }
    }
}

/// The kinds of job a pool admits.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PoolKinds {
    /// Checks only.
    Checks,
    /// Runs only.
    Runs,
    /// Checks and runs.
    Both,
}

impl PoolKinds {
    /// Whether checks are admitted.
    #[must_use]
    pub const fn checks(self) -> bool {
        matches!(self, Self::Checks | Self::Both)
    }

    /// Whether runs are admitted.
    #[must_use]
    pub const fn runs(self) -> bool {
        matches!(self, Self::Runs | Self::Both)
    }

    /// The word the API and the stores use.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Checks => "checks",
            Self::Runs => "runs",
            Self::Both => "both",
        }
    }
}

impl FromStr for PoolKinds {
    type Err = PoolWordError;

    fn from_str(text: &str) -> Result<Self, PoolWordError> {
        match text {
            "checks" => Ok(Self::Checks),
            "runs" => Ok(Self::Runs),
            "both" => Ok(Self::Both),
            _ => Err(PoolWordError("a pool's kinds are checks, runs or both")),
        }
    }
}

/// Why text is not one of a pool's words; carries what the words are.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PoolWordError(&'static str);

impl fmt::Display for PoolWordError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for PoolWordError {}

/// The repositories of its organisation a pool admits.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum PoolRepositories {
    /// Every repository, those created later included.
    All,
    /// These alone.
    Listed(BTreeSet<RepositoryId>),
}

impl PoolRepositories {
    /// Whether `repository` is admitted.
    #[must_use]
    pub fn admits(&self, repository: RepositoryId) -> bool {
        match self {
            Self::All => true,
            Self::Listed(listed) => listed.contains(&repository),
        }
    }
}

/// What a pool admits.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PoolRules {
    /// The repositories.
    pub repositories: PoolRepositories,
    /// The kinds of job.
    pub kinds: PoolKinds,
    /// The weakest isolation a runner may state and still take its jobs.
    pub least_isolation: Isolation,
}

/// A pool of an organisation.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Pool {
    /// Names the pool to the registry.
    pub id: PoolId,
    /// Names the pool in its organisation.
    pub name: PoolName,
    /// What it admits.
    pub rules: PoolRules,
}

/// The longest instance name, in bytes: that of a DNS name.
const MAX_INSTANCE_LEN: usize = 253;

/// The name a runner process gives itself, unique among the instances of one pool.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct InstanceName(String);

impl InstanceName {
    /// The name as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for InstanceName {
    type Err = PoolWordError;

    fn from_str(text: &str) -> Result<Self, PoolWordError> {
        if text.is_empty()
            || text.len() > MAX_INSTANCE_LEN
            || !text.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return Err(PoolWordError(
                "an instance name is 1 to 253 printable ASCII bytes with no space",
            ));
        }
        Ok(Self(text.to_owned()))
    }
}

impl fmt::Display for InstanceName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// What a runner states about itself when it claims. The default is what a runner that states
/// nothing is taken to be.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct RunnerStatement {
    /// The isolation of the executor it runs jobs with.
    pub isolation: Isolation,
    /// The process's instance name; a claim without one is not recorded.
    pub instance: Option<InstanceName>,
}

/// What the server last heard from one instance of a registration.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct InstanceRecord {
    /// The registration the instance claims with.
    pub registration: RegistrationId,
    /// The instance.
    pub name: InstanceName,
    /// Its last claim or heartbeat, in seconds since 1970-01-01T00:00:00Z.
    pub seen_at: i64,
    /// The jobs it holds, oldest first.
    pub holds: Vec<JobId>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolation_orders_from_none_to_vm() {
        assert!(Isolation::None < Isolation::Container);
        assert!(Isolation::Container < Isolation::Vm);
    }

    #[test]
    fn a_pool_id_gives_back_the_number_it_was_made_from() {
        assert_eq!(PoolId::new(7).value(), 7);
    }

    #[test]
    fn a_pool_name_prints_as_its_text() {
        let name: PoolName = "linux-builders".parse().unwrap();

        assert_eq!(name.to_string(), "linux-builders");
    }

    #[test]
    fn each_isolation_reads_back_from_its_word() {
        for (isolation, word) in [
            (Isolation::None, "none"),
            (Isolation::Container, "container"),
            (Isolation::Vm, "vm"),
        ] {
            assert_eq!(isolation.as_str(), word);
            assert_eq!(word.parse(), Ok(isolation));
        }
    }

    #[test]
    fn an_isolation_word_outside_the_three_is_refused_naming_them() {
        let refused = "docker".parse::<Isolation>().unwrap_err();

        assert_eq!(refused.to_string(), "an isolation is none, container or vm");
        // Control: one of the three is taken.
        assert_eq!("container".parse(), Ok(Isolation::Container));
    }

    #[test]
    fn each_pool_kinds_reads_back_from_its_word() {
        for (kinds, word) in [
            (PoolKinds::Checks, "checks"),
            (PoolKinds::Runs, "runs"),
            (PoolKinds::Both, "both"),
        ] {
            assert_eq!(kinds.as_str(), word);
            assert_eq!(word.parse(), Ok(kinds));
        }
    }

    #[test]
    fn a_pool_kinds_word_outside_the_three_is_refused_naming_them() {
        let refused = "jobs".parse::<PoolKinds>().unwrap_err();

        assert_eq!(
            refused.to_string(),
            "a pool's kinds are checks, runs or both"
        );
        // Control: one of the three is taken.
        assert_eq!("runs".parse(), Ok(PoolKinds::Runs));
    }

    #[test]
    fn a_pool_admits_checks_and_runs_as_its_kinds_say() {
        for (kinds, checks, runs) in [
            (PoolKinds::Checks, true, false),
            (PoolKinds::Runs, false, true),
            (PoolKinds::Both, true, true),
        ] {
            assert_eq!((kinds.checks(), kinds.runs()), (checks, runs), "{kinds:?}");
        }
    }

    #[test]
    fn an_instance_name_may_be_a_host_name_but_not_hold_a_space() {
        assert!("Runner-1.example".parse::<InstanceName>().is_ok());
        assert!("a b".parse::<InstanceName>().is_err());
        assert!("".parse::<InstanceName>().is_err());
    }
}
