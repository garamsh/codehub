//! Listing organisations and repositories a page at a time, and describing a repository (issue
//! #592): a page and its `next` depend only on what the caller may see (ADR 0064), in both modes
//! of deciding, and a listing paged while repositories come and go shows each that stayed once.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::contract::access::Admin;
use crate::contract::{Deployment, draft};
use app::domain::organisation::description::Description;
use app::domain::organisation::listing::{Limit, Page, PageRequest};
use app::domain::organisation::name::{OrganisationName, RepositoryName};
use app::domain::organisation::principal::Caller;
use app::port::driven::organisation::authorisation_decision::{
    Action, AuthorisationDecision, AuthorisationError, Decision, Resource,
};
use app::port::driven::organisation::membership::{Access, Role};
use app::port::driven::organisation::repository_directory::DirectoryError;
use app::port::driving::organisation::AccessError;
use app::port::driving::organisation::members::Members;
use app::port::driving::organisation::repositories::{Repositories, RepositoriesError};
use app::port::driving::workspaces::repository_list::{RepositoryList, RepositoryListError};
use app::use_case::assembly::Assembly;
use app::use_case::organisation::administration::Administration;

/// When the scenarios delete.
const NOW: i64 = 1_000;

fn name(text: &str) -> RepositoryName {
    text.parse().unwrap()
}

fn organisation(text: &str) -> OrganisationName {
    text.parse().unwrap()
}

/// A decision point that allows `read` on the repositories it names, `CreateOrganisation` on the
/// organisations it names, and nothing else, counts how many times it is asked, and fails every
/// question past the first `answers` where that is set.
#[derive(Default)]
struct Table {
    readable: BTreeSet<String>,
    used: BTreeSet<String>,
    asked: AtomicUsize,
    answers: Option<usize>,
}

impl Table {
    /// Counts one question, and fails it where it is past those answered.
    fn count(&self) -> Result<(), AuthorisationError> {
        let before = self.asked.fetch_add(1, Ordering::Relaxed);
        match self.answers {
            Some(answers) if before >= answers => {
                Err(AuthorisationError::Backend("unreachable".to_owned()))
            }
            Some(_) | None => Ok(()),
        }
    }

    fn answer(&self, action: Action, resource: &Resource) -> Decision {
        let allowed = match (action, resource) {
            (Action::Read, Resource::Repository { name, .. }) => {
                self.readable.contains(name.as_str())
            }
            (Action::CreateOrganisation, Resource::Organisation(organisation)) => {
                self.used.contains(organisation.as_str())
            }
            _ => false,
        };
        if allowed {
            Decision::Allow
        } else {
            Decision::Deny
        }
    }
}

#[async_trait::async_trait]
impl AuthorisationDecision for Table {
    async fn decide(
        &self,
        _subject: &Caller,
        action: Action,
        resource: &Resource,
    ) -> Result<Decision, AuthorisationError> {
        self.count()?;
        Ok(self.answer(action, resource))
    }

    async fn decide_all(
        &self,
        _subject: &Caller,
        action: Action,
        resources: &[Resource],
    ) -> Result<Vec<Decision>, AuthorisationError> {
        self.count()?;
        Ok(resources
            .iter()
            .map(|resource| self.answer(action, resource))
            .collect())
    }
}

/// The driving ports over `harness`'s adapters with an outside deciding by `table`.
fn external<H: Deployment>(harness: &H, table: Arc<Table>) -> Assembly {
    let mut assembly = harness.assembly();
    assembly.administration = Administration::External;
    assembly.authorisation = table;
    assembly
}

fn request<N>(after: Option<N>, limit: usize) -> PageRequest<N> {
    PageRequest {
        after,
        limit: Limit::new(u64::try_from(limit).unwrap()).unwrap(),
    }
}

/// Every page of `caller`'s listing of `acme` with `limit` entries a page, as the names on each
/// page and the `next` each gave.
async fn repository_pages(
    list: &dyn RepositoryList,
    caller: &Caller,
    organisation: &OrganisationName,
    limit: usize,
) -> Vec<(Vec<String>, Option<RepositoryName>)> {
    let mut pages = Vec::new();
    let mut after = None;
    loop {
        let page = list
            .repositories(caller, organisation, &request(after, limit))
            .await
            .unwrap();
        let names = page
            .entries
            .iter()
            .map(|listed| listed.repository.name.to_string())
            .collect();
        after = page.next.clone();
        pages.push((names, page.next));
        if after.is_none() {
            return pages;
        }
    }
}

