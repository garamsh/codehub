//! The verbs on a workspace and its view (ADR 0048): `open`, and the verbs that snapshot the view
//! first.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

use layout_rule::entry::HeldBack;
use reqwest::Client;
use serde::Serialize;

use super::{Context, Session, address, print_json};
use crate::api::Api;
use crate::cache::Cache;
use crate::cli::Open;
use crate::content::{Remote, Store, identify_file, receive_file, receive_link};
use crate::failure::Failure;
use crate::state::RepositoryRef;
use crate::view::{Entry, Phase, Rules, View, file_path, link_bytes, on_disk, target_path};
use crate::wire::{
    ChangedPath, DiffContent, Kind, ListedFile, Plan, Snapshot, SnapshotChange, Workspace,
};

/// What laying a path out came to.
#[derive(Debug)]
pub(super) enum Laid {
    /// The view holds this there now.
    Written(Entry),
    /// The layout rules held it back (ADR 0112): nothing was written, and the view holds there
    /// what it held before.
    HeldBack(HeldBack),
}

/// Tells the user that `path` was not laid out, and why. An entry held back is not a deletion: no
/// snapshot sends it as removed.
pub(super) fn tell_held_back(path: &str, why: &HeldBack) {
    eprintln!("ch: {path} was not laid out: {why}");
}

/// Writes the content of `remote` at `path` of `view`, keeps its chunk list and says what the view
/// then holds there, unless the layout rules hold it back (ADR 0112). A write that fails leaves
/// the view's file as it was.
pub(super) async fn lay_out(
    http: &Client,
    cache: &Cache,
    view: &View,
    path: &str,
    kind: Kind,
    remote: Remote<'_>,
) -> Result<Laid, Failure> {
    if let Some(why) = view.held_back(path, kind)? {
        return Ok(Laid::HeldBack(why));
    }
    let target = target_path(&view.root, path)?;
    let identity = if kind == Kind::Symlink {
        match receive_link(http, cache, remote, &view.staging(), &target, path).await? {
            Ok(identity) => identity,
            Err(why) => return Ok(Laid::HeldBack(why)),
        }
    } else {
        receive_file(
            http,
            cache,
            remote,
            &view.staging(),
            &target,
            kind == Kind::Executable,
        )
        .await?
    };
    Ok(Laid::Written(Entry {
        kind,
        chunked: identity.chunked(),
        content: identity.content,
    }))
}

