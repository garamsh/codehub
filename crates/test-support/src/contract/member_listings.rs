//! An organisation's members, teams and grants as its admins read them, through the members port.

use crate::contract::Deployment;
use app::domain::organisation::listing::{Limit, PageRequest};
use app::domain::organisation::name::{OrganisationName, RepositoryName, TeamName};
use app::domain::organisation::principal::{Caller, PrincipalId};
use app::domain::store::path::{Path, Prefix};
use app::port::driven::organisation::authorisation_decision::Action;
use app::port::driven::organisation::membership::{Access, Holder, MembershipError, Role};
use app::port::driven::organisation::repository_directory::DirectoryError;
use app::port::driving::organisation::AccessError;
use app::port::driving::organisation::members::{
    ListedHolder, ListedHolderKind, ListedMember, ListedTeam, Members, MembersError,
};
use app::port::driving::organisation::repositories::Repositories;
use app::use_case::organisation::administration::Administration;
use app::use_case::organisation::members::{MembersAdapters, MembersService};

fn organisation(name: &str) -> OrganisationName {
    name.parse().unwrap()
}

fn repository(name: &str) -> RepositoryName {
    name.parse().unwrap()
}

fn team(name: &str) -> TeamName {
    name.parse().unwrap()
}

fn prefix(path: &str) -> Prefix {
    Prefix::from(path.parse::<Path>().unwrap())
}

fn members<H: Deployment>(harness: &H) -> MembersService {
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

fn page<N>(after: Option<N>, limit: u64) -> PageRequest<N> {
    PageRequest {
        after,
        limit: Limit::new(limit).unwrap(),
    }
}

/// Every member of `organisation`, read `limit` at a time.
async fn all_members(
    port: &MembersService,
    caller: &Caller,
    organisation: &OrganisationName,
    limit: u64,
) -> Vec<ListedMember> {
    let (mut listed, mut after) = (Vec::new(), None);
    loop {
        let found = port
            .members(caller, organisation, page(after, limit))
            .await
            .unwrap();
        assert!(found.entries.len() as u64 <= limit);
        listed.extend(found.entries);
        // A cursor that does not move on would page for ever.
        assert!(listed.len() <= 100, "{listed:?}");
        after = found.next;
        if after.is_none() {
            return listed;
        }
    }
}

fn listed_member(caller: &Caller, role: Role) -> ListedMember {
    ListedMember {
        principal: caller.principal().id(),
        role,
        identities: vec![caller.principal().identity().clone()],
    }
}

fn by_id(mut members: Vec<ListedMember>) -> Vec<ListedMember> {
    members.sort_by_key(|member| member.principal);
    members
}

/// The members and teams of an organisation are listed a page at a time, those of another
/// organisation left out, and a role changed between two pages moves no member.
pub async fn an_admin_reads_the_members_and_teams_a_page_at_a_time<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    harness.repository(&ada, "acme").await;
    let eve = harness.caller("eve").await;
    harness.repository(&eve, "other").await;
    let bob = harness.caller("bob").await;
    let cyd = harness.caller("cyd").await;
    let port = members(&harness);
    let acme = organisation("acme");
    for member in [&bob, &cyd] {
        port.add_member(&ada, &acme, member.principal().id(), Role::Member)
            .await
            .unwrap();
    }

    let expected = by_id(vec![
        listed_member(&ada, Role::Admin),
        listed_member(&bob, Role::Member),
        listed_member(&cyd, Role::Member),
    ]);
    assert_eq!(all_members(&port, &ada, &acme, 100).await, expected);
    assert_eq!(all_members(&port, &ada, &acme, 1).await, expected);
    assert_eq!(all_members(&port, &ada, &acme, 3).await, expected);

    let first = port.members(&ada, &acme, page(None, 2)).await.unwrap();
    for member in [&bob, &cyd] {
        port.add_member(&ada, &acme, member.principal().id(), Role::Admin)
            .await
            .unwrap();
    }
    let rest = port
        .members(&ada, &acme, page(first.next, 2))
        .await
        .unwrap();
    let ids: Vec<PrincipalId> = first
        .entries
        .iter()
        .chain(&rest.entries)
        .map(|member| member.principal)
        .collect();
    let expected_ids: Vec<PrincipalId> = expected.iter().map(|member| member.principal).collect();
    assert_eq!(ids, expected_ids);

    for name in ["web", "api", "ops"] {
        port.create_team(&ada, &acme, &team(name)).await.unwrap();
    }
    port.create_team(&eve, &organisation("other"), &team("sales"))
        .await
        .unwrap();
    for member in [&bob, &cyd] {
        port.add_team_member(&ada, &acme, &team("web"), member.principal().id())
            .await
            .unwrap();
    }
    port.add_team_member(&ada, &acme, &team("ops"), bob.principal().id())
        .await
        .unwrap();

    let first = port.teams(&ada, &acme, page(None, 2)).await.unwrap();
    assert_eq!(first.next, Some(team("ops")));
    let rest = port.teams(&ada, &acme, page(first.next, 2)).await.unwrap();
    assert_eq!(rest.next, None);
    let listed: Vec<ListedTeam> = first.entries.into_iter().chain(rest.entries).collect();
    let sized = |name: &str, members| ListedTeam {
        name: team(name),
        members,
    };
    assert_eq!(listed, [sized("api", 0), sized("ops", 1), sized("web", 2)]);
}

