//! `release` and `refs`: the release refs of the selected repository, and every ref the caller may
//! read (ADR 0074).

use std::io::Write;

use super::{Context, Session, print_json};
use crate::api::Api;
use crate::cli::Release;
use crate::failure::Failure;
use crate::state::RepositoryRef;
use crate::wire::{ListedRef, PutReleaseRef};

/// Creates, moves or deletes `release/<name>`. The ref is read first, so that it is moved or
/// deleted only from where it was found.
pub(super) async fn release(
    context: &Context,
    arguments: &Release,
    json: bool,
    out: &mut impl Write,
) -> Result<(), Failure> {
    let name = arguments.name.as_str();
    // A URL drops `.` and `..` segments, which would send the request to another ref.
    if name
        .split('/')
        .any(|segment| segment == "." || segment == "..")
    {
        return Err(Failure::Usage(
            "`ch` cannot send a release name with a `.` or `..` segment".to_owned(),
        ));
    }
    let session = Session::open(context).await?;
    let repository = session.repository()?;
    let api = session.api(context);
    let held = find(&api, repository, &format!("release/{name}")).await?;

    if arguments.delete {
        let held = held.ok_or_else(|| Failure::Other(format!("no release ref {name}")))?;
        return api
            .delete_release_ref(repository, name, &held.changeset)
            .await;
    }

    let folder = arguments.folder.clone();
    if held.is_some() && folder.is_some() {
        return Err(Failure::Usage(
            "a release ref keeps the folder it was created with; drop --folder".to_owned(),
        ));
    }
    let bound_by_folder =
        folder.is_some() || held.as_ref().is_some_and(|held| held.folder.is_some());
    let target = match &arguments.changeset {
        Some(changeset) => changeset.clone(),
        None if bound_by_folder => {
            return Err(Failure::Usage(
                "name the changeset: the last-green of a folder cannot be read yet".to_owned(),
            ));
        }
        None => find(&api, repository, "last-green")
            .await?
            .map(|last_green| last_green.changeset)
            .ok_or_else(|| Failure::Other("there is no last-green yet".to_owned()))?,
    };
    let body = PutReleaseRef {
        target,
        expected: held.map(|held| held.changeset),
        folder,
    };
    let released = api.put_release_ref(repository, name, &body).await?;
    if json {
        print_json(out, &released)
    } else {
        print_ref(out, &released)
    }
}

/// Prints each ref the caller may read: its name, changeset and, where it names one, folder.
pub(super) async fn refs(
    context: &Context,
    json: bool,
    out: &mut impl Write,
) -> Result<(), Failure> {
    let session = Session::open(context).await?;
    let listed = session.api(context).refs(session.repository()?).await?;
    if json {
        return print_json(out, &listed.refs);
    }
    for listed in &listed.refs {
        print_ref(out, listed)?;
    }
    Ok(())
}

async fn find(
    api: &Api<'_>,
    repository: &RepositoryRef,
    name: &str,
) -> Result<Option<ListedRef>, Failure> {
    Ok(api
        .refs(repository)
        .await?
        .refs
        .into_iter()
        .find(|listed| listed.name == name))
}

fn print_ref(out: &mut impl Write, listed: &ListedRef) -> Result<(), Failure> {
    match &listed.folder {
        Some(folder) => writeln!(out, "{} {} {folder}", listed.name, listed.changeset)?,
        None => writeln!(out, "{} {}", listed.name, listed.changeset)?,
    }
    Ok(())
}
