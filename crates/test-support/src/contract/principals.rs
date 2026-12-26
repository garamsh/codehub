//! Principals: the id each verified identity resolves to, and identities linked to one principal
//! (ADR 0091).

use std::sync::Arc;

use app::domain::organisation::credential::{Credential, Presentation};
use app::domain::organisation::name::OrganisationName;
use app::domain::organisation::principal::{Caller, Identity, PrincipalId};
use app::domain::organisation::spiffe::SpiffeId;
use app::port::driven::checks::runner_registry::RunnerRegistryError;
use app::port::driven::organisation::identity_verification::IdentityError;
use app::port::driven::organisation::membership::Role;
use app::port::driven::organisation::principal_directory::{
    PrincipalDirectory, PrincipalDirectoryError,
};
use app::port::driving::checks::runners::{Runners, RunnersError, Scope};
use app::port::driving::organisation::authentication::{Authentication, AuthenticationError};
use app::port::driving::organisation::members::{Members, MembersError};
use app::port::driving::organisation::repositories::Repositories;

use crate::contract::Deployment;

/// A principal id that no caller was given, drawn from fixed bits.
fn unissued(seed: u8) -> PrincipalId {
    PrincipalId::new_v7(1, [seed; 10])
}

/// A caller's first authentication gives it a new principal named by a UUIDv7; authenticating
/// again with the same identity finds that principal, and another identity gets another one.
pub async fn an_identity_resolves_to_one_principal_named_by_a_uuidv7<H: Deployment>() {
    let harness = H::start().await;

    let ada = harness.caller("ada").await;
    let id = ada.principal().id();
    assert_eq!(ada.principal().identity(), &H::identity_of("ada"));
    let text = id.to_string();
    assert_eq!(text.parse::<PrincipalId>(), Ok(id));
    assert_eq!(text.chars().nth(14), Some('7'), "{text}");

    let again = harness.caller("ada").await;
    assert_eq!(again.principal().id(), id);
    // The control: another identity is another principal.
    let bob = harness.caller("bob").await;
    assert_ne!(bob.principal().id(), id);
    assert_eq!(
        harness.principals().identities(id).await.unwrap(),
        [H::identity_of("ada")]
    );
}

/// An identity linked to a principal authenticates as that principal, beside the identity it was
/// first given, and is listed after it.
pub async fn a_second_identity_linked_to_a_principal_authenticates_as_it<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let id = ada.principal().id();
    let elsewhere = Identity::new("https://other.test", "ada").unwrap();

    harness.principals().link(id, &elsewhere).await.unwrap();

    let credential: Credential = "token-ada-elsewhere".parse().unwrap();
    harness.identity().register(&credential, elsewhere.clone());
    let linked = harness
        .authentication()
        .authenticate(&Presentation::bearer(credential))
        .await
        .unwrap();
    assert_eq!(linked.principal().id(), id);
    assert_eq!(linked.principal().identity(), &elsewhere);
    assert_eq!(
        harness.principals().identities(id).await.unwrap(),
        [H::identity_of("ada"), elsewhere.clone()]
    );
    // Linking it again changes nothing.
    harness.principals().link(id, &elsewhere).await.unwrap();
    assert_eq!(harness.principals().identities(id).await.unwrap().len(), 2);
}

/// An identity linked to one principal is not linked to another, and nothing is linked to a
/// principal the directory does not keep.
pub async fn an_identity_is_linked_to_at_most_one_principal<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await.principal().id();
    let bob = harness.caller("bob").await.principal().id();
    let unlinked = Identity::new("https://other.test", "carol").unwrap();

    assert_eq!(
        harness.principals().link(bob, &H::identity_of("ada")).await,
        Err(PrincipalDirectoryError::LinkedElsewhere(ada))
    );
    assert_eq!(
        harness.principals().link(unissued(9), &unlinked).await,
        Err(PrincipalDirectoryError::UnknownPrincipal(unissued(9)))
    );
    assert_eq!(
        harness.principals().identities(bob).await.unwrap(),
        [H::identity_of("bob")]
    );
    assert!(
        harness
            .principals()
            .identities(unissued(9))
            .await
            .unwrap()
            .is_empty()
    );
    // The control: the unlinked identity links to a principal the directory keeps.
    harness.principals().link(bob, &unlinked).await.unwrap();
    assert_eq!(
        harness.principals().identities(bob).await.unwrap(),
        [H::identity_of("bob"), unlinked]
    );
}

