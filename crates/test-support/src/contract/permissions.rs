//! The self-managed authorisation's teams, public repositories and the `propose` action, with its
//! proposal refs (ADR 0105), through the driving ports.

use std::sync::Arc;

use crate::contract::{Deployment, Repo, draft};
use app::domain::ledger::changeset::Change;
use app::domain::ledger::proposal::ProposalName;
use app::domain::ledger::release::ReleaseName;
use app::domain::organisation::name::{OrganisationName, TeamName};
use app::domain::organisation::principal::Caller;
use app::domain::store::address::Address;
use app::domain::store::file::{File, FileKind};
use app::domain::store::path::{Path, Prefix};
use app::port::driven::ledger::changeset_log::{ChangesetLog, Ref};
use app::port::driven::organisation::authorisation_decision::{
    Action, AuthorisationDecision, AuthorisationError, Decision, Resource,
};
use app::port::driven::organisation::membership::{Access, MembershipError, Role};
use app::port::driving::organisation::AccessError;
use app::port::driving::organisation::members::{Members, MembersError};
use app::port::driving::organisation::repositories::Repositories;
use app::port::driving::workspaces::source_control::{
    LandError, Landing, ProposalError, ReleaseChange, SourceControl, SourceControlError,
};
use app::use_case::organisation::administration::Administration;
use app::use_case::organisation::members::{MembersAdapters, MembersService};
use app::use_case::workspaces::source_control::{SourceControlAdapters, SourceControlService};

fn acme() -> OrganisationName {
    "acme".parse().unwrap()
}

fn team(name: &str) -> TeamName {
    name.parse().unwrap()
}

fn proposal(name: &str) -> ProposalName {
    name.parse().unwrap()
}

/// A prefix over the path `path`; empty is the whole repository.
fn prefix(path: &str) -> Prefix {
    if path.is_empty() {
        Prefix::whole()
    } else {
        Prefix::from(path.parse::<Path>().unwrap())
    }
}

/// The members port over the harness's adapters.
pub(crate) fn members<H: Deployment>(harness: &H) -> MembersService {
    MembersService::new(
        MembersAdapters {
            directory: harness.directory().clone(),
            authorisation: harness.authorisation().clone(),
            membership: harness.membership().clone(),
            principals: harness.principals().clone(),
        },
        Administration::BuiltIn,
    )
}

/// Makes `member` a member of `acme` with no grant, as `admin`.
pub(crate) async fn add_member<H: Deployment>(harness: &H, admin: &Caller, member: &Caller) {
    members(harness)
        .add_member(admin, &acme(), member.principal().id(), Role::Member)
        .await
        .unwrap();
}

/// Gives `member` `access` on the whole of `app`, as `admin`.
pub(crate) async fn grant<H: Deployment>(
    harness: &H,
    admin: &Caller,
    member: &Caller,
    access: Access,
) {
    members(harness)
        .add_grant(
            admin,
            &acme(),
            member.principal().id(),
            &"app".parse().unwrap(),
            Prefix::whole(),
            access,
        )
        .await
        .unwrap();
}

/// Takes from `member` `access` on the whole of `app`, as `admin`.
pub(crate) async fn revoke<H: Deployment>(
    harness: &H,
    admin: &Caller,
    member: &Caller,
    access: Access,
) {
    revoke_through(&members(harness), admin, member, access).await;
}

/// The same through `members`.
pub(crate) async fn revoke_through(
    members: &MembersService,
    admin: &Caller,
    member: &Caller,
    access: Access,
) {
    members
        .remove_grant(
            admin,
            &acme(),
            member.principal().id(),
            &"app".parse().unwrap(),
            Prefix::whole(),
            access,
        )
        .await
        .unwrap();
}