/// Opens the workspace and writes its view into `arguments.directory`.
pub(super) async fn open(context: &Context, arguments: &Open) -> Result<(), Failure> {
    let root = std::path::absolute(&arguments.directory)?;
    if let Some(outer) = View::find(&root)? {
        return Err(Failure::Usage(format!(
            "{} is inside the view at {}; open a view outside it",
            root.display(),
            outer.root.display()
        )));
    }
    match std::fs::read_dir(&root) {
        Ok(mut entries) => {
            if entries.next().is_some() {
                return Err(Failure::Usage(format!(
                    "{} is not empty; open a view in an empty or absent directory",
                    root.display()
                )));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(Failure::Other(format!("{}: {error}", root.display()))),
    }
    let session = Session::open(context).await?;
    let repository = session.repository()?;
    let api = session.api(context);
    let prefix = arguments.prefix.trim_matches('/').to_owned();
    let workspace = api.open_workspace(repository, &arguments.draft).await?;
    let listed = match &workspace.base {
        Some(base) => api.files(repository, base, &prefix).await?.files,
        None => Vec::new(),
    };
    let mut view = View {
        root,
        repository: repository.clone(),
        draft: arguments.draft.clone(),
        instance: workspace.instance,
        base: workspace.base.clone(),
        prefix,
        phase: Phase::Open,
        base_files: BTreeMap::new(),
        recorded: BTreeMap::new(),
        filesystem: on_disk(),
    };
    let changed: BTreeMap<&str, &ChangedPath> = workspace
        .changes
        .iter()
        .filter(|change| view.covers(Path::new(&change.path)))
        .map(|change| (change.path.as_str(), change))
        .collect();
    std::fs::create_dir_all(&view.root)?;
    for file in listed {
        let changed = changed.contains_key(file.path.as_str());
        lay_out_base(&context.http, &context.cache, &mut view, file, changed).await?;
    }
    for change in changed.into_values() {
        let Some(grant) = &change.download else {
            continue;
        };
        let remote = Remote {
            download: grant,
            content: change.content.as_deref(),
            chunked: change.chunked,
            chunks: &change.chunks,
        };
        let laid = lay_out(
            &context.http,
            &context.cache,
            &view,
            &change.path,
            change.kind,
            remote,
        )
        .await?;
        match laid {
            Laid::Written(entry) => {
                view.recorded.insert(change.path.clone(), entry);
            }
            Laid::HeldBack(why) => tell_held_back(&change.path, &why),
        }
    }
    view.save()
}

/// Lays the base's `file` out in `view`, unless the workspace has `changed` it, records it where
/// it is written, and keeps it among the base's files.
async fn lay_out_base(
    http: &Client,
    cache: &Cache,
    view: &mut View,
    file: ListedFile,
    changed: bool,
) -> Result<(), Failure> {
    let entry = Entry {
        kind: file.kind,
        chunked: file.chunked,
        content: file.content,
    };
    if !changed {
        let remote = Remote {
            download: &file.download,
            content: Some(&entry.content),
            chunked: file.chunked,
            chunks: &file.chunks,
        };
        match lay_out(http, cache, view, &file.path, entry.kind, remote).await? {
            Laid::Written(_) => {
                view.recorded.insert(file.path.clone(), entry.clone());
            }
            Laid::HeldBack(why) => tell_held_back(&file.path, &why),
        }
    }
    view.base_files.insert(file.path, entry);
    Ok(())
}

/// The version of the view's workspace, where it is still the instance the view was opened on.
async fn ensure_current(api: &Api<'_>, view: &View) -> Result<u64, Failure> {
    let held = api
        .find_workspace(&view.repository, &view.draft)
        .await?
        .map(|workspace| (workspace.instance, workspace.version));
    view.version_of(held)
}

/// Records what the view holds that its last snapshot did not.
pub(super) async fn snapshot(
    context: &Context,
    api: &Api<'_>,
    view: &mut View,
) -> Result<(), Failure> {
    ensure_current(api, view).await?;
    let rules = Rules::read(&view.root)?;
    let current = view.scan(&rules)?;
    let plan = view.plan(current);
    if plan.changes.is_empty() {
        return Ok(());
    }
    let mut store = Store::new(context, api, &view.repository, &view.draft);
    for change in &plan.changes {
        let SnapshotChange::File {
            path,
            kind,
            content,
            ..
        } = change
        else {
            continue;
        };
        let target = file_path(&view.root, path)?;
        if *kind == Kind::Symlink {
            // A link's content is its target, never what the target holds.
            let bytes = link_bytes(&target)?;
            if &address(&bytes) != content {
                return Err(Failure::Other(format!(
                    "{path} changed while it was being snapshotted; run the command again"
                )));
            }
            store.add_bytes(path, &bytes)?;
            continue;
        }
        let identity = identify_file(&target)?;
        if &identity.content != content {
            return Err(Failure::Other(format!(
                "{path} changed while it was being snapshotted; run the command again"
            )));
        }
        store.add_file(path, &target, &identity)?;
    }
    store.send().await?;
    let snapshot = Snapshot {
        changes: plan.changes,
        preconditions: Vec::new(),
    };
    api.snapshot(&view.repository, &view.draft, &snapshot)
        .await?;
    view.recorded = plan.recorded;
    view.save()
}

/// The session, and the open view of the working directory, snapshotted.
async fn begin(context: &Context) -> Result<(Session, View), Failure> {
    let mut view = View::find_open(&std::env::current_dir()?)?;
    let session = Session::open(context).await?;
    snapshot(context, &session.api(context), &mut view).await?;
    Ok((session, view))
}

/// The plan of the open view's draft, after the view's edits are sent.
pub(super) async fn plan(context: &Context, view: View) -> Result<Plan, Failure> {
    let mut view = view.ensure_open()?;
    let session = Session::open(context).await?;
    let api = session.api(context);
    snapshot(context, &api, &mut view).await?;
    api.plan(&view.repository, &view.draft).await
}

/// `status --json`: the workspace as the server answers it, without the download grants.
#[derive(Serialize)]
struct StatusOutput<'a> {
    base: Option<&'a str>,
    description: &'a str,
    changes: Vec<ChangeOutput<'a>>,
}

#[derive(Serialize)]
struct ChangeOutput<'a> {
    path: &'a str,
    status: crate::wire::Status,
    kind: Kind,
}

