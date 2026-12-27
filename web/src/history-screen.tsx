import { ago } from "./ago";
import type { Api } from "./api";
import { AuthorName } from "./author-name";
import { type Changeset, historyPage } from "./data";
import { Face } from "./face";
import { Problem } from "./problem";
import { RepoTabs } from "./repo-tabs";
import { changeHref, historyHref } from "./route";
import { Dot, statusOf } from "./status";
import { useLoad } from "./use-load";
import "./history.css";

/** The most pages read in a row for one that lists something: a path's page may be empty and
 * still name a next one. */
const EMPTY_PAGES = 5;

interface Page {
	changesets: Changeset[];
	next: string | null;
}

async function read(
	api: Api,
	org: string,
	repo: string,
	path: string,
	at: string | null,
	cursor: string | null,
): Promise<Page> {
	let page = await historyPage(api, org, repo, path, at, cursor);
	for (let pages = 1; pages < EMPTY_PAGES; pages += 1) {
		if (page.changesets.length > 0 || !page.next) {
			break;
		}
		page = await historyPage(api, org, repo, path, at, page.next);
	}
	return page;
}

/** The changes of a repository, or of one folder or file of it, newest first, a page at a
 * time. */
export function HistoryScreen({
	api,
	org,
	repo,
	path,
	at,
	cursor,
	now,
}: {
	api: Api;
	org: string;
	repo: string;
	path: string;
	at: string | null;
	cursor: string | null;
	now: number;
}) {
	const page = useLoad(`history:${org}/${repo}/${path}@${at}+${cursor}`, () =>
		read(api, org, repo, path, at, cursor),
	);
	if (page.kind === "failed") {
		return <Problem error={page.error} />;
	}
	return (
		<>
			<RepoTabs api={api} org={org} repo={repo} current="history" />
			<main className="history">
				<h1 className={path ? undefined : "visually-hidden"}>
					{path || "기록"}
				</h1>
				{page.kind === "ready" && (
					<>
						{page.value.changesets.length > 0 ? (
							<ChangeList
								org={org}
								repo={repo}
								changesets={page.value.changesets}
								now={now}
							/>
						) : (
							!page.value.next && (
								<p className="box empty">아직 변경이 없습니다.</p>
							)
						)}
						{page.value.next && (
							<a
								className="button more"
								href={historyHref(org, repo, path, at, page.value.next)}
							>
								다음
							</a>
						)}
					</>
				)}
			</main>
		</>
	);
}

/** Changes as rows: who made each, its message, when, and what its checks came to. */
export function ChangeList({
	org,
	repo,
	changesets,
	now,
}: {
	org: string;
	repo: string;
	changesets: Changeset[];
	now: number;
}) {
	return (
		<ul className="box changes">
			{changesets.map((change) => {
				const status = statusOf(change.checks);
				return (
					<li key={change.id}>
						<Face by={change} />
						<span className="about">
							<a href={changeHref(org, repo, change.id)}>
								{change.message?.split("\n")[0] || change.id.slice(0, 19)}
							</a>
							<span className="by">
								<AuthorName by={change} />
								{change.timestamp !== null && (
									<span>{ago(change.timestamp, now)}</span>
								)}
							</span>
						</span>
						{status && (
							<>
								<Dot tone={status.tone} />
								<span className="status">{status.label}</span>
							</>
						)}
					</li>
				);
			})}
		</ul>
	);
}