/// Stages a regular file `content` at `path` in `caller`'s draft `name`.
async fn try_stage<H: Deployment>(
    harness: &H,
    repo: &Repo<'_, H>,
    caller: &Caller,
    name: &str,
    path: &str,
    content: &str,
) -> Result<(), SourceControlError> {
    let content: Address = repo.upload_for(caller, &draft(name), content).await;
    harness
        .source_control()
        .stage(
            caller,
            repo.id,
            &draft(name),
            path.parse().unwrap(),
            Change::File(File {
                chunked: false,
                kind: FileKind::Regular,
                content,
            }),
            Vec::new(),
        )
        .await
}

/// Points `proposal/<name>` at a changeset of `caller`'s draft `from`.
async fn propose<H: Deployment>(
    harness: &H,
    repo: &Repo<'_, H>,
    caller: &Caller,
    name: &str,
    from: &str,
    expected: Option<Address>,
) -> Result<Address, SourceControlError> {
    harness
        .source_control()
        .put_proposal_ref(
            caller,
            repo.id,
            &proposal(name),
            &draft(from),
            expected,
            Landing {
                message: String::new(),
                timestamp: 0,
            },
        )
        .await
}

fn denied(action: Action) -> SourceControlError {
    SourceControlError::Access(AccessError::Denied(action))
}

fn paths_denied(access: Access, paths: &[&str]) -> SourceControlError {
    SourceControlError::Access(AccessError::PathsDenied {
        access,
        paths: paths.iter().map(|path| path.parse().unwrap()).collect(),
    })
}

/// A team's grant reaches each member in the team, and no one else.
pub async fn a_team_grant_reaches_each_member_in_the_team_and_no_one_else<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let bob = harness.caller("bob").await;
    let cy = harness.caller("cy").await;
    let repo = harness.repository(&ada, "acme").await;
    add_member(&harness, &ada, &bob).await;
    add_member(&harness, &ada, &cy).await;
    let members = members(&harness);
    let app = "app".parse().unwrap();
    members
        .create_team(&ada, &acme(), &team("web"))
        .await
        .unwrap();
    members
        .add_team_member(&ada, &acme(), &team("web"), bob.principal().id())
        .await
        .unwrap();
    members
        .add_team_grant(
            &ada,
            &acme(),
            &team("web"),
            &app,
            prefix("src"),
            Access::Write,
        )
        .await
        .unwrap();

    // The member in the team writes where the team's grant reaches, and nowhere else.
    repo.stage(&bob, &draft("work"), &[("src/a", "a\n")]).await;
    assert!(repo.land(&bob, &draft("work"), "work").await.is_ok());
    assert_eq!(repo.read("src/a").await.as_deref(), Some("a\n"));
    assert_eq!(
        try_stage(&harness, &repo, &bob, "beyond", "docs/b", "b").await,
        Err(paths_denied(Access::Write, &["docs/b"]))
    );
    // Control: a member outside the team holds nothing; it does not even see the repository.
    assert_eq!(
        try_stage(&harness, &repo, &cy, "work", "src/c", "c").await,
        Err(SourceControlError::Access(AccessError::RepositoryNotFound(
            repo.id
        )))
    );

    // Taken out of the team, the member holds nothing either.
    members
        .remove_team_member(&ada, &acme(), &team("web"), bob.principal().id())
        .await
        .unwrap();
    assert_eq!(
        try_stage(&harness, &repo, &bob, "again", "src/a", "a2").await,
        Err(SourceControlError::Access(AccessError::RepositoryNotFound(
            repo.id
        )))
    );
}

