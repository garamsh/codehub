import { type ReactNode, useMemo } from "react";

import { ago } from "./ago";
import type { Api } from "./api";
import { AuthorName } from "./author-name";
import { when } from "./changes-screen";
import { Counts } from "./counts";
import { changedFiles, changeset, type FileChange } from "./data";
import { DiffLines } from "./diff-lines";
import { Face } from "./face";
import { Icon } from "./icons";
import { Problem } from "./problem";
import { RepoTabs } from "./repo-tabs";
import { changeHref } from "./route";
import { Dot, statusOf } from "./status";
import { recall, useLoad } from "./use-load";
import "./file.css";
import "./change.css";

/** What an open proposal adds to the screen of its changeset. */
export interface Proposed {
	/** The address of the screen showing the file at `path`. */
	href: (path: string) => string;
	conflicts: ReactNode;
	aside: ReactNode;
}

/** One changeset, landed or proposed: its message, who made it, and each file it changed. */
export function ChangeScreen({
	api,
	org,
	repo,
	id,
	file,
	now,
	proposal,
}: {
	api: Api;
	org: string;
	repo: string;
	id: string;
	file: string | null;
	now: number;
	/** Given where the changeset is an open proposal. */
	proposal?: Proposed;
}) {
	const tab = proposal ? "changes" : "history";
	// One read for the changeset, whichever of its files is shown.
	const loaded = useLoad(`change:${org}/${repo}@${id}`, async () => {
		const [change, files] = await Promise.all([
			changeset(api, org, repo, id),
			changedFiles(api, org, repo, id),
		]);
		return { change, files };
	});
	if (loaded.kind === "failed") {
		return <Problem error={loaded.error} />;
	}
	if (loaded.kind !== "ready") {
		return <RepoTabs api={api} org={org} repo={repo} current={tab} />;
	}
	const { change, files } = loaded.value;
	const shown =
		file === null ? files[0] : files.find((each) => each.path === file);
	const [title, ...rest] = (change.message ?? id.slice(0, 19)).split("\n");
	const description = rest.join("\n").trim();
	const status = statusOf(change.checks);
	return (
		<>
			<RepoTabs api={api} org={org} repo={repo} current={tab} />
			<main className="changeset">
				<header>
					<h1>{title}</h1>
					<div className="about">
						<Face by={change} />
						<AuthorName by={change} />
						{change.timestamp !== null && (
							<span>
								{proposal
									? when(change.timestamp, now, "올림")
									: ago(change.timestamp, now)}
							</span>
						)}
						<span>파일 {files.length}개</span>
						<Counts
							added={total(files, "added")}
							removed={total(files, "removed")}
						/>
						{status && (
							<>
								<Dot tone={status.tone} />
								<span>{status.label}</span>
							</>
						)}
						{proposal?.conflicts}
					</div>
				</header>
				<div className="parts">
					<nav className="changed" aria-label="바뀐 파일">
						<p>바뀐 파일</p>
						<ul>
							{files.map((each) => (
								<li key={each.path}>
									<a
										aria-current={
											each.path === shown?.path ? "page" : undefined
										}
										href={
											proposal
												? proposal.href(each.path)
												: changeHref(org, repo, id, each.path)
										}
										title={each.path}
									>
										<Icon name="file" size={15} />
										<span className="name">
											{each.path.slice(each.path.lastIndexOf("/") + 1)}
										</span>
										<Counts added={each.added} removed={each.removed} />
									</a>
								</li>
							))}
						</ul>
					</nav>
					{shown?.diff.type === "omitted" ? (
						<Whole
							key={shown.path}
							api={api}
							org={org}
							repo={repo}
							id={id}
							file={shown}
						/>
					) : shown ? (
						<Difference key={shown.path} file={shown} />
					) : (
						<p className="difference empty">
							{files.length > 0 ? "없는 파일입니다." : "바뀐 파일이 없습니다."}
						</p>
					)}
					{(description || proposal) && (
						<aside>
							{description && (
								<section>
									<h2>설명</h2>
									<p>{description}</p>
								</section>
							)}
							{proposal?.aside}
						</aside>
					)}
				</div>
			</main>
		</>
	);
}

/** The sum of one count over the files that have it, null where none does. */
function total(files: FileChange[], side: "added" | "removed"): number | null {
	const counts = files.flatMap((file) => file[side] ?? []);
	return counts.length > 0 ? counts.reduce((sum, count) => sum + count) : null;
}

/** Why a file's difference has no lines. */
const WITHOUT_LINES = {
	binary: "글이 아닌 파일입니다.",
	kind: "파일의 종류만 바뀌었습니다.",
	omitted: "차이가 커서 보여 주지 않습니다.",
};

/** A file whose difference the answer for every file left out past its size: asked for alone,
 * it comes whole. */
function Whole({
	api,
	org,
	repo,
	id,
	file,
}: {
	api: Api;
	org: string;
	repo: string;
	id: string;
	file: FileChange;
}) {
	const key = `diff:${org}/${repo}@${id}/${file.path}`;
	const whole = useLoad(key, async () => {
		// A changeset's difference does not change, so it is asked once.
		const read = recall<FileChange>(key);
		if (read.kind === "ready") {
			return read.value;
		}
		const [alone] = await changedFiles(api, org, repo, id, file.path);
		return alone ?? file;
	});
	if (whole.kind === "loading") {
		return <p className="difference empty" />;
	}
	return <Difference file={whole.kind === "ready" ? whole.value : file} />;
}

/** One file's path and difference. */
function Difference({ file }: { file: FileChange }) {
	const slash = file.path.lastIndexOf("/");
	const name = file.path.slice(slash + 1);
	const { diff } = file;
	const lines = useMemo(
		() =>
			diff.type === "lines" ? (
				<DiffLines name={name} unified={diff.unified} />
			) : (
				<p className="empty">{WITHOUT_LINES[diff.type]}</p>
			),
		[diff, name],
	);
	return (
		<section className="difference" aria-label={name}>
			<div className="bar">
				{slash >= 0 && (
					<span>{file.path.slice(0, slash).split("/").join(" / ")} /</span>
				)}
				<h2>{name}</h2>
			</div>
			{/* biome-ignore lint/a11y/noNoninteractiveTabindex: the keyboard scrolls the difference by focusing it. */}
			<section className="scroll" tabIndex={0} aria-label="내용" data-scroll>
				{lines}
			</section>
		</section>
	);
}
