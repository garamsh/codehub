//! Organisations, repositories, staging and object grants through the driving ports.

use crate::contract::{Deployment, MAX_UPLOAD_SIZE, draft, scoped_bot};
use app::domain::ledger::changeset::Change;
use app::domain::organisation::name::{OrganisationName, RepositoryName};
use app::domain::store::address::Address;
use app::domain::store::file::{File, FileKind};
use app::domain::store::upload::UploadId;
use app::domain::workspaces::draft::DraftId;
use app::port::driven::organisation::authorisation_decision::Action;
use app::port::driven::organisation::membership::Role;
use app::port::driven::organisation::repository_directory::DirectoryError;
use app::port::driven::store::object_store::{GrantMethod, Holder, ObjectStore};
use app::port::driven::workspaces::draft_store::DraftStoreError;
use app::port::driving::organisation::AccessError;
use app::port::driving::organisation::members::Members;
use app::port::driving::organisation::repositories::{Repositories, RepositoriesError};
use app::port::driving::store::upload::{Upload, UploadAnswer, UploadsError};
use app::port::driving::workspaces::source_control::LandError;
use app::port::driving::workspaces::source_control::ReadFileError;
use app::port::driving::workspaces::source_control::WorkspaceError;
use app::port::driving::workspaces::source_control::{SourceControl, SourceControlError};
use app::use_case::organisation::administration::Administration;
use app::use_case::organisation::members::{MembersAdapters, MembersService};

/// Two repositories keep independent main refs.
pub async fn two_repositories_keep_independent_main_refs<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let one = harness.repository(&ada, "one").await;
    let two = harness.repository(&ada, "two").await;
    assert_ne!(one.id, two.id);

    let draft = draft("first");
    one.stage(&ada, &draft, &[("a", "in one\n")]).await;
    let landed = one.land(&ada, &draft, "first").await.unwrap();

    assert_eq!(one.main().await, Some(landed));
    assert_eq!(two.main().await, None);
    assert_eq!(one.read("a").await.as_deref(), Some("in one\n"));
    assert_eq!(two.read("a").await, None);
    // Reading through the port agrees: the file is in one repository and not in the other.
    let path = "a".parse().unwrap();
    assert!(
        harness
            .source_control()
            .read_file(&ada, one.id, None, &path)
            .await
            .is_ok()
    );
    assert_eq!(
        harness
            .source_control()
            .read_file(&ada, two.id, None, &path)
            .await,
        Err(SourceControlError::ReadFile(ReadFileError::NotFound(path)))
    );

    // Landing in the second leaves the first where it was.
    two.stage(&ada, &draft, &[("b", "in two\n")]).await;
    let landed_two = two.land(&ada, &draft, "second").await.unwrap();
    assert_eq!(two.main().await, Some(landed_two));
    assert_eq!(one.main().await, Some(landed));
    assert_eq!(two.read("a").await, None);
}

/// Staging a file whose object was never uploaded is rejected.
pub async fn staging_a_file_whose_object_was_never_uploaded_is_rejected<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let other = harness.repository(&ada, "other").await;
    let draft = draft("draft");
    let content = Address::of(b"bytes");
    let file = Change::File(File {
        chunked: false,
        kind: FileKind::Regular,
        content,
    });
    let source_control = harness.source_control();
    let path = || "a".parse().unwrap();

    assert_eq!(
        source_control
            .stage(&ada, repo.id, &draft, path(), file, Vec::new())
            .await,
        Err(SourceControlError::Workspace(
            WorkspaceError::ObjectMissing(content)
        ))
    );

    // Control: uploaded to another repository it is still missing here; uploaded here it stages.
    assert_eq!(other.upload("bytes").await, content);
    assert_eq!(
        source_control
            .stage(&ada, repo.id, &draft, path(), file, Vec::new())
            .await,
        Err(SourceControlError::Workspace(
            WorkspaceError::ObjectMissing(content)
        ))
    );
    // Stored here but not accepted for this draft it is answered the same (ADR 0113).
    assert_eq!(repo.upload("bytes").await, content);
    assert_eq!(
        source_control
            .stage(&ada, repo.id, &draft, path(), file, Vec::new())
            .await,
        Err(SourceControlError::Workspace(
            WorkspaceError::ObjectMissing(content)
        ))
    );
    assert_eq!(repo.upload_for(&ada, &draft, "bytes").await, content);
    assert_eq!(
        source_control
            .stage(&ada, repo.id, &draft, path(), file, Vec::new())
            .await,
        Ok(())
    );
}