/// A principal leaves every team when it leaves the organisation, and a team that is gone grants
/// nothing.
pub async fn a_principal_leaves_its_teams_with_the_organisation<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let bob = harness.caller("bob").await;
    let cy = harness.caller("cy").await;
    let repo = harness.repository(&ada, "acme").await;
    add_member(&harness, &ada, &bob).await;
    add_member(&harness, &ada, &cy).await;
    let members = members(&harness);
    let app = "app".parse().unwrap();
    members
        .create_team(&ada, &acme(), &team("web"))
        .await
        .unwrap();
    for member in [&bob, &cy] {
        members
            .add_team_member(&ada, &acme(), &team("web"), member.principal().id())
            .await
            .unwrap();
    }
    members
        .add_team_grant(
            &ada,
            &acme(),
            &team("web"),
            &app,
            Prefix::whole(),
            Access::Write,
        )
        .await
        .unwrap();
    assert_eq!(
        try_stage(&harness, &repo, &bob, "work", "a", "a").await,
        Ok(())
    );

    members
        .remove_member(&ada, &acme(), bob.principal().id())
        .await
        .unwrap();
    add_member(&harness, &ada, &bob).await;

    // Back as a member, it is in no team, while the one who stayed still writes through it.
    assert_eq!(
        try_stage(&harness, &repo, &bob, "again", "a", "a").await,
        Err(SourceControlError::Access(AccessError::RepositoryNotFound(
            repo.id
        )))
    );
    assert_eq!(
        try_stage(&harness, &repo, &cy, "work", "b", "b").await,
        Ok(())
    );

    members
        .delete_team(&ada, &acme(), &team("web"))
        .await
        .unwrap();
    assert_eq!(
        try_stage(&harness, &repo, &cy, "more", "c", "c").await,
        Err(SourceControlError::Access(AccessError::RepositoryNotFound(
            repo.id
        )))
    );
}

/// Only a member may be put in a team, only a team that exists takes one, and only an admin
/// administers teams.
pub async fn a_team_takes_only_members_and_only_an_admin_administers_it<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let bob = harness.caller("bob").await;
    let eve = harness.caller("eve").await;
    let _repo = harness.repository(&ada, "acme").await;
    add_member(&harness, &ada, &bob).await;
    let members = members(&harness);
    members
        .create_team(&ada, &acme(), &team("web"))
        .await
        .unwrap();
    // Creating it again keeps it as it is.
    members
        .create_team(&ada, &acme(), &team("web"))
        .await
        .unwrap();

    assert_eq!(
        members
            .add_team_member(&ada, &acme(), &team("web"), eve.principal().id())
            .await,
        Err(MembersError::Membership(MembershipError::NotAMember(
            eve.principal().id()
        )))
    );
    assert_eq!(
        members
            .add_team_member(&ada, &acme(), &team("ops"), bob.principal().id())
            .await,
        Err(MembersError::Membership(MembershipError::NoSuchTeam(team(
            "ops"
        ))))
    );
    assert_eq!(
        members.delete_team(&ada, &acme(), &team("ops")).await,
        Err(MembersError::Membership(MembershipError::NoSuchTeam(team(
            "ops"
        ))))
    );
    assert_eq!(
        members.create_team(&bob, &acme(), &team("ops")).await,
        Err(MembersError::Access(AccessError::Denied(
            Action::AdministerMembers
        )))
    );
    // Control: the member goes into the team that exists.
    assert_eq!(
        members
            .add_team_member(&ada, &acme(), &team("web"), bob.principal().id())
            .await,
        Ok(())
    );
}

/// Every principal reads a public repository, and none writes it for that.
pub async fn every_principal_reads_a_public_repository_and_writes_none_of_it<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let bob = harness.caller("bob").await;
    let eve = harness.caller("eve").await;
    let repo = harness.repository(&ada, "acme").await;
    repo.stage(&ada, &draft("seed"), &[("a", "a\n")]).await;
    repo.land(&ada, &draft("seed"), "seed").await.unwrap();
    let source_control = harness.source_control();
    let path: Path = "a".parse().unwrap();
    let app = "app".parse().unwrap();
    let not_found = SourceControlError::Access(AccessError::RepositoryNotFound(repo.id));
    // Control: a principal that is no member reads nothing of a private repository.
    assert_eq!(
        source_control
            .read_file(&eve, repo.id, None, &path)
            .await
            .err(),
        Some(not_found.clone())
    );

    members(&harness)
        .set_public(&ada, &acme(), &app, true)
        .await
        .unwrap();

    assert!(
        source_control
            .read_file(&eve, repo.id, None, &path)
            .await
            .is_ok()
    );
    assert_eq!(
        harness
            .repositories()
            .find_repository(&eve, &acme(), &app)
            .await,
        Ok(repo.id)
    );
    assert_eq!(
        try_stage(&harness, &repo, &eve, "work", "b", "b").await,
        Err(paths_denied(Access::Write, &["b"]))
    );
    // Only an admin makes a repository public or private.
    add_member(&harness, &ada, &bob).await;
    assert_eq!(
        members(&harness)
            .set_public(&bob, &acme(), &app, false)
            .await,
        Err(MembersError::Access(AccessError::Denied(
            Action::AdministerMembers
        )))
    );

    members(&harness)
        .set_public(&ada, &acme(), &app, false)
        .await
        .unwrap();
    assert_eq!(
        source_control
            .read_file(&eve, repo.id, None, &path)
            .await
            .err(),
        Some(not_found)
    );
}

