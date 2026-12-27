import type { Api } from "./api";
import { folder, refs } from "./data";
import { FolderList } from "./folder-list";
import { Problem } from "./problem";
import { RepoTabs } from "./repo-tabs";
import { useLoad } from "./use-load";
import "./repo.css";

/** A folder below the root: its names, or that it is empty or not there. */
export function FolderScreen({
	api,
	org,
	repo,
	path,
	at,
	now,
}: {
	api: Api;
	org: string;
	repo: string;
	path: string;
	at: string | null;
	now: number;
}) {
	const loaded = useLoad(`folder:${org}/${repo}/${path}@${at}`, async () => {
		const id =
			at ??
			(await refs(api, org, repo)).find((ref) => ref.name === "main")
				?.changeset;
		if (!id) {
			return { kind: "missing" as const };
		}
		const entries = await folder(api, org, repo, id, path);
		if (entries.length > 0) {
			return { kind: "folder" as const, entries };
		}
		// The server answers no names for an empty folder and for a path that is no folder
		// alike; the folder above tells them apart.
		const slash = path.lastIndexOf("/");
		const above = await folder(
			api,
			org,
			repo,
			id,
			path.slice(0, Math.max(0, slash)),
		);
		const named = above.some(
			(entry) =>
				entry.kind === "folder" && entry.name === path.slice(slash + 1),
		);
		return { kind: named ? ("empty" as const) : ("missing" as const) };
	});
	if (loaded.kind === "failed") {
		return <Problem error={loaded.error} />;
	}
	return (
		<>
			<RepoTabs org={org} repo={repo} />
			{loaded.kind === "ready" && (
				<main className="folder-only">
					<h1>{path}</h1>
					{loaded.value.kind === "folder" ? (
						<div className="box">
							<FolderList
								org={org}
								repo={repo}
								path={path}
								at={at}
								entries={loaded.value.entries}
								now={now}
							/>
						</div>
					) : (
						<p className="box empty">
							{loaded.value.kind === "empty"
								? "빈 폴더입니다."
								: "없는 경로입니다."}
						</p>
					)}
				</main>
			)}
		</>
	);
}