/// Content the draft's base holds at a path, which the caller may read, is staged at that path
/// without an upload; at another path, where neither the draft nor its base holds it, it is
/// answered as never uploaded, though the store holds it (ADR 0113).
pub async fn content_the_base_holds_at_a_path_is_staged_there_without_an_upload<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    repo.stage(&ada, &draft("seed"), &[("a.txt", "base\n")])
        .await;
    repo.land(&ada, &draft("seed"), "seed").await.unwrap();
    let content = Address::of(b"base\n");
    let source_control = harness.source_control();
    let stage = |path: &str| {
        let path = path.parse().unwrap();
        let (source_control, ada) = (&source_control, &ada);
        let file = Change::File(File {
            chunked: false,
            kind: FileKind::Executable,
            content,
        });
        async move {
            source_control
                .stage(ada, repo.id, &draft("work"), path, file, Vec::new())
                .await
        }
    };

    assert_eq!(
        stage("b.txt").await,
        Err(SourceControlError::Workspace(
            WorkspaceError::ObjectMissing(content)
        ))
    );
    // The control: at the path the base holds it, the same content is staged.
    assert_eq!(stage("a.txt").await, Ok(()));
}

/// Staging then landing then reading returns the download grant of the staged content.
pub async fn staging_then_landing_then_reading_returns_the_download_grant_of_the_staged_content<
    H: Deployment,
>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let draft = draft("draft");
    let content = repo.upload_for(&ada, &draft, "#!/bin/sh\n").await;
    let source_control = harness.source_control();
    let path = "bin/run".parse().unwrap();
    source_control
        .stage(
            &ada,
            repo.id,
            &draft,
            "bin/run".parse().unwrap(),
            Change::File(File {
                chunked: false,
                kind: FileKind::Executable,
                content,
            }),
            Vec::new(),
        )
        .await
        .unwrap();

    repo.land(&ada, &draft, "add run").await.unwrap();
    let read = source_control
        .read_file(&ada, repo.id, None, &path)
        .await
        .unwrap();

    assert_eq!(read.kind, FileKind::Executable);
    assert_eq!(read.download.method, GrantMethod::Get);
    let staged = harness
        .objects()
        .download_grant(repo.id, content, Holder::Client)
        .await
        .unwrap();
    let unrelated = harness
        .objects()
        .download_grant(repo.id, Address::of(b"other"), Holder::Client)
        .await
        .unwrap();
    assert_eq!(read.download.url, staged.url);
    assert_ne!(read.download.url, unrelated.url);
}

/// A staged deletion removes the file when it lands.
pub async fn a_staged_deletion_removes_the_file_when_it_lands<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let seed = draft("seed");
    repo.stage(&ada, &seed, &[("a", "a\n"), ("b", "b\n")]).await;
    repo.land(&ada, &seed, "seed").await.unwrap();

    let delete = draft("delete");
    harness
        .source_control()
        .stage(
            &ada,
            repo.id,
            &delete,
            "a".parse().unwrap(),
            Change::Deletion,
            Vec::new(),
        )
        .await
        .unwrap();
    repo.land(&ada, &delete, "delete a").await.unwrap();

    assert_eq!(repo.read("a").await, None);
    assert_eq!(repo.read("b").await.as_deref(), Some("b\n"));
}

/// Creating a repository or an organisation twice is rejected.
pub async fn creating_a_repository_or_an_organisation_twice_is_rejected<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repositories = harness.repositories();
    let acme: OrganisationName = "acme".parse().unwrap();
    let other: OrganisationName = "other".parse().unwrap();
    let app: RepositoryName = "app".parse().unwrap();

    // Nobody administers an organisation that does not exist, so the caller is denied.
    assert_eq!(
        repositories.create_repository(&ada, &acme, &app).await,
        Err(RepositoriesError::Access(AccessError::Denied(
            Action::CreateRepository
        )))
    );
    repositories.create_organisation(&ada, &acme).await.unwrap();
    repositories
        .create_organisation(&ada, &other)
        .await
        .unwrap();
    let id = repositories
        .create_repository(&ada, &acme, &app)
        .await
        .unwrap();

    assert_eq!(
        repositories.create_repository(&ada, &acme, &app).await,
        Err(RepositoriesError::Directory(
            DirectoryError::RepositoryExists(acme.clone(), app.clone())
        ))
    );
    assert_eq!(
        repositories.create_organisation(&ada, &acme).await,
        Err(RepositoriesError::Directory(
            DirectoryError::OrganisationExists(acme.clone())
        ))
    );
    // Controls: the same repository name in another organisation is free, and the first
    // repository is found under its name and still holds its identifier.
    let in_other = repositories
        .create_repository(&ada, &other, &app)
        .await
        .unwrap();
    assert_ne!(in_other, id);
    assert_eq!(
        repositories.find_repository(&ada, &acme, &app).await,
        Ok(id)
    );
    assert_eq!(
        repositories
            .find_repository(&ada, &acme, &"missing".parse().unwrap())
            .await,
        Err(RepositoriesError::Directory(
            DirectoryError::RepositoryNotFound(acme, "missing".parse().unwrap())
        ))
    );
}

