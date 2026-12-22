//! The organisations' npm registries (ADR 0109), through the packages port: a package belongs to
//! the repository its `repository` field names, a version is published once, and a package is
//! read with `image_pull` and published with `image_push`.

use std::sync::Arc;

use crate::contract::access::Admin;
use crate::contract::{Deployment, NPM_URL};
use app::domain::access::principal::Caller;
use app::domain::registry::package::{
    DistTag, PackageName, PackageVersion, RepositoryUrlError, TarballDigest,
};
use app::domain::tenancy::name::{OrganisationName, RepositoryName};
use app::port::driven::access::membership::{Access, Role};
use app::port::driving::registry::packages::{Packages, PackagesError, Publication};
use app::port::driving::tenancy::repositories::Repositories;

fn acme() -> OrganisationName {
    "acme".parse().unwrap()
}

fn kit() -> PackageName {
    "@acme/kit".parse().unwrap()
}

fn version(text: &str) -> PackageVersion {
    text.parse().unwrap()
}

fn tag(text: &str) -> DistTag {
    text.parse().unwrap()
}

/// The URL of the repository `acme/<repository>` of the deployment.
fn url_of(repository: &str) -> String {
    format!("{NPM_URL}/acme/{repository}")
}

/// A publication of `version` of `@acme/kit` from the repository `url` names, carrying `tarball`
/// and its integrity.
fn publication(version_text: &str, url: Option<&str>, tarball: &[u8]) -> Publication {
    Publication {
        name: kit(),
        version: version(version_text),
        manifest: format!(r#"{{"name":"@acme/kit","version":"{version_text}"}}"#),
        repository_url: url.map(str::to_owned),
        tags: Vec::new(),
        integrity: Some(TarballDigest::of(tarball)),
        tarball: tarball.to_vec(),
    }
}

/// Creates the repository `acme/<name>` beside `acme/app`.
async fn second<H: Deployment>(harness: &H, owner: &Caller, name: &str) {
    let name: RepositoryName = name.parse().unwrap();
    harness
        .repositories()
        .create_repository(owner, &acme(), &name)
        .await
        .unwrap();
}

/// A version published with the URL of the repository is read back: its manifest, its tarball as
/// it was sent, and `latest` pointing at it. `git+`, a `.git` at the end and the host in another
/// case name the same repository.
pub async fn a_published_version_is_read_back<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    harness.repository(&ada, "acme").await;
    let npm = harness.npm();

    npm.publish(
        &ada,
        &acme(),
        publication("1.0.0", Some(&url_of("app")), b"one"),
    )
    .await
    .unwrap();
    npm.publish(
        &ada,
        &acme(),
        publication(
            "1.1.0",
            Some("git+https://CODEHUB.test/acme/app.git"),
            b"two",
        ),
    )
    .await
    .unwrap();

    let read = npm.packument(&ada, &acme(), &kit()).await.unwrap();
    let versions: Vec<_> = read
        .versions
        .iter()
        .map(|published| published.version.to_string())
        .collect();
    assert_eq!(versions, ["1.0.0", "1.1.0"]);
    let first = read.versions.first().unwrap();
    assert_eq!(first.digest, TarballDigest::of(b"one"));
    assert_eq!(first.manifest, r#"{"name":"@acme/kit","version":"1.0.0"}"#);
    assert_eq!(read.tags, [(DistTag::latest(), version("1.1.0"))]);
    assert_eq!(
        npm.tarball(&ada, &acme(), &kit(), &version("1.0.0"))
            .await
            .unwrap(),
        b"one"
    );
    // Control: a version never published has no tarball.
    assert_eq!(
        npm.tarball(&ada, &acme(), &kit(), &version("2.0.0")).await,
        Err(PackagesError::NotFound)
    );
}

/// A publication is refused, saying how to fix it, where the `repository` field is missing,
/// names another server or no repository, names a repository of another organisation, or the
/// package's scope is not the organisation's name.
pub async fn the_repository_field_must_name_a_repository_of_the_organisation<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    harness.repository(&ada, "acme").await;
    harness.repository(&ada, "other").await;
    let npm = harness.npm();
    let refused = |url: Option<&'static str>| {
        let npm = &npm;
        let ada = &ada;
        async move {
            npm.publish(ada, &acme(), publication("1.0.0", url, b"one"))
                .await
                .unwrap_err()
        }
    };

    assert!(matches!(
        refused(None).await,
        PackagesError::NoRepository(_)
    ));
    assert!(matches!(
        refused(Some("https://elsewhere.test/acme/app")).await,
        PackagesError::RepositoryUrl(RepositoryUrlError::Host, _)
    ));
    assert!(matches!(
        refused(Some("ssh://codehub.test/acme/app")).await,
        PackagesError::RepositoryUrl(RepositoryUrlError::Scheme, _)
    ));
    assert!(matches!(
        refused(Some("https://codehub.test/acme")).await,
        PackagesError::RepositoryUrl(RepositoryUrlError::Path, _)
    ));
    assert_eq!(
        refused(Some("https://codehub.test/other/app")).await,
        PackagesError::RepositoryOfOtherOrganisation
    );
    assert!(matches!(
        refused(Some("https://codehub.test/acme/nothing")).await,
        PackagesError::PublishDenied
    ));
    let mut scoped = publication("1.0.0", Some("https://codehub.test/other/app"), b"one");
    scoped.name = "@other/kit".parse().unwrap();
    assert_eq!(
        npm.publish(&ada, &acme(), scoped).await,
        Err(PackagesError::OtherScope)
    );
    // Control: none of them published anything, and the right URL does.
    assert_eq!(
        npm.packument(&ada, &acme(), &kit()).await.map(|_| ()),
        Err(PackagesError::NotFound)
    );
    npm.publish(
        &ada,
        &acme(),
        publication("1.0.0", Some(&url_of("app")), b"one"),
    )
    .await
    .unwrap();
}