/// Callers resolving one new identity at once are all given the same principal.
pub async fn an_identity_resolved_at_once_by_many_callers_is_one_principal<H: Deployment>() {
    let harness = H::start().await;
    let identity = H::identity_of("ada");
    let directory: Arc<H::Principals> = Arc::clone(harness.principals());
    let resolving: Vec<_> = (1..=8)
        .map(|seed| {
            let directory = Arc::clone(&directory);
            let identity = identity.clone();
            tokio::spawn(async move { directory.resolve(&identity, unissued(seed)).await })
        })
        .collect();
    let mut resolved = Vec::new();
    for task in resolving {
        resolved.push(task.await.unwrap().unwrap());
    }
    let first = resolved[0];
    assert!(resolved.iter().all(|id| *id == first), "{resolved:?}");
    assert!((1..=8).any(|seed| unissued(seed) == first), "{first}");
    assert_eq!(directory.identities(first).await.unwrap(), [identity]);
}

/// Members and runners name a principal by its id; an id no principal has is made neither.
pub async fn an_id_no_principal_has_is_neither_a_member_nor_a_runner<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let acme: OrganisationName = "acme".parse().unwrap();
    harness
        .repositories()
        .create_organisation(&ada, &acme)
        .await
        .unwrap();
    let assembly = harness.assembly();
    let unknown = PrincipalDirectoryError::UnknownPrincipal(unissued(9));

    assert_eq!(
        assembly
            .members()
            .add_member(&ada, &acme, unissued(9), Role::Member)
            .await,
        Err(MembersError::Principals(unknown.clone()))
    );
    assert_eq!(
        assembly
            .runners()
            .register(
                &ada,
                &acme,
                &Scope::Organisation,
                unissued(9),
                Default::default()
            )
            .await,
        Err(RunnersError::Principals(unknown))
    );
    // The control: the id of a principal that has signed in is made both.
    let bob = harness.principal_id("bob").await;
    assembly
        .members()
        .add_member(&ada, &acme, bob, Role::Member)
        .await
        .unwrap();
    let registered = assembly
        .runners()
        .register(&ada, &acme, &Scope::Organisation, bob, Default::default())
        .await
        .unwrap();
    let listed = assembly.runners().list(&ada, &acme).await.unwrap();
    assert!(
        listed
            .iter()
            .any(|registration| registration.id == registered && registration.principal == bob),
        "{listed:?}"
    );
}

/// The SPIFFE ID of a runner of `example.org`.
fn workload(path: &str) -> SpiffeId {
    format!("spiffe://example.org/{path}").parse().unwrap()
}

/// A workload registered as a runner by its SPIFFE ID is given a principal of its own, linked to
/// the ID, and authenticates as that principal with the ID as its identity; registering it again
/// finds the same principal.
pub async fn a_workload_registered_by_its_spiffe_id_authenticates_as_its_principal<
    H: Deployment,
>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let acme: OrganisationName = "acme".parse().unwrap();
    harness
        .repositories()
        .create_organisation(&ada, &acme)
        .await
        .unwrap();
    let assembly = harness.assembly();
    let linux = workload("runner/linux");

    let registered = assembly
        .runners()
        .register_workload(
            &ada,
            &acme,
            &Scope::Organisation,
            &linux,
            Default::default(),
        )
        .await
        .unwrap();

    let listed = assembly.runners().list(&ada, &acme).await.unwrap();
    let principal = listed
        .iter()
        .find(|registration| registration.id == registered)
        .map(|registration| registration.principal)
        .unwrap();
    assert_ne!(principal, ada.principal().id());
    assert_eq!(
        harness.principals().identities(principal).await.unwrap(),
        [linux.identity().clone()]
    );
    let caller = harness
        .authentication()
        .authenticate_workload(&linux)
        .await
        .unwrap();
    assert_eq!(caller.principal().id(), principal);
    assert_eq!(caller.principal().identity(), linux.identity());
    assert_eq!(linux.identity().issuer(), "spiffe://example.org");
    assert_eq!(
        linux.identity().subject(),
        "spiffe://example.org/runner/linux"
    );

    let again = assembly
        .runners()
        .register_workload(
            &ada,
            &acme,
            &Scope::Organisation,
            &linux,
            Default::default(),
        )
        .await
        .unwrap();
    assert_ne!(again, registered);
    let listed = assembly.runners().list(&ada, &acme).await.unwrap();
    assert!(
        listed
            .iter()
            .any(|registration| registration.id == again && registration.principal == principal),
        "{listed:?}"
    );
}