/// The pages a listing of exactly `visible` gives with `limit` entries a page: full pages, each
/// naming its last entry as `next`, then the rest with none; one empty page where `visible` is.
fn pages_of(visible: &[&str], limit: usize) -> Vec<(Vec<String>, Option<RepositoryName>)> {
    if visible.is_empty() {
        return vec![(Vec::new(), None)];
    }
    let chunks: Vec<&[&str]> = visible.chunks(limit).collect();
    chunks
        .iter()
        .enumerate()
        .map(|(index, chunk)| {
            let names: Vec<String> = chunk.iter().map(ToString::to_string).collect();
            let next = (index + 1 < chunks.len()).then(|| name(chunk.last().unwrap()));
            (names, next)
        })
        .collect()
}

/// Creates the repositories `names` in `acme`, which `owner` administers.
async fn create_all<H: Deployment>(harness: &H, owner: &Caller, names: &[&str]) {
    for repository in names {
        harness
            .repositories()
            .create_repository(owner, &organisation("acme"), &name(repository))
            .await
            .unwrap();
    }
}

/// Under codehub's own grants, a member's listing holds exactly the repositories it may read, by
/// grant or because they are public, and pages as a listing of only those would: no page is short
/// but the last, and no `next` follows the last readable one. The admin's listing, the control,
/// holds every repository not deleted, so the others are there to be left out.
pub async fn a_members_listing_pages_as_if_only_what_it_reads_were_there<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let bob = harness.caller("bob").await;
    harness.repository(&ada, "acme").await;
    create_all(
        &harness,
        &ada,
        &[
            "b", "c", "d", "e", "f", "g", "h", "secret-1", "secret-2", "z",
        ],
    )
    .await;
    let admin = Admin {
        harness: &harness,
        caller: &ada,
    };
    admin.add(&bob, Role::Member).await;
    for repository in ["b", "e", "h", "z"] {
        admin.grant_on(&bob, repository, "", Access::Read).await;
    }
    admin.grant_on(&bob, "c", "src", Access::Read).await;
    harness
        .assembly()
        .members()
        .set_public(&ada, &organisation("acme"), &name("f"), true)
        .await
        .unwrap();
    let repositories = harness.repositories();
    repositories
        .delete_repository(&ada, &organisation("acme"), &name("z"), NOW)
        .await
        .unwrap();
    let list = harness.assembly().repository_list();
    let acme = organisation("acme");

    let readable = ["b", "c", "e", "f", "h"];
    for limit in 1..=6 {
        assert_eq!(
            repository_pages(&list, &bob, &acme, limit).await,
            pages_of(&readable, limit),
            "limit {limit}"
        );
    }
    let every = [
        "app", "b", "c", "d", "e", "f", "g", "h", "secret-1", "secret-2",
    ];
    assert_eq!(
        repository_pages(&list, &ada, &acme, 3).await,
        pages_of(&every, 3)
    );
    let stranger = harness.caller("carol").await;
    assert_eq!(
        repository_pages(&list, &stranger, &acme, 2).await,
        pages_of(&["f"], 2)
    );
    assert_eq!(
        repository_pages(&list, &bob, &organisation("nowhere"), 2).await,
        pages_of(&[], 2)
    );
}