pub(super) async fn status(
    context: &Context,
    json: bool,
    out: &mut impl Write,
) -> Result<(), Failure> {
    let (session, view) = begin(context).await?;
    let workspace = session
        .api(context)
        .workspace(&view.repository, &view.draft)
        .await?;
    if json {
        return print_json(
            out,
            &StatusOutput {
                base: workspace.base.as_deref(),
                description: &workspace.description,
                changes: workspace
                    .changes
                    .iter()
                    .map(|change| ChangeOutput {
                        path: &change.path,
                        status: change.status,
                        kind: change.kind,
                    })
                    .collect(),
            },
        );
    }
    for change in &workspace.changes {
        writeln!(out, "{} {}", change.status.text(), change.path)?;
    }
    Ok(())
}

pub(super) async fn diff(
    context: &Context,
    path: Option<&str>,
    json: bool,
    out: &mut impl Write,
) -> Result<(), Failure> {
    let (session, view) = begin(context).await?;
    let diff = session
        .api(context)
        .diff(&view.repository, &view.draft, path)
        .await?;
    if json {
        return print_json(out, &diff);
    }
    for changed in &diff.diffs {
        writeln!(out, "{} {}", changed.status.text(), changed.path)?;
        if let Some(change) = &changed.kind_change {
            writeln!(
                out,
                "kind {} -> {}",
                change.before.text(),
                change.after.text()
            )?;
        }
        match &changed.diff {
            DiffContent::Lines { unified } => {
                write!(out, "{unified}")?;
                if !unified.is_empty() && !unified.ends_with('\n') {
                    writeln!(out)?;
                }
            }
            DiffContent::Binary => writeln!(out, "binary files differ")?,
            DiffContent::Kind => {}
        }
    }
    Ok(())
}

pub(super) async fn describe(context: &Context, message: &str) -> Result<(), Failure> {
    let (session, view) = begin(context).await?;
    session
        .api(context)
        .describe(&view.repository, &view.draft, message)
        .await
}

/// Returns `path` to the base's content on the server and in the view.
pub(super) async fn restore(context: &Context, path: &str) -> Result<(), Failure> {
    let (session, mut view) = begin(context).await?;
    if !view.covers(Path::new(path)) {
        return Err(Failure::Usage(format!(
            "{path} is outside the view's prefix {:?}",
            view.prefix
        )));
    }
    // A path no view can hold is refused before the server is asked.
    file_path(&view.root, path)?;
    let api = session.api(context);
    let held = view.base_files.get(path).cloned();
    let listed = match (&held, &view.base) {
        (Some(_), Some(base)) => {
            let files = api.files(&view.repository, base, path).await?.files;
            let file = files
                .into_iter()
                .find(|file| file.path == path)
                .ok_or_else(|| Failure::Other(format!("the base no longer lists {path}")))?;
            Some(file)
        }
        (Some(_), None) | (None, _) => None,
    };
    api.restore(&view.repository, &view.draft, path).await?;
    put_back(
        &context.http,
        &context.cache,
        &mut view,
        path,
        held.zip(listed),
    )
    .await
}