/// A publication carries the integrity of its tarball, which the registry checks against the
/// bytes it was sent.
pub async fn the_integrity_is_required_and_checked<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    harness.repository(&ada, "acme").await;
    let npm = harness.npm();
    let url = url_of("app");

    let mut without = publication("1.0.0", Some(&url), b"one");
    without.integrity = None;
    assert_eq!(
        npm.publish(&ada, &acme(), without).await,
        Err(PackagesError::NoIntegrity)
    );
    let mut other = publication("1.0.0", Some(&url), b"one");
    other.integrity = Some(TarballDigest::of(b"two"));
    assert_eq!(
        npm.publish(&ada, &acme(), other).await,
        Err(PackagesError::IntegrityMismatch)
    );
    // Control: the same version with its own integrity is published.
    npm.publish(&ada, &acme(), publication("1.0.0", Some(&url), b"one"))
        .await
        .unwrap();
}

/// A version is published once: publishing it again is refused, and of two publications of it at
/// once one is, and the tarball read is the one it carried.
pub async fn a_version_is_published_once<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    harness.repository(&ada, "acme").await;
    let npm = Arc::new(harness.npm());
    let url = url_of("app");

    npm.publish(&ada, &acme(), publication("1.0.0", Some(&url), b"one"))
        .await
        .unwrap();
    assert_eq!(
        npm.publish(&ada, &acme(), publication("1.0.0", Some(&url), b"other"))
            .await,
        Err(PackagesError::VersionExists)
    );
    assert_eq!(
        npm.tarball(&ada, &acme(), &kit(), &version("1.0.0"))
            .await
            .unwrap(),
        b"one"
    );

    let racing = |bytes: &'static [u8]| {
        let npm = Arc::clone(&npm);
        let ada = ada.clone();
        let url = url.clone();
        tokio::spawn(async move {
            npm.publish(&ada, &acme(), publication("2.0.0", Some(&url), bytes))
                .await
        })
    };
    let (left, right) = (racing(b"left"), racing(b"right"));
    let (left, right) = (left.await.unwrap(), right.await.unwrap());
    let won: &[u8] = match (&left, &right) {
        (Ok(()), Err(PackagesError::VersionExists)) => b"left",
        (Err(PackagesError::VersionExists), Ok(())) => b"right",
        _ => panic!("one publication succeeds: {left:?}, {right:?}"),
    };
    assert_eq!(
        npm.tarball(&ada, &acme(), &kit(), &version("2.0.0"))
            .await
            .unwrap(),
        won
    );
}

/// The first publication binds the name to its repository: a publication from another is
/// refused, naming the repository only to a caller who may read it.
pub async fn a_name_belongs_to_the_repository_that_first_published_it<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let bob = harness.caller("bob").await;
    harness.repository(&ada, "acme").await;
    second(&harness, &ada, "web").await;
    let admin = Admin {
        harness: &harness,
        caller: &ada,
    };
    admin.add(&bob, Role::Member).await;
    admin.grant_on(&bob, "web", "", Access::ImagePush).await;
    let npm = harness.npm();

    npm.publish(
        &ada,
        &acme(),
        publication("1.0.0", Some(&url_of("app")), b"one"),
    )
    .await
    .unwrap();

    assert_eq!(
        npm.publish(
            &ada,
            &acme(),
            publication("1.1.0", Some(&url_of("web")), b"two")
        )
        .await,
        Err(PackagesError::NameTaken(Some((
            acme(),
            "app".parse().unwrap()
        ))))
    );
    assert_eq!(
        npm.publish(
            &bob,
            &acme(),
            publication("1.1.0", Some(&url_of("web")), b"two")
        )
        .await,
        Err(PackagesError::PublishDenied)
    );
    // Control: bob publishes another name from the repository he may push to.
    let mut other = publication("1.0.0", Some(&url_of("web")), b"two");
    other.name = "@acme/other".parse().unwrap();
    other.manifest = r#"{"name":"@acme/other","version":"1.0.0"}"#.to_owned();
    npm.publish(&bob, &acme(), other).await.unwrap();
}