/// The members in a team are listed a page at a time with their roles in the organisation, the
/// rest of the organisation and the teams of its name elsewhere left out, and no team of the name
/// is told apart from a team nobody is in.
pub async fn an_admin_reads_the_members_of_a_team_a_page_at_a_time<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    harness.repository(&ada, "acme").await;
    let eve = harness.caller("eve").await;
    harness.repository(&eve, "other").await;
    let bob = harness.caller("bob").await;
    let cyd = harness.caller("cyd").await;
    let dan = harness.caller("dan").await;
    let port = members(&harness);
    let (acme, other) = (organisation("acme"), organisation("other"));
    for (member, role) in [
        (&bob, Role::Member),
        (&cyd, Role::Admin),
        (&dan, Role::Member),
    ] {
        port.add_member(&ada, &acme, member.principal().id(), role)
            .await
            .unwrap();
    }
    for name in ["web", "empty"] {
        port.create_team(&ada, &acme, &team(name)).await.unwrap();
    }
    port.create_team(&eve, &other, &team("web")).await.unwrap();
    port.add_team_member(&eve, &other, &team("web"), eve.principal().id())
        .await
        .unwrap();
    for member in [&ada, &bob, &cyd] {
        port.add_team_member(&ada, &acme, &team("web"), member.principal().id())
            .await
            .unwrap();
    }
    let web = team("web");

    let expected = by_id(vec![
        listed_member(&ada, Role::Admin),
        listed_member(&bob, Role::Member),
        listed_member(&cyd, Role::Admin),
    ]);
    for limit in [1, 2, 3, 100] {
        let (mut listed, mut after) = (Vec::new(), None);
        loop {
            let found = port
                .team_members(&ada, &acme, &web, page(after, limit))
                .await
                .unwrap();
            assert!(found.entries.len() as u64 <= limit);
            listed.extend(found.entries);
            assert!(listed.len() <= expected.len(), "{listed:?}");
            after = found.next;
            if after.is_none() {
                break;
            }
        }
        assert_eq!(listed, expected, "{limit} at a time");
    }

    let empty = port
        .team_members(&ada, &acme, &team("empty"), page(None, 10))
        .await
        .unwrap();
    assert_eq!((empty.entries, empty.next), (Vec::new(), None));
    let none = port
        .team_members(&ada, &acme, &team("none"), page(None, 10))
        .await;
    assert_eq!(
        none.unwrap_err(),
        MembersError::Membership(MembershipError::NoSuchTeam(team("none")))
    );
}

/// Who holds a grant in a repository is listed with all its grants there, members by their ids
/// and then teams by name, a page never splitting one holder's grants.
pub async fn an_admin_reads_who_holds_grants_in_a_repository<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    harness.repository(&ada, "acme").await;
    let bob = harness.caller("bob").await;
    let cyd = harness.caller("cyd").await;
    let dan = harness.caller("dan").await;
    let port = members(&harness);
    let acme = organisation("acme");
    let app = repository("app");
    let lib = repository("lib");
    harness
        .repositories()
        .create_repository(&ada, &acme, &lib)
        .await
        .unwrap();
    for member in [&bob, &cyd, &dan] {
        port.add_member(&ada, &acme, member.principal().id(), Role::Member)
            .await
            .unwrap();
    }
    // Control: an admin with no grant of its own is no holder.
    let empty = port
        .grants(&ada, &acme, &app, page(None, 10))
        .await
        .unwrap();
    assert_eq!((empty.entries, empty.next), (Vec::new(), None));

    for (member, path, access) in [
        (&bob, "src", Access::Write),
        (&bob, "docs", Access::Read),
        (&cyd, "src", Access::Read),
    ] {
        port.add_grant(
            &ada,
            &acme,
            member.principal().id(),
            &app,
            prefix(path),
            access,
        )
        .await
        .unwrap();
    }
    // A grant in another repository is not this one's.
    port.add_grant(
        &ada,
        &acme,
        dan.principal().id(),
        &lib,
        Prefix::whole(),
        Access::Read,
    )
    .await
    .unwrap();
    for name in ["web", "api", "ops"] {
        port.create_team(&ada, &acme, &team(name)).await.unwrap();
    }
    port.add_team_member(&ada, &acme, &team("web"), dan.principal().id())
        .await
        .unwrap();
    for (name, access) in [("web", Access::Run), ("api", Access::Secrets)] {
        port.add_team_grant(&ada, &acme, &team(name), &app, Prefix::whole(), access)
            .await
            .unwrap();
    }

    let of_member = |caller: &Caller, grants: Vec<(Prefix, Access)>| ListedHolder {
        holder: ListedHolderKind::Principal {
            principal: caller.principal().id(),
            identities: vec![caller.principal().identity().clone()],
        },
        grants,
    };
    let of_team = |name: &str, members, access| ListedHolder {
        holder: ListedHolderKind::Team(ListedTeam {
            name: team(name),
            members,
        }),
        grants: vec![(Prefix::whole(), access)],
    };
    let mut expected = vec![
        of_member(
            &bob,
            vec![
                (prefix("docs"), Access::Read),
                (prefix("src"), Access::Write),
            ],
        ),
        of_member(&cyd, vec![(prefix("src"), Access::Read)]),
    ];
    if cyd.principal().id() < bob.principal().id() {
        expected.swap(0, 1);
    }
    expected.push(of_team("api", 0, Access::Secrets));
    expected.push(of_team("web", 1, Access::Run));

    for limit in [1, 2, 3, 100] {
        let (mut listed, mut after): (Vec<ListedHolder>, Option<Holder>) = (Vec::new(), None);
        loop {
            let found = port
                .grants(&ada, &acme, &app, page(after, limit))
                .await
                .unwrap();
            assert!(found.entries.len() as u64 <= limit);
            listed.extend(found.entries);
            assert!(listed.len() <= expected.len(), "{listed:?}");
            after = found.next;
            if after.is_none() {
                break;
            }
        }
        assert_eq!(listed, expected, "{limit} at a time");
    }

    // A removed member's grants leave with it.
    port.remove_member(&ada, &acme, bob.principal().id())
        .await
        .unwrap();
    let left = port
        .grants(&ada, &acme, &app, page(None, 10))
        .await
        .unwrap();
    expected.retain(|held| {
        !matches!(&held.holder, ListedHolderKind::Principal { principal, .. }
            if *principal == bob.principal().id())
    });
    assert_eq!(left.entries, expected);

    assert_eq!(
        port.grants(&ada, &acme, &repository("none"), page(None, 10))
            .await
            .unwrap_err(),
        MembersError::Directory(DirectoryError::RepositoryNotFound(
            acme.clone(),
            repository("none"),
        ))
    );
}