/// A SPIFFE ID the operator did not grant the organisation is refused before any principal is
/// found or made (issue #537): another organisation's administrator may not register a runner by
/// a workload granted to `acme`, the answer is the same whether or not that workload is already
/// registered, and a prefix covers only the IDs below it.
pub async fn a_spiffe_id_not_granted_to_the_organisation_is_refused_and_leaves_no_principal<
    H: Deployment,
>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let bob = harness.caller("bob").await;
    let acme: OrganisationName = "acme".parse().unwrap();
    let globex: OrganisationName = "globex".parse().unwrap();
    let repositories = harness.repositories();
    repositories.create_organisation(&ada, &acme).await.unwrap();
    repositories
        .create_organisation(&bob, &globex)
        .await
        .unwrap();
    let assembly = harness.assembly();
    let linux = workload("runner/linux");
    let register = |caller: &Caller, organisation: &OrganisationName, id: &SpiffeId| {
        let runners = assembly.runners();
        let (caller, organisation, id) = (caller.clone(), organisation.clone(), id.clone());
        async move {
            runners
                .register_workload(
                    &caller,
                    &organisation,
                    &Scope::Organisation,
                    &id,
                    Default::default(),
                )
                .await
        }
    };

    assert_eq!(
        register(&bob, &globex, &linux).await,
        Err(RunnersError::NotGranted)
    );
    assert_eq!(
        harness.principals().find(linux.identity()).await.unwrap(),
        None
    );
    // `runner/` grants the IDs below it, not one that only begins with the same letters.
    let beside = workload("runner-other/linux");
    assert_eq!(
        register(&ada, &acme, &beside).await,
        Err(RunnersError::NotGranted)
    );
    assert_eq!(
        harness.principals().find(beside.identity()).await.unwrap(),
        None
    );

    // The control: acme, which it is granted to, registers it.
    register(&ada, &acme, &linux).await.unwrap();
    // Registered or not, globex is answered the same, and is given no registration.
    assert_eq!(
        register(&bob, &globex, &linux).await,
        Err(RunnersError::NotGranted)
    );
    assert!(
        assembly
            .runners()
            .list(&bob, &globex)
            .await
            .unwrap()
            .is_empty()
    );
}

/// A principal a workload registration made is registered by its id only where its SPIFFE IDs are
/// granted the organisation (issue #537): another organisation's administrator who learnt the id,
/// from a registration or `ch runner list`, is refused as by the SPIFFE ID, and given nothing. A
/// principal no SPIFFE ID is linked to is registered as before.
pub async fn a_principal_linked_to_a_spiffe_id_not_granted_is_refused_by_its_id<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let bob = harness.caller("bob").await;
    let acme: OrganisationName = "acme".parse().unwrap();
    let globex: OrganisationName = "globex".parse().unwrap();
    let repositories = harness.repositories();
    repositories.create_organisation(&ada, &acme).await.unwrap();
    repositories
        .create_organisation(&bob, &globex)
        .await
        .unwrap();
    let assembly = harness.assembly();
    let runners = assembly.runners();
    let linux = workload("runner/linux");
    let registered = runners
        .register_workload(
            &ada,
            &acme,
            &Scope::Organisation,
            &linux,
            Default::default(),
        )
        .await
        .unwrap();
    let principal = runners
        .list(&ada, &acme)
        .await
        .unwrap()
        .iter()
        .find(|registration| registration.id == registered)
        .map(|registration| registration.principal)
        .unwrap();

    assert_eq!(
        runners
            .register(
                &bob,
                &globex,
                &Scope::Organisation,
                principal,
                Default::default()
            )
            .await,
        Err(RunnersError::NotGranted)
    );
    assert!(runners.list(&bob, &globex).await.unwrap().is_empty());

    // The control: acme, which its SPIFFE ID is granted to, registers it by its id.
    runners
        .register(
            &ada,
            &acme,
            &Scope::Organisation,
            principal,
            Default::default(),
        )
        .await
        .unwrap();
    // A principal no SPIFFE ID is linked to is registered by any organisation's administrator.
    runners
        .register(
            &bob,
            &globex,
            &Scope::Organisation,
            ada.principal().id(),
            Default::default(),
        )
        .await
        .unwrap();
    assert_eq!(runners.list(&bob, &globex).await.unwrap().len(), 1);
}

