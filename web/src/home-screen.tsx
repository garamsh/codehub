import { useCallback, useState } from "react";

import { ago } from "./ago";
import type { Api } from "./api";
import { AuthorName } from "./author-name";
import { changeset, type ListedRepo, repositories } from "./data";
import { Face } from "./face";
import { type Around, HomeAside, useAround, useSeen } from "./home-aside";
import { Icon } from "./icons";
import { NewRepository } from "./new-repository";
import { Problem } from "./problem";
import { repoHref } from "./route";
import { Dot, statusOf } from "./status";
import { useLoad } from "./use-load";
import "./home.css";

/** An organisation's repositories, each with its newest change. */
export function HomeScreen({
	api,
	org,
	now,
	go,
}: {
	api: Api;
	org: string;
	now: number;
	/** Opens the screen of a repository just created. */
	go: (url: string) => void;
}) {
	const repos = useLoad(`repos:${org}`, () => repositories(api, org));
	const [adding, setAdding] = useState(false);
	const [around, setAround] = useState<ReadonlyMap<string, Partial<Around>>>(
		new Map(),
	);
	const report = useCallback((repo: string, part: Partial<Around>) => {
		setAround((all) => new Map(all).set(repo, { ...all.get(repo), ...part }));
	}, []);
	if (repos.kind === "failed") {
		return <Problem error={repos.error} />;
	}
	return (
		<main className="home">
			<div>
				<div className="heading">
					<h1>저장소</h1>
					<button
						type="button"
						className="button primary"
						onClick={() => setAdding(true)}
					>
						새 저장소
					</button>
				</div>
				{adding && (
					<NewRepository
						api={api}
						org={org}
						onCreated={(name) => go(repoHref(org, name))}
						onClose={() => setAdding(false)}
					/>
				)}
				{repos.kind === "ready" &&
					(repos.value.length === 0 ? (
						<p className="box empty">아직 저장소가 없습니다.</p>
					) : (
						<ul className="box repos">
							{repos.value.map((repo) => (
								<RepoRow
									key={repo.name}
									api={api}
									org={org}
									repo={repo}
									now={now}
									report={report}
								/>
							))}
						</ul>
					))}
			</div>
			<HomeAside org={org} around={around} now={now} />
		</main>
	);
}

/** One repository of the list; its newest change is read after the list shows. */
function RepoRow({
	api,
	org,
	repo,
	now,
	report,
}: {
	api: Api;
	org: string;
	repo: ListedRepo;
	now: number;
	/** Takes what the repository adds to the column beside the list. */
	report: (repo: string, part: Partial<Around>) => void;
}) {
	const latest = useLoad(
		`latest:${org}/${repo.name}/${repo.main}`,
		async () => (repo.main ? changeset(api, org, repo.name, repo.main) : null),
		(change) => change?.checks.state === "running",
	);
	const [row, seen] = useSeen<HTMLLIElement>();
	useAround(api, org, repo.name, seen, report);
	const change = latest.kind === "ready" ? latest.value : null;
	const status = change && statusOf(change.checks);
	return (
		<li className="repo-row" ref={row}>
			<Icon name="repo" size={20} />
			<span className="title">
				<a href={repoHref(org, repo.name)}>{repo.name}</a>
				<span className="muted">{repo.description}</span>
			</span>
			{change && (
				<>
					{change.author !== null && (
						<>
							<Face by={change} />
							<span className="visually-hidden">
								<AuthorName by={change} />
							</span>
						</>
					)}
					<span className="change">
						<span className="message">{change.message?.split("\n")[0]}</span>
						{change.timestamp !== null && (
							<span className="muted">{ago(change.timestamp, now)}</span>
						)}
					</span>
					<span className="status-dot">
						{status && <Dot tone={status.tone} />}
					</span>
					<span className="status-label muted">{status?.label}</span>
				</>
			)}
		</li>
	);
}