/// Landing removes the draft.
pub async fn landing_removes_the_draft<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let bob = harness.caller("bob").await;
    MembersService::new(
        MembersAdapters {
            directory: harness.directory().clone(),
            authorisation: harness.authorisation().clone(),
            membership: harness.membership().clone(),
            principals: harness.principals().clone(),
        },
        Administration::BuiltIn,
    )
    .add_member(
        &ada,
        &"acme".parse().unwrap(),
        bob.principal().id(),
        Role::Admin,
    )
    .await
    .unwrap();
    let work = draft("work");
    repo.stage(&ada, &work, &[("a", "a\n")]).await;
    repo.stage(&bob, &work, &[("b", "b\n")]).await;

    repo.land(&ada, &work, "ada's").await.unwrap();

    assert_eq!(
        repo.land(&ada, &work, "ada's again").await,
        Err(SourceControlError::Land(LandError::Drafts(
            DraftStoreError::NotFound(DraftId {
                principal: ada.principal().id(),
                name: work.clone()
            })
        )))
    );
    // Control: another principal's draft of the same name was not removed with it.
    assert!(repo.land(&bob, &work, "bob's").await.is_ok());
    assert_eq!(repo.read("b").await.as_deref(), Some("b\n"));
}

/// A bot whose scope names no write is granted no upload, has none accepted and stages nothing, as
/// it may not work in a draft (ADR 0102, ADR 0105); its owner is granted the same content, and
/// stages it.
pub async fn a_bot_whose_scope_names_no_write_is_granted_accepted_and_staged_nothing<
    H: Deployment,
>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let source_control = harness.source_control();
    let reader = scoped_bot(&ada, "codehub:repo.read");
    let denied = Err(SourceControlError::Access(AccessError::Denied(
        Action::Write,
    )));
    let contents = vec![Upload {
        address: Address::of(b"bot"),
        size: 3,
    }];

    let granted = source_control
        .request_uploads(&reader, repo.id, &draft("work"), contents.clone(), 0)
        .await;
    assert_eq!(granted.map(|_| ()), denied);
    let accepted = source_control
        .accept_uploads(
            &reader,
            repo.id,
            &draft("work"),
            vec![UploadId::from_bytes([7; 16])],
            0,
        )
        .await;
    assert_eq!(accepted.map(|_| ()), denied);
    // Content the owner's draft holds, so that only the scope keeps the bot from staging it.
    let held = repo.upload_for(&ada, &draft("work"), "held").await;
    let file = Change::File(File {
        chunked: false,
        kind: FileKind::Regular,
        content: held,
    });
    let work = draft("work");
    let stage = |caller| {
        source_control.stage(
            caller,
            repo.id,
            &work,
            "a".parse().unwrap(),
            file,
            Vec::new(),
        )
    };
    assert_eq!(stage(&reader).await, denied);
    // The control: the owner is granted the same content for the same draft, and stages it.
    let answers = source_control
        .request_uploads(&ada, repo.id, &draft("work"), contents, 0)
        .await
        .unwrap();
    assert!(matches!(answers[..], [UploadAnswer::Granted { .. }]));
    assert_eq!(stage(&ada).await, Ok(()));
}

/// An upload grant above the maximum size is refused.
pub async fn an_upload_grant_above_the_maximum_size_is_refused<H: Deployment>() {
    let harness = H::start().await;
    let ada = harness.caller("ada").await;
    let repo = harness.repository(&ada, "acme").await;
    let source_control = harness.source_control();
    let upload = |size| {
        vec![Upload {
            address: Address::of(b"big"),
            size,
        }]
    };

    assert_eq!(
        source_control
            .request_uploads(
                &ada,
                repo.id,
                &draft("work"),
                upload(MAX_UPLOAD_SIZE + 1),
                0
            )
            .await,
        Err(SourceControlError::Upload(UploadsError::TooLarge {
            size: MAX_UPLOAD_SIZE + 1,
            max_size: MAX_UPLOAD_SIZE
        }))
    );
    // Control: a grant for the maximum size is issued, to put with that length.
    let answers = source_control
        .request_uploads(&ada, repo.id, &draft("work"), upload(MAX_UPLOAD_SIZE), 0)
        .await
        .unwrap();
    let [UploadAnswer::Granted { grant, .. }] = &answers[..] else {
        panic!("not granted: {answers:?}");
    };
    assert_eq!(grant.method, GrantMethod::Put);
    assert_eq!(
        grant.headers,
        [("content-length".to_owned(), MAX_UPLOAD_SIZE.to_string())]
    );
}
