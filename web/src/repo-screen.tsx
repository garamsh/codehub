import { ago } from "./ago";
import type { Api } from "./api";
import { AuthorName } from "./author-name";
import {
	type Changeset,
	changeset,
	folder,
	type Ref,
	type Repo,
	refs,
	repository,
} from "./data";
import { DownloadMenu, downloadCommand } from "./download-menu";
import { Face } from "./face";
import { FolderList } from "./folder-list";
import { filePlaces } from "./places";
import { Problem } from "./problem";
import { Readme } from "./readme";
import { RepoInfo } from "./repo-info";
import { RepoTabs } from "./repo-tabs";
import { changeHref } from "./route";
import { Search } from "./search";
import type { Fetch } from "./session";
import { Dot, statusOf } from "./status";
import { useLoad } from "./use-load";
import "./repo.css";

/** What the repository screen reads before it shows. */
interface Loaded {
	repo: Repo;
	refs: Ref[];
	/** The changeset shown, null where nothing has landed. */
	head: Changeset | null;
}

/** A repository's screen: its newest change, its files and its README. */
export function RepoScreen({
	api,
	fetch,
	org,
	name,
	at,
	now,
	copy,
}: {
	api: Api;
	fetch: Fetch;
	org: string;
	name: string;
	at: string | null;
	now: number;
	copy: (text: string) => Promise<void>;
}) {
	const loaded = useLoad(
		`repo:${org}/${name}@${at}`,
		async (): Promise<Loaded> => {
			const repo = await repository(api, org, name);
			const all = await refs(api, org, name);
			const id = at ?? all.find((ref) => ref.name === "main")?.changeset;
			return {
				repo,
				refs: all,
				head: id ? await changeset(api, org, name, id) : null,
			};
		},
	);
	if (loaded.kind === "failed") {
		return <Problem error={loaded.error} />;
	}
	if (loaded.kind === "loading") {
		return <RepoTabs api={api} org={org} repo={name} />;
	}
	const { repo, head } = loaded.value;
	return (
		<>
			<RepoTabs api={api} org={org} repo={name} />
			<main className="repo">
				<h1 className="visually-hidden">{name}</h1>
				<div>
					<div className="toolbar">
						{head && (
							<Search
								className="find file-find"
								placeholder="파일 찾기"
								load={() => filePlaces(api, org, name, at)}
							/>
						)}
						<DownloadMenu org={org} repo={name} copy={copy} />
					</div>
					{head ? (
						<Files
							api={api}
							fetch={fetch}
							org={org}
							repo={name}
							at={at}
							head={head}
							now={now}
						/>
					) : (
						<div className="box empty">
							<p>아직 아무것도 없습니다.</p>
							<pre>{downloadCommand(org, name)}</pre>
						</div>
					)}
				</div>
				<RepoInfo
					api={api}
					org={org}
					repo={repo}
					refs={loaded.value.refs}
					now={now}
				/>
			</main>
		</>
	);
}

/** The newest change, the root folder and the README of the changeset shown. */
function Files({
	api,
	fetch,
	org,
	repo,
	at,
	head,
	now,
}: {
	api: Api;
	fetch: Fetch;
	org: string;
	repo: string;
	at: string | null;
	head: Changeset;
	now: number;
}) {
	const entries = useLoad(`root:${org}/${repo}@${head.id}`, () =>
		folder(api, org, repo, head.id, ""),
	);
	const status = statusOf(head.checks);
	const readme =
		entries.kind === "ready"
			? entries.value.find(
					(entry) =>
						entry.kind !== "folder" && entry.name.toLowerCase() === "readme.md",
				)
			: undefined;
	return (
		<>
			<div className="box">
				<div className="last-change">
					{head.author !== null && <Face by={head} />}
					<AuthorName by={head} />
					<a className="message" href={changeHref(org, repo, head.id)}>
						{head.message?.split("\n")[0]}
					</a>
					{status && <Dot tone={status.tone} hidden={status.label} />}
					{head.timestamp !== null && <small>{ago(head.timestamp, now)}</small>}
				</div>
				{entries.kind === "ready" && (
					<FolderList
						org={org}
						repo={repo}
						path=""
						at={at}
						entries={entries.value}
						now={now}
					/>
				)}
			</div>
			{readme && (
				<Readme
					fetch={fetch}
					org={org}
					repo={repo}
					folder=""
					name={readme.name}
					at={head.id}
				/>
			)}
		</>
	);
}
