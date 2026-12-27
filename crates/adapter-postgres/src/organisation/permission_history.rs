//! Changes of an organisation's permissions: each under the locks that keep a landing from
//! resting on what is taken away (ADR 0115), and each with a line of the numbered history in the
//! same transaction (ADR 0117).

use app::domain::organisation::name::{OrganisationName, TeamName};
use app::domain::organisation::principal::{ChangedBy, PrincipalId};
use app::port::driven::organisation::membership::{Grant, Role};
use ledger::domain::lock::LockKey;
use sqlx::{PgConnection, PgPool, Postgres, Transaction};

use crate::conversion;
use crate::statements::Statements;

/// What one change gave or took away.
#[derive(Clone, Copy)]
pub(super) enum Subject<'a> {
    /// The organisation, created.
    NewOrganisation,
    /// The organisation, deleted or restored.
    Organisation,
    /// A repository, deleted or restored, by its column.
    Repository(i64),
    /// Every principal's reading of a repository, by its column.
    Public(i64),
    /// A member and the role it was given; none where it was taken out.
    Member(PrincipalId, Option<Role>),
    /// A team.
    Team(&'a TeamName),
    /// A member's place in a team.
    TeamMember(&'a TeamName, PrincipalId),
    /// A member's own grant.
    Grant(PrincipalId, &'a Grant),
    /// A team's grant.
    TeamGrant(&'a TeamName, &'a Grant),
}

impl Subject<'_> {
    const fn kind(self) -> &'static str {
        match self {
            Self::NewOrganisation => "new_organisation",
            Self::Organisation => "organisation",
            Self::Repository(_) => "repository",
            Self::Public(_) => "public",
            Self::Member(..) => "member",
            Self::Team(_) => "team",
            Self::TeamMember(..) => "team_member",
            Self::Grant(..) => "grant",
            Self::TeamGrant(..) => "team_grant",
        }
    }
}

/// Begins a transaction that may change the permissions of `organisation`: the term's lock taken
/// shared, then the organisation's permissions' alone, so that it waits for every landing that
/// rests on them and every later one waits for it. They are a statement of their own, so the
/// statements after it see what was committed while it waited.
pub(super) async fn begin(
    pool: &PgPool,
    statements: Statements,
    organisation: &OrganisationName,
) -> Result<Transaction<'static, Postgres>, sqlx::Error> {
    let mut transaction = pool.begin().await?;
    let permissions = LockKey::permissions(organisation.as_str());
    for (sql, key) in [
        ("select pg_advisory_xact_lock_shared($1, $2)", LockKey::TERM),
        ("select pg_advisory_xact_lock($1, $2)", permissions),
    ] {
        statements
            .query(sql)
            .bind(key.kind)
            .bind(key.number)
            .execute(&mut *transaction)
            .await?;
    }
    Ok(transaction)
}

/// What a change rests on, read in a statement of its own after [`begin`], so that it sees what was
/// committed while the change waited.
pub(super) struct Grounds {
    /// Whether the organisation is there and not deleted.
    pub(super) live: bool,
    /// Whether the change is still allowed: made by an administrator of the organisation, or
    /// allowed by something other than codehub's own members.
    pub(super) allowed: bool,
}

/// What a change of `organisation` by `by` rests on now, in the transaction [`begin`] began.
pub(super) async fn grounds(
    statements: Statements,
    transaction: &mut PgConnection,
    organisation: &OrganisationName,
    by: &ChangedBy,
) -> Result<Grounds, sqlx::Error> {
    let (live, administrator) = statements
        .query_as::<(bool, bool)>(
            "select exists ( \
                 select 1 from organisations where name = $1 and deleted_at is null), \
             exists (select 1 from members \
                 where organisation = $1 and principal = $2::uuid and role = $3)",
        )
        .bind(organisation.as_str())
        .bind(conversion::principal_column(by.principal))
        .bind(conversion::role_column(Role::Admin))
        .fetch_one(transaction)
        .await?;
    Ok(Grounds {
        live,
        allowed: administrator || !by.as_administrator,
    })
}

/// Records that `by` gave `subject` where `given`, and took it away otherwise, under the next
/// number of `organisation`, in the transaction that did it.
pub(super) async fn record(
    statements: Statements,
    transaction: &mut PgConnection,
    organisation: &OrganisationName,
    by: &ChangedBy,
    subject: Subject<'_>,
    given: bool,
) -> Result<(), sqlx::Error> {
    let (principal, team, role, grant, repository) = match subject {
        Subject::NewOrganisation | Subject::Organisation => (None, None, None, None, None),
        Subject::Repository(id) | Subject::Public(id) => (None, None, None, None, Some(id)),
        Subject::Member(principal, role) => (Some(principal), None, role, None, None),
        Subject::Team(team) => (None, Some(team), None, None, None),
        Subject::TeamMember(team, principal) => (Some(principal), Some(team), None, None, None),
        Subject::Grant(principal, grant) => (Some(principal), None, None, Some(grant), None),
        Subject::TeamGrant(team, grant) => (None, Some(team), None, Some(grant), None),
    };
    let repository = match grant {
        Some(grant) => {
            Some(conversion::repository_column(grant.repository).map_err(sqlx::Error::Protocol)?)
        }
        None => repository,
    };
    let (actor_issuer, actor_subject) = conversion::actor_columns(by.actor.as_ref());
    statements
        .query(
            "with next as ( \
                 insert into organisation.permission_numbers as held (organisation, number) \
                 values ($1, 1) \
                 on conflict (organisation) do update set number = held.number + 1 \
                 returning number) \
             insert into organisation.permission_changes (organisation, number, at, changed_by, \
                 actor_issuer, actor_subject, subject, given, principal, team, role, repository, \
                 prefix, access) \
             select $1, number, clock_timestamp(), $2::uuid, $3, $4, $5, $6, $7::uuid, $8, $9, \
                 $10, $11, $12 from next",
        )
        .bind(organisation.as_str())
        .bind(conversion::principal_column(by.principal))
        .bind(actor_issuer)
        .bind(actor_subject)
        .bind(subject.kind())
        .bind(given)
        .bind(principal.map(conversion::principal_column))
        .bind(team.map(TeamName::as_str))
        .bind(role.map(conversion::role_column))
        .bind(repository)
        .bind(grant.map(|grant| conversion::prefix_column(&grant.prefix)))
        .bind(grant.map(|grant| conversion::access_column(grant.access)))
        .execute(transaction)
        .await?;
    Ok(())
}