/// Puts `path` of `view` back as the server now holds it, the base's entry and file `base`: lays
/// the base's file out, or removes the view's where the base lacks it. Nothing is recorded at
/// `path` until the base's file is written there, so a write that fails leaves what the disk holds
/// for the next snapshot to send as it stands. A place the layout rules hold back (ADR 0112) is
/// left as it is and recorded as nothing: what the disk holds there is another file under a
/// folded name, a file under a link, or a file no snapshot looks at. Where the base's link is held
/// back for its target, the view's file there is the user's edit, which is removed.
async fn put_back(
    http: &Client,
    cache: &Cache,
    view: &mut View,
    path: &str,
    base: Option<(Entry, ListedFile)>,
) -> Result<(), Failure> {
    let target = file_path(&view.root, path)?;
    let kind = base.as_ref().map_or(Kind::Regular, |(entry, _)| entry.kind);
    let held_back = view.held_back(path, kind)?;
    view.recorded.remove(path);
    view.save()?;
    if let Some(why) = held_back {
        tell_held_back(path, &why);
        return Ok(());
    }
    let Some((entry, file)) = base else {
        return view.remove_file(&target);
    };
    let remote = Remote {
        download: &file.download,
        content: Some(&entry.content),
        chunked: file.chunked,
        chunks: &file.chunks,
    };
    match lay_out(http, cache, view, path, entry.kind, remote).await? {
        Laid::Written(written) => {
            view.recorded.insert(path.to_owned(), written);
            view.save()
        }
        Laid::HeldBack(why) => {
            view.remove_file(&target)?;
            tell_held_back(path, &why);
            Ok(())
        }
    }
}

/// Lands the workspace of `view`, with `message` or else its description, and closes the view.
pub(super) async fn land(
    context: &Context,
    view: View,
    message: Option<&str>,
    json: bool,
    out: &mut impl Write,
) -> Result<(), Failure> {
    let mut view = view.ensure_open()?;
    let session = Session::open(context).await?;
    let api = session.api(context);
    snapshot(context, &api, &mut view).await?;
    let landed = api
        .land(&view.repository, &view.draft, message.unwrap_or_default())
        .await?;
    view.phase = Phase::Closed;
    view.save()?;
    tell_left_open(&api, &view.repository, &view.draft, Some(view.instance)).await;
    if json {
        print_json(out, &landed)
    } else {
        writeln!(out, "{}", landed.changeset)?;
        Ok(())
    }
}

/// Tells of the workspace `draft` where it is open after its landing, as the opening `instance`
/// where that is known: what was recorded into it while it landed is not on `main`. The landing
/// stands whether or not this can be asked.
pub(super) async fn tell_left_open(
    api: &Api<'_>,
    repository: &RepositoryRef,
    draft: &str,
    instance: Option<u64>,
) {
    if let Ok(Some(workspace)) = api.find_workspace(repository, draft).await
        && holds_more(&workspace, instance)
    {
        eprintln!(
            "ch: the workspace {draft} is still open with changes recorded after what landed; land it again to land them"
        );
    }
}

/// Whether `workspace`, open after the landing of the opening `instance`, or of one not known,
/// holds what did not land with it.
fn holds_more(workspace: &Workspace, instance: Option<u64>) -> bool {
    !workspace.changes.is_empty() && instance.is_none_or(|instance| instance == workspace.instance)
}

/// Closes the workspace of `view` without landing it, and the view with it. What the view holds
/// is not sent first.
pub(super) async fn discard(context: &Context, view: View) -> Result<(), Failure> {
    let mut view = view.ensure_open()?;
    let session = Session::open(context).await?;
    let api = session.api(context);
    let version = ensure_current(&api, &view).await?;
    api.discard(&view.repository, &view.draft, version).await?;
    view.phase = Phase::Closed;
    view.save()
}

#[cfg(test)]
mod tests {
    use object_cache::Address;

    use std::ffi::OsStr;
    use std::path::PathBuf;

    use layout_rule::disk::{self, Names};

    use super::*;
    use crate::command::address;
    use crate::view::Filesystem;
    use crate::wire::{TransferGrant, TransferMethod};