/// Under an outside decision point, a listing holds the repositories it allows `read` on and
/// pages as a listing of only those would; each window of the directory is asked in one call, so
/// a page of readable repositories is one call. Whether a repository is public is not known.
pub async fn an_outside_decides_what_a_listing_holds_one_call_a_window<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    harness.repository(&ada, "acme").await;
    create_all(&harness, &ada, &["b", "c", "d", "e", "f", "gone"]).await;
    harness
        .repositories()
        .delete_repository(&ada, &organisation("acme"), &name("gone"), NOW)
        .await
        .unwrap();
    let table = Arc::new(Table {
        readable: ["app", "c", "f", "gone"].map(String::from).into(),
        ..Table::default()
    });
    let list = external(&harness, Arc::clone(&table)).repository_list();
    let acme = organisation("acme");

    for limit in 1..=4 {
        assert_eq!(
            repository_pages(&list, &ada, &acme, limit).await,
            pages_of(&["app", "c", "f"], limit),
            "limit {limit}"
        );
    }
    let page = list
        .repositories(&ada, &acme, &request(None, 10))
        .await
        .unwrap();
    assert!(
        page.entries
            .iter()
            .all(|listed| listed.repository.public.is_none())
    );

    let everything = Arc::new(Table {
        readable: ["app", "b", "c", "d", "e", "f"].map(String::from).into(),
        ..Table::default()
    });
    let list = external(&harness, Arc::clone(&everything)).repository_list();
    let page = list
        .repositories(&ada, &acme, &request(None, 3))
        .await
        .unwrap();
    assert_eq!(page.entries.len(), 3);
    assert_eq!(page.next, Some(name("c")));
    assert_eq!(everything.asked.load(Ordering::Relaxed), 1);
}

/// A listing paged while repositories are created and deleted shows, once each, every repository
/// that was there throughout, and one created past the page read so far; one deleted before it
/// was reached is not shown.
pub async fn paging_while_repositories_come_and_go_shows_each_that_stayed_once<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    harness.repository(&ada, "acme").await;
    create_all(&harness, &ada, &["c", "e", "g", "i", "k"]).await;
    let list = harness.assembly().repository_list();
    let acme = organisation("acme");
    let repositories = harness.repositories();

    let first = list
        .repositories(&ada, &acme, &request(None, 3))
        .await
        .unwrap();
    let mut seen: Vec<String> = first
        .entries
        .iter()
        .map(|listed| listed.repository.name.to_string())
        .collect();
    assert_eq!(seen, ["app", "c", "e"]);
    create_all(&harness, &ada, &["b", "f", "z"]).await;
    for gone in ["c", "i"] {
        repositories
            .delete_repository(&ada, &acme, &name(gone), NOW)
            .await
            .unwrap();
    }
    let mut after = first.next;
    while after.is_some() {
        let page = list
            .repositories(&ada, &acme, &request(after, 3))
            .await
            .unwrap();
        seen.extend(
            page.entries
                .iter()
                .map(|listed| listed.repository.name.to_string()),
        );
        after = page.next;
    }

    assert_eq!(seen, ["app", "c", "e", "f", "g", "k", "z"]);
}

/// A listed repository carries its description, whether it is public, and where its `main`
/// points: nothing before a landing and the landed changeset after.
pub async fn a_listed_repository_carries_its_description_publicity_and_main<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let app = harness.repository(&ada, "acme").await;
    let acme = organisation("acme");
    let repositories = harness.repositories();
    let described: Description = "Builds the site — and its docs.".parse().unwrap();
    let docs = repositories
        .create_described_repository(&ada, &acme, &name("docs"), &described)
        .await
        .unwrap();
    harness
        .assembly()
        .members()
        .set_public(&ada, &acme, &name("docs"), true)
        .await
        .unwrap();
    let list = harness.assembly().repository_list();
    let before = list
        .repositories(&ada, &acme, &request(None, 10))
        .await
        .unwrap();
    app.stage(&ada, &draft("one"), &[("src/f", "1")]).await;
    let landed = app.land(&ada, &draft("one"), "one").await.unwrap();

    let after = list
        .repositories(&ada, &acme, &request(None, 10))
        .await
        .unwrap();

    assert_eq!(before.entries.first().unwrap().main, None);
    let [listed_app, listed_docs] = after.entries.as_slice() else {
        panic!("{after:?}");
    };
    assert_eq!(listed_app.repository.id, app.id);
    assert_eq!(listed_app.main, Some(landed));
    assert_eq!(listed_app.repository.description, Description::default());
    assert_eq!(listed_app.repository.public, Some(false));
    assert_eq!(listed_docs.repository.id, docs);
    assert_eq!(listed_docs.repository.description, described);
    assert_eq!(listed_docs.repository.public, Some(true));
    assert_eq!(listed_docs.main, None);
}