/// A package is read with `image_pull` on its repository and published with `image_push`; to a
/// caller with neither it is not there.
pub async fn a_package_is_read_with_image_pull_and_published_with_image_push<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let bob = harness.caller("bob").await;
    let cat = harness.caller("cat").await;
    let dan = harness.caller("dan").await;
    harness.repository(&ada, "acme").await;
    let admin = Admin {
        harness: &harness,
        caller: &ada,
    };
    for member in [&bob, &cat, &dan] {
        admin.add(member, Role::Member).await;
    }
    admin.grant(&cat, "", Access::ImagePull).await;
    admin.grant(&dan, "", Access::ImagePush).await;
    admin.grant(&bob, "", Access::Write).await;
    let npm = harness.npm();
    let url = url_of("app");
    npm.publish(&ada, &acme(), publication("1.0.0", Some(&url), b"one"))
        .await
        .unwrap();

    for hidden in [&bob, &dan] {
        assert_eq!(
            npm.packument(hidden, &acme(), &kit()).await.map(|_| ()),
            Err(PackagesError::NotFound)
        );
        assert_eq!(
            npm.tarball(hidden, &acme(), &kit(), &version("1.0.0"))
                .await,
            Err(PackagesError::NotFound)
        );
    }
    assert_eq!(
        npm.tarball(&cat, &acme(), &kit(), &version("1.0.0"))
            .await
            .unwrap(),
        b"one"
    );
    assert!(matches!(
        npm.publish(&cat, &acme(), publication("1.1.0", Some(&url), b"two"))
            .await,
        Err(PackagesError::PublishDenied)
    ));
    assert!(matches!(
        npm.publish(&bob, &acme(), publication("1.1.0", Some(&url), b"two"))
            .await,
        Err(PackagesError::PublishDenied)
    ));
    // Control: the holder of `image_push` publishes, though it does not read.
    npm.publish(&dan, &acme(), publication("1.1.0", Some(&url), b"two"))
        .await
        .unwrap();
    assert_eq!(
        npm.packument(&cat, &acme(), &kit())
            .await
            .unwrap()
            .versions
            .len(),
        2
    );
}

/// Who may not publish a name whatever the publication says is refused before it is read: one
/// outside the name's scope, and one without `image_push` on the repository the name is bound to.
/// An unbound name is left to the publication, and the refusal reads as one for a repository
/// that does not exist.
pub async fn a_bound_name_is_refused_before_the_publication_is_read<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let bob = harness.caller("bob").await;
    let cat = harness.caller("cat").await;
    harness.repository(&ada, "acme").await;
    second(&harness, &ada, "web").await;
    let admin = Admin {
        harness: &harness,
        caller: &ada,
    };
    admin.add(&bob, Role::Member).await;
    admin.add(&cat, Role::Member).await;
    admin.grant_on(&bob, "web", "", Access::ImagePush).await;
    admin.grant(&cat, "", Access::ImagePull).await;
    let npm = harness.npm();
    npm.publish(
        &ada,
        &acme(),
        publication("1.0.0", Some(&url_of("app")), b"one"),
    )
    .await
    .unwrap();

    for refused in [&bob, &cat] {
        assert_eq!(
            npm.may_publish(refused, &acme(), &kit()).await,
            Err(PackagesError::PublishDenied)
        );
    }
    assert_eq!(
        npm.may_publish(&ada, &"other".parse().unwrap(), &kit())
            .await,
        Err(PackagesError::OtherScope)
    );
    let unbound: PackageName = "@acme/unbound".parse().unwrap();
    assert_eq!(npm.may_publish(&bob, &acme(), &unbound).await, Ok(()));
    // Control: the holder of `image_push` on the bound repository may.
    assert_eq!(npm.may_publish(&ada, &acme(), &kit()).await, Ok(()));
    // The refusal before the read is the one a repository that does not exist is given.
    let mut nowhere = publication("1.0.0", Some(&url_of("nowhere")), b"one");
    nowhere.name = unbound;
    nowhere.manifest = r#"{"name":"@acme/unbound","version":"1.0.0"}"#.to_owned();
    let after = npm.publish(&bob, &acme(), nowhere).await;
    assert_eq!(after, Err(PackagesError::PublishDenied));
    assert_eq!(
        after.map_err(|error| error.to_string()),
        Err(PackagesError::PublishDenied.to_string())
    );
}

