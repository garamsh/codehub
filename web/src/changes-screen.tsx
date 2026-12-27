import { useContext, useState } from "react";

import { ago } from "./ago";
import type { Api } from "./api";
import { authorName, ViewerContext } from "./author";
import { AuthorName } from "./author-name";
import { Counts } from "./counts";
import { type Changeset, changedFiles, historyPage } from "./data";
import { Face } from "./face";
import { Icon } from "./icons";
import { Problem } from "./problem";
import { type Proposal, proposals } from "./proposals";
import { RepoTabs } from "./repo-tabs";
import { changeHref, changesHref, proposalHref } from "./route";
import { Dot, statusOf } from "./status";
import { useLoad } from "./use-load";
import "./history.css";
import "./changes.css";

/** How many landed changes show below the open ones. */
const RECENT = 4;

/** When something was done, as words before "올림" or "합침". */
export function when(timestamp: number, now: number, done: string): string {
	const past = ago(timestamp, now);
	return past.endsWith("전") ? `${past}에 ${done}` : `${past} ${done}`;
}

/** The proposals that the search, the chosen author and the order of `query` leave. */
export function chosen(all: Proposal[], query: URLSearchParams): Proposal[] {
	const sought = query.get("q")?.trim().toLowerCase() ?? "";
	const by = query.get("by");
	const oldest = query.get("sort") === "old";
	return all
		.filter(
			(proposal) =>
				(!sought || title(proposal).toLowerCase().includes(sought)) &&
				(!by || writer(proposal) === by),
		)
		.sort((a, b) => {
			const newest = (b.timestamp ?? 0) - (a.timestamp ?? 0);
			return oldest ? -newest : newest;
		});
}

function title(proposal: Proposal): string {
	return proposal.message?.split("\n")[0] || proposal.name;
}

/** What tells one author from another. */
function writer(proposal: Proposal): string | null {
	return proposal.actor?.subject ?? proposal.author;
}

/** A repository's changes: those put forward and open, or those landed. */
export function ChangesScreen({
	api,
	org,
	repo,
	merged,
	cursor,
	query,
	replace,
	now,
}: {
	api: Api;
	org: string;
	repo: string;
	/** Whether the landed changes are shown in place of the open ones. */
	merged: boolean;
	cursor: string | null;
	/** The address's query as the screen is drawn. */
	query: string;
	/** Replaces the address's query, adding no history entry. */
	replace: (query: string) => void;
	now: number;
}) {
	const open = useLoad(`proposals:${org}/${repo}`, () =>
		proposals(api, org, repo),
	);
	const landed = useLoad(
		`landed:${org}/${repo}+${merged}+${cursor}`,
		async () => {
			const page = await historyPage(api, org, repo, "", null, cursor);
			return merged
				? page
				: { changesets: page.changesets.slice(0, RECENT), next: null };
		},
	);
	const [filters, setFilters] = useState(() => new URLSearchParams(query));
	const viewer = useContext(ViewerContext);
	const set = (name: string, value: string) => {
		const next = new URLSearchParams(filters);
		if (value) {
			next.set(name, value);
		} else {
			next.delete(name);
		}
		setFilters(next);
		replace(next.size > 0 ? `?${next}` : "");
	};
	const failed = [open, landed].find((read) => read.kind === "failed");
	if (failed?.kind === "failed") {
		return <Problem error={failed.error} />;
	}
	const all = open.kind === "ready" ? open.value : [];
	const authors = new Map<string, string>();
	for (const proposal of all) {
		const key = writer(proposal);
		const name = authorName(proposal, viewer);
		if (key && name) {
			authors.set(key, name.short);
		}
	}
	const shown = chosen(all, filters);
	return (
		<>
			<RepoTabs api={api} org={org} repo={repo} current="changes" />
			<main className="changes-screen">
				<h1 className="visually-hidden">변경</h1>
				{!merged && (
					<label className="find-change">
						<Icon name="search" size={15} />
						<input
							type="search"
							aria-label="변경 찾기"
							placeholder="변경 찾기"
							value={filters.get("q") ?? ""}
							onChange={(event) => set("q", event.target.value)}
						/>
					</label>
				)}
				<div className="box">
					<div className="list-head">
						<nav aria-label="변경 상태">
							<a
								aria-current={merged ? undefined : "page"}
								href={changesHref(org, repo)}
							>
								열림{open.kind === "ready" && ` ${all.length}`}
							</a>
							<a
								aria-current={merged ? "page" : undefined}
								href={changesHref(org, repo, true)}
							>
								합침
							</a>
						</nav>
						{!merged && (
							<div className="order">
								<select
									aria-label="올린 이"
									value={filters.get("by") ?? ""}
									onChange={(event) => set("by", event.target.value)}
								>
									<option value="">올린 이</option>
									{[...authors].map(([key, name]) => (
										<option key={key} value={key}>
											{name}
										</option>
									))}
								</select>
								<select
									aria-label="순서"
									value={filters.get("sort") ?? ""}
									onChange={(event) => set("sort", event.target.value)}
								>
									<option value="">최신순</option>
									<option value="old">오래된순</option>
								</select>
							</div>
						)}
					</div>
					{merged ? (
						landed.kind === "ready" && (
							<Landed
								api={api}
								org={org}
								repo={repo}
								changesets={landed.value.changesets}
								now={now}
							/>
						)
					) : shown.length > 0 ? (
						<ul className="changes">
							{shown.map((proposal) => (
								<OpenRow
									key={proposal.name}
									org={org}
									repo={repo}
									proposal={proposal}
									now={now}
								/>
							))}
						</ul>
					) : (
						open.kind === "ready" && (
							<p className="empty">
								{all.length > 0
									? "찾는 변경이 없습니다."
									: "열린 변경이 없습니다."}
							</p>
						)
					)}
				</div>
				{merged
					? landed.kind === "ready" &&
						landed.value.next && (
							<a
								className="button more"
								href={changesHref(org, repo, true, landed.value.next)}
							>
								다음
							</a>
						)
					: landed.kind === "ready" &&
						landed.value.changesets.length > 0 && (
							<>
								<h2>최근에 합친 변경</h2>
								<div className="box">
									<Landed
										api={api}
										org={org}
										repo={repo}
										changesets={landed.value.changesets}
										now={now}
									/>
								</div>
							</>
						)}
			</main>
		</>
	);
}