/// A repository's whole contents are read under a `read` or `write` grant on the empty prefix, by
/// an admin, and by every principal where the repository is public; grants that cover every file it
/// holds but not the empty prefix do not read them, and only `read` is asked of them (ADR 0123).
pub async fn the_whole_contents_are_read_only_under_the_empty_prefix<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let bob = harness.caller("bob").await;
    let eve = harness.caller("eve").await;
    let repo = harness.repository(&ada, "acme").await;
    repo.stage(&ada, &draft("seed"), &[("src/a", "a\n"), ("docs/b", "b\n")])
        .await;
    repo.land(&ada, &draft("seed"), "seed").await.unwrap();
    add_member(&harness, &ada, &bob).await;
    for folder in ["src", "docs"] {
        members(&harness)
            .add_grant(
                &ada,
                &acme(),
                bob.principal().id(),
                &"app".parse().unwrap(),
                prefix(folder),
                Access::Read,
            )
            .await
            .unwrap();
    }
    let contents = Resource::Contents {
        organisation: acme(),
        name: "app".parse().unwrap(),
        repository: repo.id,
    };
    let decide = |caller: &Caller, action: Action| {
        let caller = caller.clone();
        let contents = contents.clone();
        let authorisation = harness.authorisation().clone();
        async move {
            authorisation
                .decide(&caller, action, &contents)
                .await
                .unwrap()
        }
    };

    assert_eq!(decide(&bob, Action::Read).await, Decision::Deny);
    assert_eq!(decide(&eve, Action::Read).await, Decision::Deny);
    // Control: the same grants read each file there is.
    for file in ["src/a", "docs/b"] {
        let resource = Resource::Path {
            organisation: acme(),
            name: "app".parse().unwrap(),
            repository: repo.id,
            path: file.parse().unwrap(),
        };
        assert_eq!(
            harness
                .authorisation()
                .decide(&bob, Action::Read, &resource)
                .await,
            Ok(Decision::Allow)
        );
    }
    assert_eq!(decide(&ada, Action::Read).await, Decision::Allow);
    assert_eq!(decide(&ada, Action::Write).await, Decision::Deny);

    grant(&harness, &ada, &bob, Access::Write).await;
    assert_eq!(decide(&bob, Action::Read).await, Decision::Allow);
    assert_eq!(decide(&bob, Action::Write).await, Decision::Deny);

    members(&harness)
        .set_public(&ada, &acme(), &"app".parse().unwrap(), true)
        .await
        .unwrap();
    assert_eq!(decide(&eve, Action::Read).await, Decision::Allow);
}