    #[test]
    fn a_workspace_open_after_its_landing_holds_more_where_it_is_the_same_opening() {
        let workspace = |instance, changes: usize| Workspace {
            instance,
            version: 1,
            base: None,
            description: String::new(),
            recorded_at: 0,
            expires_at: None,
            changes: (0..changes)
                .map(|_| ChangedPath {
                    path: "a".to_owned(),
                    status: crate::wire::Status::Added,
                    kind: Kind::Regular,
                    chunked: false,
                    content: None,
                    download: None,
                    chunks: Vec::new(),
                })
                .collect(),
            actor: None,
        };
        assert!(holds_more(&workspace(3, 1), Some(3)));
        assert!(holds_more(&workspace(3, 1), None));
        assert!(!holds_more(&workspace(4, 1), Some(3)));
        assert!(!holds_more(&workspace(3, 0), Some(3)));
    }

    #[tokio::test]
    async fn lays_a_cached_file_out_without_a_download_and_edits_leave_the_object() {
        let work = std::env::temp_dir().join(format!("ch-lay-out-test-{}", std::process::id()));
        let cache =
            Cache::from_environment(None, Some(work.join("cache").into_os_string()), None).unwrap();
        // Nothing answers here, so a download fails.
        let grant = TransferGrant {
            method: TransferMethod::Get,
            url: "http://127.0.0.1:1/object".to_owned(),
            headers: Vec::new(),
            expires_at: 0,
        };
        let http = Client::new();
        let content = address(b"held");
        let root = work.join("view");
        let view = View {
            root: root.clone(),
            repository: "o/r".parse().unwrap(),
            draft: "default".to_owned(),
            instance: 0,
            base: None,
            prefix: String::new(),
            phase: Phase::Open,
            base_files: BTreeMap::new(),
            recorded: BTreeMap::new(),
            filesystem: on_disk(),
        };
        let remote = Remote {
            download: &grant,
            content: Some(&content),
            chunked: false,
            chunks: &[],
        };
        let out = || lay_out(&http, &cache, &view, "a.txt", Kind::Regular, remote);
        // The control: without the object the file can only be downloaded.
        assert!(out().await.is_err());

        cache.keep(Address::of(b"held"), b"held");
        out().await.unwrap();
        std::fs::write(root.join("a.txt"), "edited").unwrap();
        std::fs::remove_file(root.join("a.txt")).unwrap();
        out().await.unwrap();
        assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), b"held");
        std::fs::remove_dir_all(&work).unwrap();
    }

    /// A view at `work/view` over a cache at `work/cache`, and a grant nothing answers, so that
    /// only what the cache holds can be laid out.
    fn cached_view(work: &Path) -> (Cache, View, TransferGrant) {
        let cache =
            Cache::from_environment(None, Some(work.join("cache").into_os_string()), None).unwrap();
        let view = View {
            root: work.join("view"),
            repository: "o/r".parse().unwrap(),
            draft: "default".to_owned(),
            instance: 0,
            base: None,
            prefix: String::new(),
            phase: Phase::Open,
            base_files: BTreeMap::new(),
            recorded: BTreeMap::new(),
            filesystem: on_disk(),
        };
        let grant = TransferGrant {
            method: TransferMethod::Get,
            url: "http://127.0.0.1:1/object".to_owned(),
            headers: Vec::new(),
            expires_at: 0,
        };
        (cache, view, grant)
    }

    /// Lays out at `path` of `view` a link to `target`, which the cache holds.
    async fn lay_link(
        cache: &Cache,
        view: &View,
        grant: &TransferGrant,
        path: &str,
        target: &[u8],
    ) -> Result<Laid, Failure> {
        cache.keep(Address::of(target), target);
        let content = address(target);
        let remote = Remote {
            download: grant,
            content: Some(&content),
            chunked: false,
            chunks: &[],
        };
        lay_out(&Client::new(), cache, view, path, Kind::Symlink, remote).await
    }

    #[tokio::test]
    async fn lays_out_a_link_that_keeps_inside_the_view_and_holds_back_one_that_climbs_out() {
        let work = std::env::temp_dir().join(format!("ch-link-test-{}", std::process::id()));
        let (cache, view, grant) = cached_view(&work);

        let out = lay_link(&cache, &view, &grant, "lib/out", b"../../etc").await;
        assert!(
            matches!(out, Ok(Laid::HeldBack(HeldBack::Link(_)))),
            "{out:?}"
        );
        assert!(std::fs::symlink_metadata(view.root.join("lib/out")).is_err());
        let root = lay_link(&cache, &view, &grant, "lib/root", b"/etc").await;
        assert!(
            matches!(root, Ok(Laid::HeldBack(HeldBack::Link(_)))),
            "{root:?}"
        );
        assert!(std::fs::symlink_metadata(view.root.join("lib/root")).is_err());

        // The control: a target one level up from `lib/` is laid out as a link to it.
        let Laid::Written(entry) = lay_link(&cache, &view, &grant, "lib/up", b"../b")
            .await
            .unwrap()
        else {
            panic!("lib/up was held back");
        };
        assert_eq!(entry.kind, Kind::Symlink);
        assert_eq!(entry.content, address(b"../b"));
        assert_eq!(
            std::fs::read_link(view.root.join("lib/up")).unwrap(),
            Path::new("../b")
        );
        std::fs::remove_dir_all(&work).unwrap();
    }

    #[tokio::test]
    async fn holds_back_a_file_under_a_link_in_place_of_a_directory() {
        let work = std::env::temp_dir().join(format!("ch-through-test-{}", std::process::id()));
        let (cache, view, grant) = cached_view(&work);
        let http = Client::new();
        let outside = work.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::create_dir_all(&view.root).unwrap();
        std::os::unix::fs::symlink(&outside, view.root.join("out")).unwrap();
        cache.keep(Address::of(b"held"), b"held");
        let content = address(b"held");
        let remote = Remote {
            download: &grant,
            content: Some(&content),
            chunked: false,
            chunks: &[],
        };

        let through = lay_out(&http, &cache, &view, "out/a.txt", Kind::Regular, remote).await;
        assert!(
            matches!(through, Ok(Laid::HeldBack(HeldBack::ThroughALink))),
            "{through:?}"
        );
        assert!(std::fs::symlink_metadata(outside.join("a.txt")).is_err());
        // The control: the same file under a real directory is written.
        lay_out(&http, &cache, &view, "in/a.txt", Kind::Regular, remote)
            .await
            .unwrap();
        assert_eq!(std::fs::read(view.root.join("in/a.txt")).unwrap(), b"held");
        std::fs::remove_dir_all(&work).unwrap();
    }

    /// A filesystem that folds case, as macOS's and a casefold directory do, over the one the test
    /// runs on: a path resolves where each part stands, or else a name in its folder equal to it
    /// but for case; a folder lists its names as they stand; and a file is removed under the name
    /// the filesystem takes the path for. Writes are the real filesystem's, so a test asserts that
    /// nothing was written under a folded name.
    #[derive(Debug)]
    struct Folding;

    impl Folding {
        fn resolve(path: &Path) -> Option<PathBuf> {
            let mut at = PathBuf::new();
            for part in path.components() {
                let exact = at.join(part);
                if std::fs::symlink_metadata(&exact).is_ok() {
                    at = exact;
                    continue;
                }
                let wanted = part.as_os_str().to_string_lossy().to_lowercase();
                let found = std::fs::read_dir(&at)
                    .ok()?
                    .filter_map(Result::ok)
                    .find(|entry| entry.file_name().to_string_lossy().to_lowercase() == wanted)?;
                at.push(found.file_name());
            }
            Some(at)
        }
    }

    impl Names for Folding {
        fn resolves(&self, path: &Path) -> std::io::Result<bool> {
            Ok(Self::resolve(path).is_some())
        }

        fn lists(&self, folder: &Path, name: &OsStr) -> std::io::Result<bool> {
            match Self::resolve(folder) {
                Some(folder) => disk::Disk.lists(&folder, name),
                None => Ok(false),
            }
        }
    }

    impl Filesystem for Folding {
        fn remove_file(&self, path: &Path) -> std::io::Result<()> {
            match Self::resolve(path) {
                Some(at) => std::fs::remove_file(at),
                None => Err(std::io::ErrorKind::NotFound.into()),
            }
        }
    }

    /// The file `path` of the base, of `kind`, holding `bytes`, which the cache holds; nothing
    /// answers its grant.
    fn listed(cache: &Cache, path: &str, kind: Kind, bytes: &[u8]) -> ListedFile {
        cache.keep(Address::of(bytes), bytes);
        ListedFile {
            path: path.to_owned(),
            kind,
            chunked: false,
            content: address(bytes),
            download: TransferGrant {
                method: TransferMethod::Get,
                url: "http://127.0.0.1:1/object".to_owned(),
                headers: Vec::new(),
                expires_at: 0,
            },
            chunks: Vec::new(),
        }
    }

    /// The entry of the view the base's `file` is.
    fn entry_of(file: &ListedFile) -> Entry {
        Entry {
            kind: file.kind,
            chunked: file.chunked,
            content: file.content.clone(),
        }
    }

    /// The names in `directory`, the view's state aside.
    fn names(directory: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name != ".ch")
            .collect();
        names.sort();
        names
    }

    /// What a snapshot of `view` would send now.
    fn changes(view: &View) -> Vec<SnapshotChange> {
        view.plan(view.scan(&Rules::read(&view.root).unwrap()).unwrap())
            .changes
    }

    #[tokio::test]
    async fn on_a_folding_filesystem_a_file_under_a_folder_held_back_is_held_back_too() {
        let work = std::env::temp_dir().join(format!("ch-fold-open-test-{}", std::process::id()));
        let (cache, mut view, _) = cached_view(&work);
        view.filesystem = &Folding;
        let http = Client::new();
        for (path, bytes) in [("SRC/a", b"a"), ("src/b", b"b"), ("src/c", b"c")] {
            let file = listed(&cache, path, Kind::Regular, bytes);
            lay_out_base(&http, &cache, &mut view, file, false)
                .await
                .unwrap();
        }
        // The control: the first folder's file is laid out.
        assert_eq!(std::fs::read(view.root.join("SRC/a")).unwrap(), b"a");
        // `src/b` is held back for `SRC/`, and so is `src/c`, which the filesystem would write
        // into `SRC/` under a name the view would then send as a new file.
        assert_eq!(names(&view.root), ["SRC"]);
        assert_eq!(names(&view.root.join("SRC")), ["a"]);
        assert_eq!(view.recorded.keys().collect::<Vec<_>>(), ["SRC/a"]);
        assert_eq!(changes(&view), []);
        std::fs::remove_dir_all(&work).unwrap();
    }

    #[tokio::test]
    async fn on_a_folding_filesystem_restoring_a_name_held_back_writes_over_no_other_file() {
        let work =
            std::env::temp_dir().join(format!("ch-fold-restore-test-{}", std::process::id()));
        let (cache, mut view, _) = cached_view(&work);
        view.filesystem = &Folding;
        let http = Client::new();
        let readme = || listed(&cache, "readme", Kind::Regular, b"two");
        for file in [listed(&cache, "README", Kind::Regular, b"one"), readme()] {
            lay_out_base(&http, &cache, &mut view, file, false)
                .await
                .unwrap();
        }
        assert_eq!(names(&view.root), ["README"]);

        put_back(
            &http,
            &cache,
            &mut view,
            "readme",
            Some((entry_of(&readme()), readme())),
        )
        .await
        .unwrap();
        assert_eq!(names(&view.root), ["README"]);
        assert_eq!(std::fs::read(view.root.join("README")).unwrap(), b"one");
        assert_eq!(view.recorded.keys().collect::<Vec<_>>(), ["README"]);
        assert_eq!(changes(&view), []);
        std::fs::remove_dir_all(&work).unwrap();
    }

    #[tokio::test]
    async fn on_a_folding_filesystem_restoring_a_name_held_back_removes_no_other_file() {
        let work = std::env::temp_dir().join(format!("ch-fold-remove-test-{}", std::process::id()));
        let (cache, mut view, _) = cached_view(&work);
        view.filesystem = &Folding;
        let http = Client::new();
        let file = listed(&cache, "README", Kind::Regular, b"one");
        lay_out_base(&http, &cache, &mut view, file, false)
            .await
            .unwrap();
        // The control: the folding filesystem removes `README` under the name `readme`.
        assert!(Folding.resolves(&view.root.join("readme")).unwrap());

        // `readme`, which the workspace added and the base lacks, was held back.
        put_back(&http, &cache, &mut view, "readme", None)
            .await
            .unwrap();
        assert_eq!(std::fs::read(view.root.join("README")).unwrap(), b"one");
        assert_eq!(changes(&view), []);
        std::fs::remove_dir_all(&work).unwrap();
    }

    #[tokio::test]
    async fn restoring_a_removed_file_whose_download_fails_sends_no_deletion_of_it() {
        let work =
            std::env::temp_dir().join(format!("ch-failed-restore-test-{}", std::process::id()));
        let (cache, mut view, _) = cached_view(&work);
        let http = Client::new();
        let readme = || listed(&cache, "README", Kind::Regular, b"one");
        lay_out_base(&http, &cache, &mut view, readme(), false)
            .await
            .unwrap();
        std::fs::remove_file(view.root.join("README")).unwrap();
        // The server now holds `README` at content the cache lacks, which nothing answers for.
        let restored = ListedFile {
            content: address(b"two"),
            ..readme()
        };

        let put = put_back(
            &http,
            &cache,
            &mut view,
            "README",
            Some((entry_of(&restored), restored)),
        )
        .await;
        assert!(put.is_err(), "{put:?}");
        assert!(std::fs::symlink_metadata(view.root.join("README")).is_err());
        assert_eq!(changes(&view), []);
        std::fs::remove_dir_all(&work).unwrap();
    }

    #[tokio::test]
    async fn restoring_a_link_held_back_for_its_target_removes_the_file_made_in_its_place() {
        let work =
            std::env::temp_dir().join(format!("ch-link-restore-test-{}", std::process::id()));
        let (cache, mut view, _) = cached_view(&work);
        let http = Client::new();
        let link = || listed(&cache, "out", Kind::Symlink, b"/etc");
        lay_out_base(&http, &cache, &mut view, link(), false)
            .await
            .unwrap();
        // The user's file where the link is held back is an edit, which a snapshot sends.
        std::fs::write(view.root.join("out"), "mine").unwrap();
        assert_eq!(changes(&view).len(), 1);

        put_back(
            &http,
            &cache,
            &mut view,
            "out",
            Some((entry_of(&link()), link())),
        )
        .await
        .unwrap();
        assert!(std::fs::symlink_metadata(view.root.join("out")).is_err());
        assert!(view.recorded.is_empty());
        assert_eq!(changes(&view), []);
        std::fs::remove_dir_all(&work).unwrap();
    }

    #[tokio::test]
    async fn restoring_a_place_held_back_for_its_name_leaves_the_users_file() {
        let work = std::env::temp_dir().join(format!("ch-git-restore-test-{}", std::process::id()));
        let (cache, mut view, _) = cached_view(&work);
        let http = Client::new();
        let config = || listed(&cache, ".git/config", Kind::Regular, b"hooks");
        lay_out_base(&http, &cache, &mut view, config(), false)
            .await
            .unwrap();
        assert!(!view.root.join(".git").exists());
        // The user's own `.git`, which no snapshot sends.
        std::fs::create_dir_all(view.root.join(".git")).unwrap();
        std::fs::write(view.root.join(".git/config"), "mine").unwrap();
        std::fs::write(view.root.join(".git/HEAD"), "ref").unwrap();
        assert_eq!(changes(&view), []);

        put_back(
            &http,
            &cache,
            &mut view,
            ".git/config",
            Some((entry_of(&config()), config())),
        )
        .await
        .unwrap();
        put_back(&http, &cache, &mut view, ".git/HEAD", None)
            .await
            .unwrap();
        assert_eq!(
            std::fs::read(view.root.join(".git/config")).unwrap(),
            b"mine"
        );
        assert_eq!(std::fs::read(view.root.join(".git/HEAD")).unwrap(), b"ref");
        assert_eq!(changes(&view), []);
        std::fs::remove_dir_all(&work).unwrap();
    }
}
