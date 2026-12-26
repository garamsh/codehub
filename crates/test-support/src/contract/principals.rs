//! Principals: the id each verified identity resolves to, and identities linked to one principal
//! (ADR 0091).

use std::sync::Arc;

use app::domain::access::credential::{Credential, Presentation};
use app::domain::access::principal::{Identity, PrincipalId};
use app::domain::tenancy::name::OrganisationName;
use app::port::driven::access::membership::Role;
use app::port::driven::access::principal_directory::{PrincipalDirectory, PrincipalDirectoryError};
use app::port::driving::access::authentication::Authentication;
use app::port::driving::access::members::{Members, MembersError};
use app::port::driving::checks::runners::{Runners, RunnersError, Scope};
use app::port::driving::tenancy::repositories::Repositories;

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