/// `propose` lets a reader work in its draft and move proposal refs, and nothing else: it lands
/// nothing and moves no release ref.
pub async fn propose_moves_proposal_refs_and_lands_nothing<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let bob = harness.caller("bob").await;
    let repo = harness.repository(&ada, "acme").await;
    repo.stage(&ada, &draft("seed"), &[("a", "a\n")]).await;
    let seed = repo.land(&ada, &draft("seed"), "seed").await.unwrap();
    add_member(&harness, &ada, &bob).await;
    grant(&harness, &ada, &bob, Access::Read).await;

    // Control: a reader without `propose` neither drafts nor proposes.
    assert_eq!(
        try_stage(&harness, &repo, &bob, "fix", "a", "b\n").await,
        Err(paths_denied(Access::Write, &["a"]))
    );
    assert_eq!(
        propose(&harness, &repo, &bob, "fix", "fix", None).await,
        Err(denied(Action::Propose))
    );

    grant(&harness, &ada, &bob, Access::Propose).await;
    assert_eq!(
        try_stage(&harness, &repo, &bob, "fix", "a", "b\n").await,
        Ok(())
    );
    let proposed = propose(&harness, &repo, &bob, "fix", "fix", None)
        .await
        .unwrap();

    assert_eq!(
        harness
            .log()
            .read_ref(repo.id, Ref::Proposal(proposal("fix")))
            .await
            .unwrap(),
        Some(proposed)
    );
    let refs = harness.source_control().refs(&bob, repo.id).await.unwrap();
    assert_eq!(
        refs.proposals.into_iter().collect::<Vec<_>>(),
        vec![(proposal("fix"), proposed)]
    );
    // The proposal is a changeset on the draft's base; `main` stays where it was.
    let changeset = harness.log().get(repo.id, proposed).await.unwrap();
    assert_eq!(changeset.parents, vec![seed]);
    assert_eq!(repo.main().await, Some(seed));
    assert_eq!(repo.read("a").await.as_deref(), Some("a\n"));
    assert_eq!(
        repo.land(&bob, &draft("fix"), "fix").await,
        Err(SourceControlError::Land(LandError::Access(
            AccessError::PathsDenied {
                access: Access::Write,
                paths: ["a".parse().unwrap()].into(),
            }
        )))
    );
    assert_eq!(
        harness
            .source_control()
            .put_release_ref(
                &bob,
                repo.id,
                &"v1".parse::<ReleaseName>().unwrap(),
                ReleaseChange::Create {
                    target: seed,
                    folder: None,
                },
            )
            .await,
        Err(denied(Action::Release))
    );
    // A proposer works on the paths it reads, and no others.
    members(&harness)
        .remove_grant(
            &ada,
            &acme(),
            bob.principal().id(),
            &"app".parse().unwrap(),
            Prefix::whole(),
            Access::Read,
        )
        .await
        .unwrap();
    members(&harness)
        .add_grant(
            &ada,
            &acme(),
            bob.principal().id(),
            &"app".parse().unwrap(),
            prefix("src"),
            Access::Read,
        )
        .await
        .unwrap();
    assert_eq!(
        try_stage(&harness, &repo, &bob, "more", "docs/b", "b").await,
        Err(paths_denied(Access::Read, &["docs/b"]))
    );
    assert_eq!(
        try_stage(&harness, &repo, &bob, "more", "src/b", "b").await,
        Ok(())
    );
}

/// A proposal ref is created where none is, moved only from where it is, and deleted only where
/// it is.
pub async fn a_proposal_ref_moves_by_compare_and_swap<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    repo.stage(&ada, &draft("seed"), &[("a", "a\n")]).await;
    repo.land(&ada, &draft("seed"), "seed").await.unwrap();
    repo.stage(&ada, &draft("fix"), &[("a", "b\n")]).await;
    let first = propose(&harness, &repo, &ada, "fix", "fix", None)
        .await
        .unwrap();
    assert_eq!(
        propose(&harness, &repo, &ada, "fix", "fix", None).await,
        Err(SourceControlError::Proposal(ProposalError::Moved {
            current: Some(first)
        }))
    );

    repo.stage(&ada, &draft("fix"), &[("a", "c\n")]).await;
    let second = propose(&harness, &repo, &ada, "fix", "fix", Some(first))
        .await
        .unwrap();
    assert_ne!(second, first);
    // A stale expectation moves nothing.
    assert_eq!(
        propose(&harness, &repo, &ada, "fix", "fix", Some(first)).await,
        Err(SourceControlError::Proposal(ProposalError::Moved {
            current: Some(second)
        }))
    );
    let source_control = harness.source_control();
    assert_eq!(
        source_control
            .delete_proposal_ref(&ada, repo.id, &proposal("fix"), first)
            .await,
        Err(SourceControlError::Proposal(ProposalError::Moved {
            current: Some(second)
        }))
    );
    assert_eq!(
        source_control
            .delete_proposal_ref(&ada, repo.id, &proposal("fix"), second)
            .await,
        Ok(())
    );
    assert_eq!(
        source_control
            .delete_proposal_ref(&ada, repo.id, &proposal("fix"), second)
            .await,
        Err(SourceControlError::Proposal(ProposalError::Missing(
            proposal("fix")
        )))
    );
    assert_eq!(
        source_control
            .refs(&ada, repo.id)
            .await
            .unwrap()
            .proposals
            .len(),
        0
    );
}