/// Under codehub's own grants, the organisations listed are those the caller holds a role in, a
/// deleted one left out, paged as a listing of only those would; a principal with none is given
/// one empty page.
pub async fn organisations_are_those_held_a_role_in_and_not_deleted<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let bob = harness.caller("bob").await;
    let repositories = harness.repositories();
    for name in ["acme", "beta", "delta", "gamma", "omega"] {
        repositories
            .create_organisation(&ada, &organisation(name))
            .await
            .unwrap();
    }
    for name in ["beta", "gamma"] {
        repositories
            .create_organisation(&bob, &organisation(&format!("{name}-bob")))
            .await
            .unwrap();
    }
    repositories
        .delete_organisation(&ada, &organisation("delta"), NOW)
        .await
        .unwrap();
    let pages = |caller: Caller, limit: usize| {
        let repositories = &repositories;
        async move {
            let mut pages = Vec::new();
            let mut after = None;
            loop {
                let page: Page<OrganisationName, OrganisationName> = repositories
                    .organisations(&caller, &request(after, limit))
                    .await
                    .unwrap();
                let names: Vec<String> = page.entries.iter().map(ToString::to_string).collect();
                after = page.next.clone();
                pages.push((names, page.next.map(|next| next.to_string())));
                if after.is_none() {
                    return pages;
                }
            }
        }
    };

    assert_eq!(
        pages(ada.clone(), 2).await,
        [
            (
                vec!["acme".to_owned(), "beta".to_owned()],
                Some("beta".to_owned())
            ),
            (vec!["gamma".to_owned(), "omega".to_owned()], None),
        ]
    );
    assert_eq!(
        pages(bob, 1).await,
        [
            (vec!["beta-bob".to_owned()], Some("beta-bob".to_owned())),
            (vec!["gamma-bob".to_owned()], None),
        ]
    );
    assert_eq!(
        pages(harness.caller("carol").await, 3).await,
        [(Vec::<String>::new(), None)]
    );
}

/// Under an outside decision point, the organisations listed are those it allows to be used, a
/// deleted one left out even where it is allowed.
pub async fn an_outside_decides_which_organisations_are_listed<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repositories = harness.repositories();
    for name in ["acme", "beta", "delta", "gamma"] {
        repositories
            .create_organisation(&ada, &organisation(name))
            .await
            .unwrap();
    }
    repositories
        .delete_organisation(&ada, &organisation("delta"), NOW)
        .await
        .unwrap();
    let table = Arc::new(Table {
        used: ["beta", "delta", "gamma"].map(String::from).into(),
        ..Table::default()
    });
    let external = external(&harness, table).repositories();

    let first = external
        .organisations(&ada, &request(None, 1))
        .await
        .unwrap();
    let second = external
        .organisations(&ada, &request(first.next.clone(), 1))
        .await
        .unwrap();

    assert_eq!(first.entries, [organisation("beta")]);
    assert_eq!(first.next, Some(organisation("beta")));
    assert_eq!(second.entries, [organisation("gamma")]);
    assert_eq!(second.next, None);
}

/// A repository's description is set at creation and replaced by an admin; a member who reads it
/// is refused the change and one who cannot read it is told it does not exist, and neither
/// changes it.
pub async fn only_an_admin_describes_a_repository<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let bob = harness.caller("bob").await;
    let carol = harness.caller("carol").await;
    harness.repository(&ada, "acme").await;
    let acme = organisation("acme");
    let admin = Admin {
        harness: &harness,
        caller: &ada,
    };
    admin.add(&bob, Role::Member).await;
    admin.grant(&bob, "", Access::Write).await;
    let repositories = harness.repositories();
    let first: Description = "first".parse().unwrap();
    let second: Description = "second".parse().unwrap();
    repositories
        .describe_repository(&ada, &acme, &name("app"), &first)
        .await
        .unwrap();

    let refused = repositories
        .describe_repository(&bob, &acme, &name("app"), &second)
        .await;
    let hidden = repositories
        .describe_repository(&carol, &acme, &name("app"), &second)
        .await;

    assert_eq!(
        refused,
        Err(RepositoriesError::Access(AccessError::Denied(
            Action::DeleteRepository
        )))
    );
    assert_eq!(
        hidden,
        Err(RepositoriesError::Directory(
            DirectoryError::RepositoryNotFound(acme.clone(), name("app"))
        ))
    );
    let shown = repositories
        .repository(&bob, &acme, &name("app"))
        .await
        .unwrap();
    assert_eq!(shown.description, first);
    let changed = repositories
        .describe_repository(&ada, &acme, &name("app"), &second)
        .await
        .unwrap();
    assert_eq!(changed.description, second);
    assert_eq!(
        repositories
            .repository(&ada, &acme, &name("app"))
            .await
            .unwrap()
            .description,
        second
    );
}