/// A member that is no admin, and a principal that is no member, read none of the members, teams
/// or grants, and are refused as they are when they add to them.
pub async fn only_an_admin_reads_members_teams_and_grants<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    harness.repository(&ada, "acme").await;
    let bob = harness.caller("bob").await;
    let eve = harness.caller("eve").await;
    let port = members(&harness);
    let acme = organisation("acme");
    let app = repository("app");
    port.add_member(&ada, &acme, bob.principal().id(), Role::Member)
        .await
        .unwrap();
    let denied = MembersError::Access(AccessError::Denied(Action::AdministerMembers));

    for caller in [&bob, &eve] {
        let added = port
            .add_member(caller, &acme, eve.principal().id(), Role::Member)
            .await;
        assert_eq!(added, Err(denied.clone()));
        let listed = port.members(caller, &acme, page(None, 10)).await;
        assert_eq!(listed.unwrap_err(), denied);
        let teams = port.teams(caller, &acme, page(None, 10)).await;
        assert_eq!(teams.unwrap_err(), denied);
        let of_team = port
            .team_members(caller, &acme, &team("web"), page(None, 10))
            .await;
        assert_eq!(of_team.unwrap_err(), denied);
        for repository_name in [&app, &repository("none")] {
            let grants = port
                .grants(caller, &acme, repository_name, page(None, 10))
                .await;
            assert_eq!(grants.unwrap_err(), denied);
        }
    }
}

/// A deleted organisation lists no members, teams or grants: its admin is told there is none, and
/// who was never a member is refused as for an organisation that never was.
pub async fn a_deleted_organisation_lists_no_members_teams_or_grants<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    harness.repository(&ada, "acme").await;
    let eve = harness.caller("eve").await;
    let port = members(&harness);
    let acme = organisation("acme");
    harness
        .repositories()
        .delete_organisation(&ada, &acme, 1_000)
        .await
        .unwrap();

    let gone = MembersError::Directory(DirectoryError::OrganisationNotFound(acme.clone()));
    let listed = port.members(&ada, &acme, page(None, 10)).await;
    assert_eq!(listed.unwrap_err(), gone);
    let teams = port.teams(&ada, &acme, page(None, 10)).await;
    assert_eq!(teams.unwrap_err(), gone);
    let of_team = port
        .team_members(&ada, &acme, &team("web"), page(None, 10))
        .await;
    assert_eq!(of_team.unwrap_err(), gone);
    let app = repository("app");
    let grants = port.grants(&ada, &acme, &app, page(None, 10)).await;
    assert_eq!(
        grants.unwrap_err(),
        MembersError::Directory(DirectoryError::RepositoryNotFound(acme.clone(), app))
    );

    let denied = MembersError::Access(AccessError::Denied(Action::AdministerMembers));
    let listed = port.members(&eve, &acme, page(None, 10)).await;
    assert_eq!(listed.unwrap_err(), denied);
    let teams = port.teams(&eve, &acme, page(None, 10)).await;
    assert_eq!(teams.unwrap_err(), denied);
    let of_team = port
        .team_members(&eve, &acme, &team("web"), page(None, 10))
        .await;
    assert_eq!(of_team.unwrap_err(), denied);
}
