import type { Api } from "./api";
import { folder, refs } from "./data";
import { FileTree } from "./file-tree";
import { FileView } from "./file-view";
import { FolderList } from "./folder-list";
import { Problem } from "./problem";
import { RepoTabs } from "./repo-tabs";
import type { Fetch } from "./session";
import { useLoad } from "./use-load";
import "./repo.css";

/** A path below the root: a file, a folder's names, or that there is nothing there. */
export function FilesScreen({
	api,
	fetch,
	org,
	repo,
	path,
	at,
	blame,
	now,
	copy,
	hash,
	mark,
}: {
	api: Api;
	fetch: Fetch;
	org: string;
	repo: string;
	path: string;
	at: string | null;
	blame: boolean;
	now: number;
	copy: (text: string) => Promise<void>;
	hash: string;
	mark: (hash: string) => void;
}) {
	const loaded = useLoad(`files:${org}/${repo}/${path}@${at}`, async () => {
		const id =
			at ??
			(await refs(api, org, repo)).find((ref) => ref.name === "main")
				?.changeset;
		if (!id) {
			return { kind: "missing" as const };
		}
		// The folder above says what the path is: the server answers no names for an empty
		// folder and for a path that is no folder alike.
		const slash = path.lastIndexOf("/");
		const above = await folder(
			api,
			org,
			repo,
			id,
			path.slice(0, Math.max(0, slash)),
		);
		const entry = above.find((each) => each.name === path.slice(slash + 1));
		if (!entry) {
			return { kind: "missing" as const };
		}
		if (entry.kind !== "folder") {
			return { kind: "file" as const, id };
		}
		const entries = await folder(api, org, repo, id, path);
		return entries.length > 0
			? { kind: "folder" as const, entries }
			: { kind: "empty" as const };
	});
	if (loaded.kind === "failed") {
		return <Problem error={loaded.error} />;
	}
	const found = loaded.kind === "ready" ? loaded.value : null;
	return (
		<>
			<RepoTabs api={api} org={org} repo={repo} />
			{found?.kind === "file" && (
				<main className="file-screen">
					<FileTree
						api={api}
						org={org}
						repo={repo}
						id={found.id}
						at={at}
						current={path}
					/>
					<FileView
						key={`${path}@${found.id}`}
						api={api}
						fetch={fetch}
						org={org}
						repo={repo}
						path={path}
						id={found.id}
						at={at}
						blame={blame}
						copy={copy}
						now={now}
						hash={hash}
						mark={mark}
					/>
				</main>
			)}
			{found && found.kind !== "file" && (
				<main className="folder-only">
					<h1>{path}</h1>
					{found.kind === "folder" ? (
						<div className="box">
							<FolderList
								org={org}
								repo={repo}
								path={path}
								at={at}
								entries={found.entries}
								now={now}
							/>
						</div>
					) : (
						<p className="box empty">
							{found.kind === "empty" ? "빈 폴더입니다." : "없는 경로입니다."}
						</p>
					)}
				</main>
			)}
		</>
	);
}