/// A SPIFFE ID no registration linked is refused, and neither authenticating it nor a
/// registration the server refuses, by a caller who may not or into a pool that does not exist,
/// makes a principal for it.
pub async fn an_unregistered_spiffe_id_is_refused_and_leaves_no_principal<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let bob = harness.caller("bob").await;
    let acme: OrganisationName = "acme".parse().unwrap();
    harness
        .repositories()
        .create_organisation(&ada, &acme)
        .await
        .unwrap();
    let assembly = harness.assembly();
    let linux = workload("runner/linux");

    assert!(matches!(
        harness.authentication().authenticate_workload(&linux).await,
        Err(AuthenticationError::Identity(IdentityError::Rejected))
    ));
    assert!(matches!(
        assembly
            .runners()
            .register_workload(
                &bob,
                &acme,
                &Scope::Organisation,
                &linux,
                Default::default()
            )
            .await,
        Err(RunnersError::Access(_))
    ));
    assert!(matches!(
        assembly
            .runners()
            .register_workload(
                &ada,
                &acme,
                &Scope::Pool("absent".parse().unwrap()),
                &linux,
                Default::default()
            )
            .await,
        Err(RunnersError::Registry(RunnerRegistryError::NoPool(_)))
    ));
    assert_eq!(
        harness.principals().find(linux.identity()).await.unwrap(),
        None
    );

    // The control: the administrator's registration makes and links it.
    assembly
        .runners()
        .register_workload(
            &ada,
            &acme,
            &Scope::Organisation,
            &linux,
            Default::default(),
        )
        .await
        .unwrap();
    assert!(
        harness
            .principals()
            .find(linux.identity())
            .await
            .unwrap()
            .is_some()
    );
    // Another workload of the same trust domain is still refused.
    assert!(matches!(
        harness
            .authentication()
            .authenticate_workload(&workload("runner/other"))
            .await,
        Err(AuthenticationError::Identity(IdentityError::Rejected))
    ));
}

/// A bearer token whose issuer has the form of a SPIFFE trust domain is refused, whatever its
/// case, and makes no principal: only a workload's SVID names a SPIFFE ID.
pub async fn a_bearer_token_issued_by_a_trust_domain_is_refused<H: Deployment>() {
    let harness = H::start().await;
    for (credential, issuer) in [
        ("token-spiffe", "spiffe://example.org"),
        ("token-spiffe-upper", "SPIFFE://example.org"),
    ] {
        let identity = Identity::new(issuer, "spiffe://example.org/runner/linux").unwrap();
        let credential: Credential = credential.parse().unwrap();
        harness.identity().register(&credential, identity.clone());
        assert!(
            matches!(
                harness
                    .authentication()
                    .authenticate(&Presentation::bearer(credential))
                    .await,
                Err(AuthenticationError::Identity(IdentityError::Rejected))
            ),
            "{issuer}"
        );
        assert_eq!(
            harness.principals().find(&identity).await.unwrap(),
            None,
            "{issuer}"
        );
    }
    // The control: the same subject from another issuer authenticates.
    let identity = Identity::new("https://id.test", "spiffe://example.org/runner/linux").unwrap();
    let credential: Credential = "token-https".parse().unwrap();
    harness.identity().register(&credential, identity.clone());
    let caller = harness
        .authentication()
        .authenticate(&Presentation::bearer(credential))
        .await
        .unwrap();
    assert_eq!(caller.principal().identity(), &identity);
}