/// A repository's overview is refused, as a missing one is, to a caller who cannot read it, and
/// once it is deleted.
pub async fn an_overview_is_refused_where_the_repository_is_not_read<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let bob = harness.caller("bob").await;
    harness.repository(&ada, "acme").await;
    let acme = organisation("acme");
    let repositories = harness.repositories();

    let unread = repositories.repository(&bob, &acme, &name("app")).await;
    let read = repositories.repository(&ada, &acme, &name("app")).await;
    repositories
        .delete_repository(&ada, &acme, &name("app"), NOW)
        .await
        .unwrap();
    let deleted = repositories.repository(&ada, &acme, &name("app")).await;

    let missing = Err(RepositoriesError::Directory(
        DirectoryError::RepositoryNotFound(acme.clone(), name("app")),
    ));
    assert_eq!(unread, missing);
    assert_eq!(read.unwrap().public, Some(false));
    assert_eq!(deleted, missing);
}

/// Under an outside decision point, the directory is asked about a hundred names at a time
/// whatever the page's limit: a listing of one readable among 150 is two questions.
pub async fn a_listing_is_asked_a_hundred_names_at_a_time_whatever_the_limit<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    harness.repository(&ada, "acme").await;
    let others: Vec<String> = (0..148).map(|index| format!("r{index:03}")).collect();
    let others: Vec<&str> = others.iter().map(String::as_str).chain(["z"]).collect();
    create_all(&harness, &ada, &others).await;
    let organisations: Vec<String> = (0..149).map(|index| format!("o{index:03}")).collect();
    for name in &organisations {
        harness
            .repositories()
            .create_organisation(&ada, &organisation(name))
            .await
            .unwrap();
    }
    let table = Arc::new(Table {
        readable: ["z"].map(String::from).into(),
        used: ["o148"].map(String::from).into(),
        ..Table::default()
    });
    let assembly = external(&harness, Arc::clone(&table));

    let repositories = assembly
        .repository_list()
        .repositories(&ada, &organisation("acme"), &request(None, 1))
        .await
        .unwrap();
    let asked_for_repositories = table.asked.swap(0, Ordering::Relaxed);
    let organisations = assembly
        .repositories()
        .organisations(&ada, &request(None, 1))
        .await
        .unwrap();

    let [listed] = repositories.entries.as_slice() else {
        panic!("{repositories:?}");
    };
    assert_eq!(listed.repository.name, name("z"));
    assert_eq!(repositories.next, None);
    assert_eq!(asked_for_repositories, 2);
    assert_eq!(organisations.entries, [organisation("o148")]);
    assert_eq!(organisations.next, None);
    assert_eq!(table.asked.load(Ordering::Relaxed), 2);
}

/// A window the decision point cannot decide fails the listing, rather than answering the part
/// the windows before it held.
pub async fn a_window_that_cannot_be_decided_fails_the_listing<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    harness.repository(&ada, "acme").await;
    let others: Vec<String> = (0..100).map(|index| format!("r{index:03}")).collect();
    let others: Vec<&str> = others.iter().map(String::as_str).collect();
    create_all(&harness, &ada, &others).await;
    let table = |answers| {
        Arc::new(Table {
            readable: ["app"].map(String::from).into(),
            answers,
            ..Table::default()
        })
    };
    let listing = async |answers| {
        external(&harness, table(answers))
            .repository_list()
            .repositories(&ada, &organisation("acme"), &request(None, 5))
            .await
    };

    let answered = listing(None).await;
    let failed = listing(Some(1)).await;

    assert_eq!(answered.unwrap().entries.len(), 1);
    assert!(
        matches!(
            failed,
            Err(RepositoryListError::Repositories(
                RepositoriesError::Access(_)
            ))
        ),
        "{failed:?}"
    );
}