/** One open proposal. */
function OpenRow({
	org,
	repo,
	proposal,
	now,
}: {
	org: string;
	repo: string;
	proposal: Proposal;
	now: number;
}) {
	return (
		<li>
			<Face by={proposal} />
			<span className="about">
				<a href={proposalHref(org, repo, proposal.name)}>{title(proposal)}</a>
				<span className="by">
					<AuthorName by={proposal} />
					{proposal.timestamp !== null && (
						<span>{when(proposal.timestamp, now, "올림")}</span>
					)}
					<span>파일 {proposal.files}개</span>
				</span>
			</span>
			<Conflicts conflicts={proposal.conflicts} />
			<Counts added={proposal.added} removed={proposal.removed} />
		</li>
	);
}

/** Whether a proposal conflicts with `main`: nothing where no conflict was found, which does
 * not say that it can be landed. */
export function Conflicts({ conflicts }: { conflicts: string[] | null }) {
	if (conflicts === null) {
		return <span className="conflicts unknown">겹침 확인 안 함</span>;
	}
	if (conflicts.length === 0) {
		return null;
	}
	return (
		<span className="conflicts" title={conflicts.join("\n")}>
			main과 겹침
		</span>
	);
}

/** Landed changes as rows. */
function Landed({
	api,
	org,
	repo,
	changesets,
	now,
}: {
	api: Api;
	org: string;
	repo: string;
	changesets: Changeset[];
	now: number;
}) {
	if (changesets.length === 0) {
		return <p className="empty">합친 변경이 없습니다.</p>;
	}
	return (
		<ul className="changes">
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
									<span>{when(change.timestamp, now, "합침")}</span>
								)}
							</span>
						</span>
						{status && (
							<>
								<Dot tone={status.tone} />
								<span className="status">{status.label}</span>
							</>
						)}
						<LandedCounts api={api} org={org} repo={repo} id={change.id} />
					</li>
				);
			})}
		</ul>
	);
}

/** The lines a landed change added and removed, read from its difference. */
function LandedCounts({
	api,
	org,
	repo,
	id,
}: {
	api: Api;
	org: string;
	repo: string;
	id: string;
}) {
	const counts = useLoad(`counts:${org}/${repo}@${id}`, async () => {
		const files = await changedFiles(api, org, repo, id);
		const sum = (side: "added" | "removed") =>
			files.reduce((total, file) => total + (file[side] ?? 0), 0);
		return { added: sum("added"), removed: sum("removed") };
	});
	return counts.kind === "ready" ? (
		<Counts added={counts.value.added} removed={counts.value.removed} />
	) : (
		<span className="counts" />
	);
}