/// A dist-tag is pointed at a published version and removed with `image_push`; `latest` is not
/// removed.
pub async fn dist_tags_point_at_published_versions<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let cat = harness.caller("cat").await;
    harness.repository(&ada, "acme").await;
    let admin = Admin {
        harness: &harness,
        caller: &ada,
    };
    admin.add(&cat, Role::Member).await;
    admin.grant(&cat, "", Access::ImagePull).await;
    let npm = harness.npm();
    let url = url_of("app");
    let mut first = publication("1.0.0", Some(&url), b"one");
    first.tags = vec![tag("next")];
    npm.publish(&ada, &acme(), first).await.unwrap();

    // The first version is `latest` too, whatever tag it names.
    assert_eq!(
        npm.dist_tags(&ada, &acme(), &kit()).await.unwrap(),
        [
            (DistTag::latest(), version("1.0.0")),
            (tag("next"), version("1.0.0")),
        ]
    );
    // A later publication naming its tags points those, and not `latest`.
    let mut later = publication("1.1.0-rc.1", Some(&url), b"later");
    later.tags = vec![tag("next")];
    npm.publish(&ada, &acme(), later).await.unwrap();
    assert_eq!(
        npm.dist_tags(&ada, &acme(), &kit()).await.unwrap(),
        [
            (DistTag::latest(), version("1.0.0")),
            (tag("next"), version("1.1.0-rc.1")),
        ]
    );
    // One that names none points `latest`.
    npm.publish(&ada, &acme(), publication("2.0.0-rc.1", Some(&url), b"two"))
        .await
        .unwrap();
    assert_eq!(
        npm.dist_tags(&ada, &acme(), &kit()).await.unwrap(),
        [
            (DistTag::latest(), version("2.0.0-rc.1")),
            (tag("next"), version("1.1.0-rc.1")),
        ]
    );
    npm.set_tag(&ada, &acme(), &kit(), &DistTag::latest(), &version("1.0.0"))
        .await
        .unwrap();
    npm.set_tag(&ada, &acme(), &kit(), &tag("next"), &version("2.0.0-rc.1"))
        .await
        .unwrap();
    assert_eq!(
        npm.set_tag(&ada, &acme(), &kit(), &tag("beta"), &version("3.0.0"))
            .await,
        Err(PackagesError::NoVersion)
    );
    assert_eq!(
        npm.set_tag(&cat, &acme(), &kit(), &tag("beta"), &version("1.0.0"))
            .await,
        Err(PackagesError::Denied)
    );
    assert_eq!(
        npm.remove_tag(&ada, &acme(), &kit(), &DistTag::latest())
            .await,
        Err(PackagesError::Latest)
    );
    npm.remove_tag(&ada, &acme(), &kit(), &tag("next"))
        .await
        .unwrap();
    assert_eq!(
        npm.remove_tag(&ada, &acme(), &kit(), &tag("next")).await,
        Err(PackagesError::NotFound)
    );
    assert_eq!(
        npm.dist_tags(&cat, &acme(), &kit()).await.unwrap(),
        [(DistTag::latest(), version("1.0.0"))]
    );
}

/// The packages of a deleted repository are not there, and their names stay bound to it: another
/// repository publishes none of them.
pub async fn a_deleted_repository_hides_its_packages_and_keeps_their_names<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    harness.repository(&ada, "acme").await;
    let npm = harness.npm();
    let url = url_of("app");
    npm.publish(&ada, &acme(), publication("1.0.0", Some(&url), b"one"))
        .await
        .unwrap();

    harness
        .repositories()
        .delete_repository(&ada, &acme(), &"app".parse().unwrap(), 0)
        .await
        .unwrap();

    assert_eq!(
        npm.packument(&ada, &acme(), &kit()).await.map(|_| ()),
        Err(PackagesError::NotFound)
    );
    assert_eq!(
        npm.tarball(&ada, &acme(), &kit(), &version("1.0.0")).await,
        Err(PackagesError::NotFound)
    );
    // The deleted repository's name is held until the purge, so another repository is refused
    // it, before the publication is read.
    second(&harness, &ada, "web").await;
    let web = url_of("web");
    assert_eq!(
        npm.may_publish(&ada, &acme(), &kit()).await,
        Err(PackagesError::PublishDenied)
    );
    assert_eq!(
        npm.publish(&ada, &acme(), publication("1.1.0", Some(&web), b"two"))
            .await,
        Err(PackagesError::PublishDenied)
    );
    // Control: the new repository publishes a name of its own.
    let mut other = publication("1.0.0", Some(&web), b"two");
    other.name = "@acme/other".parse().unwrap();
    other.manifest = r#"{"name":"@acme/other","version":"1.0.0"}"#.to_owned();
    npm.publish(&ada, &acme(), other).await.unwrap();
}