/// A decision point that knows no `propose`: it fails every decision asking it, as one would that
/// was never told the action, and answers every other as the one it wraps.
struct KnowsNoPropose(Arc<dyn AuthorisationDecision>);

#[async_trait::async_trait]
impl AuthorisationDecision for KnowsNoPropose {
    async fn decide(
        &self,
        subject: &Caller,
        action: Action,
        resource: &Resource,
    ) -> Result<Decision, AuthorisationError> {
        if action == Action::Propose {
            return Err(AuthorisationError::Backend("unknown action".to_owned()));
        }
        self.0.decide(subject, action, resource).await
    }
}

/// Where proposers do not draft, as under an outside decision point, a draft asks `write` alone,
/// so a decision point that knows no `propose` still answers a denied write as a denial.
pub async fn a_draft_asks_write_alone_where_proposers_do_not_draft<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let bob = harness.caller("bob").await;
    let repo = harness.repository(&ada, "acme").await;
    add_member(&harness, &ada, &bob).await;
    grant(&harness, &ada, &bob, Access::Read).await;
    let assembly = harness.assembly();
    let adapters = || SourceControlAdapters {
        objects: assembly.objects.clone(),
        incoming: assembly.incoming.clone(),
        holds: assembly.holds.clone(),
        log: assembly.log.clone(),
        derived: assembly.derived.clone(),
        commits: assembly.commits.clone(),
        landings: assembly.landings.clone(),
        drafts: assembly.drafts.clone(),
        cache_refs: assembly.cache_refs.clone(),
        queue: assembly.queue.clone(),
        releases: assembly.releases.clone(),
        directory: assembly.directory.clone(),
        authorisation: Arc::new(KnowsNoPropose(assembly.authorisation.clone())),
        definitions: assembly.definitions.clone(),
    };
    let content = repo.upload_for(&bob, &draft("fix"), "b\n").await;
    let change = Change::File(File {
        chunked: false,
        kind: FileKind::Regular,
        content,
    });
    let stage = |source_control: SourceControlService| {
        let bob = &bob;
        async move {
            source_control
                .stage(
                    bob,
                    repo.id,
                    &draft("fix"),
                    "a".parse().unwrap(),
                    change,
                    Vec::new(),
                )
                .await
        }
    };

    let write_alone = SourceControlService::new(adapters(), assembly.max_upload_size)
        .with_proposers_drafting(false);
    assert_eq!(
        stage(write_alone).await,
        Err(paths_denied(Access::Write, &["a"]))
    );
    // Control: where proposers draft, the same denial asks `propose`, which this decision point
    // fails, and the failure refuses the call (ADR 0033).
    let proposers = SourceControlService::new(adapters(), assembly.max_upload_size)
        .with_proposers_drafting(true);
    assert_eq!(
        stage(proposers).await,
        Err(SourceControlError::Access(AccessError::Authorisation(
            AuthorisationError::Backend("unknown action".to_owned())
        )))
    );
}
