import { useEffect, useMemo, useState } from "react";

import { ago } from "./ago";
import type { Api } from "./api";
import { AuthorName } from "./author-name";
import { blameChangesets } from "./blame-changesets";
import { type Blamed, CodeLines } from "./code-lines";
import { contentUrl, FILE_LIMIT, readText } from "./content";
import { blame, type Changeset, pathChangesets } from "./data";
import { DownloadMenu } from "./download-menu";
import { Face } from "./face";
import { highlight } from "./highlight";
import { Icon } from "./icons";
import {
	blameHref,
	changeHref,
	fileHref,
	historyHref,
	repoHref,
} from "./route";
import {
	parseSelection,
	type Selection,
	selected,
	selectionHash,
} from "./selection";
import type { Fetch } from "./session";
import { Dot, statusOf } from "./status";
import { keep, recall, useLoad } from "./use-load";
import "./file.css";

/** The file a view shows, at the changeset `id`. */
interface Shown {
	api: Api;
	org: string;
	repo: string;
	path: string;
	id: string;
	at: string | null;
}

/** A file: where it is, the change that last touched it, and its lines. */
export function FileView({
	fetch,
	blame: blamed,
	copy,
	now,
	hash,
	mark,
	...file
}: Shown & {
	fetch: Fetch;
	/** The address's `#…` as the file opened. */
	hash: string;
	/** Replaces the address's `#…`, adding no history entry. */
	mark: (hash: string) => void;
	/** Whether each line shows the change that brought it. */
	blame: boolean;
	copy: (text: string) => Promise<void>;
	now: number;
}) {
	const { api, org, repo, path, id, at } = file;
	const key = `${org}/${repo}/${path}@${id}`;
	const url = contentUrl(org, repo, path, id);
	const content = useLoad(`file:${key}`, () =>
		readText(fetch, url, FILE_LIMIT),
	);
	const [selection, setSelection] = useState(() => parseSelection(hash));
	const select = (line: number, extend: boolean) => {
		const next = selected(selection, line, extend);
		setSelection(next);
		mark(selectionHash(next));
	};
	// The other view of the file keeps the selected lines.
	const marked = selectionHash(selection);
	const last = useLoad(
		`last:${key}`,
		async () =>
			(
				await pathChangesets(
					api,
					org,
					repo,
					id,
					path,
					1,
					(read) => read.length > 0,
				)
			)[0] ?? null,
	);
	const name = path.slice(path.lastIndexOf("/") + 1);
	const shown = content.kind === "ready" ? content.value : null;
	const lines = useMemo(
		() =>
			shown?.kind === "text" ? highlight(name, linesOf(shown.text)) : null,
		[shown, name],
	);
	return (
		<div className="file">
			<Crumbs {...file} copy={copy} />
			{last.kind === "ready" && last.value && (
				<LastChange {...file} change={last.value} now={now} />
			)}
			{shown && (
				<section className="box viewer" aria-label={name}>
					<div className="bar">
						{lines && (
							<>
								<nav className="segments" aria-label="보기">
									<a
										aria-current={blamed ? undefined : "page"}
										href={fileHref(org, repo, path, at) + marked}
									>
										코드
									</a>
									<a
										aria-current={blamed ? "page" : undefined}
										href={blameHref(org, repo, path, at) + marked}
										title="Blame"
									>
										수정 이력
									</a>
								</nav>
								<span className="count">{lines.length}줄</span>
							</>
						)}
						<span className="actions">
							{shown.kind === "text" && (
								<CopyButton label="내용 복사" text={shown.text} copy={copy} />
							)}
							{(shown.kind === "text" || shown.kind === "binary") && (
								<a
									className="square"
									href={url}
									download={name}
									aria-label="내려받기"
									title="내려받기"
								>
									<Icon name="download" size={15} />
								</a>
							)}
							{shown.kind === "large" && (
								<DownloadMenu org={org} repo={repo} copy={copy} />
							)}
						</span>
					</div>
					{lines ? (
						<section
							className="scroll"
							// biome-ignore lint/a11y/noNoninteractiveTabindex: the keyboard scrolls the code by focusing it.
							tabIndex={0}
							aria-label="내용"
							data-scroll
						>
							{blamed ? (
								<BlamedLines
									{...file}
									lines={lines}
									now={now}
									selection={selection}
									onSelect={select}
								/>
							) : (
								<CodeLines
									lines={lines}
									blamed={null}
									now={now}
									selection={selection}
									onSelect={select}
								/>
							)}
						</section>
					) : (
						<p className="empty">
							{shown.kind === "large" && "파일이 커서 보여 주지 않습니다."}
							{shown.kind === "binary" && "글이 아닌 파일입니다."}
							{shown.kind === "failed" &&
								"읽지 못했습니다. 잠시 뒤 다시 열어 주세요."}
						</p>
					)}
				</section>
			)}
		</div>
	);
}

/** The lines of a text, without the empty one after its last newline. */
export function linesOf(text: string): string[] {
	const lines = text.split("\n");
	if (lines.at(-1) === "") {
		lines.pop();
	}
	return lines;
}

/** The code with who changed it: the lines at once, the changesets as they are read. */
function BlamedLines({
	lines,
	now,
	api,
	org,
	repo,
	path,
	id,
	selection,
	onSelect,
}: Shown & {
	lines: ReturnType<typeof highlight>;
	now: number;
	selection: Selection | null;
	onSelect: (line: number, extend: boolean) => void;
}) {
	const key = `blame:${org}/${repo}/${path}@${id}`;
	const [blamed, setBlamed] = useState<Blamed | null>(() => {
		const read = recall<Blamed>(key);
		return read.kind === "ready" ? read.value : null;
	});
	useEffect(() => {
		// What a changeset's lines came from does not change, so it is asked once.
		if (recall(key).kind === "ready") {
			return;
		}
		let current = true;
		const show = (value: Blamed) => current && setBlamed(value);
		blame(api, org, repo, id, path).then(
			async (found) => {
				if (found) {
					show({ org, repo, lines: found, changesets: new Map() });
					const whole = {
						org,
						repo,
						lines: found,
						changesets: await blameChangesets(api, org, repo, id, path, found),
					};
					keep(key, whole);
					show(whole);
				}
			},
			// The code stays, without who changed it.
			() => {},
		);
		return () => {
			current = false;
		};
	}, [api, org, repo, path, id, key]);
	return (
		<CodeLines
			lines={lines}
			blamed={blamed}
			now={now}
			selection={selection}
			onSelect={onSelect}
		/>
	);
}

/** The repository, each folder and the file, each leading to its screen. */
function Crumbs({
	org,
	repo,
	path,
	at,
	copy,
}: Shown & { copy: (text: string) => Promise<void> }) {
	const names = path.split("/");
	return (
		<div className="crumbs">
			<nav aria-label="경로">
				<a href={repoHref(org, repo, at)}>{repo}</a>
				{names.slice(0, -1).map((name, index) => {
					const folder = names.slice(0, index + 1).join("/");
					return (
						<span key={folder}>
							{" / "}
							<a href={fileHref(org, repo, folder, at)}>{name}</a>
						</span>
					);
				})}
				{" / "}
			</nav>
			<h1>{names.at(-1)}</h1>
			<CopyButton label="경로 복사" text={path} copy={copy} />
		</div>
	);
}

/** A button that copies `text`, showing that it has. */
function CopyButton({
	label,
	text,
	copy,
}: {
	label: string;
	text: string;
	copy: (text: string) => Promise<void>;
}) {
	const [copied, setCopied] = useState(false);
	return (
		<button
			type="button"
			className="square"
			aria-label={copied ? "복사됨" : label}
			title={label}
			onClick={() => copy(text).then(() => setCopied(true))}
		>
			<Icon name={copied ? "check" : "copy"} size={15} />
		</button>
	);
}

/** The change that last touched the file, and the way to all that did. */
function LastChange({
	change,
	now,
	org,
	repo,
	path,
	at,
}: Shown & { change: Changeset; now: number }) {
	const status = statusOf(change.checks);
	return (
		<div className="box last-change">
			<Face by={change} />
			<AuthorName by={change} />
			<a className="message" href={changeHref(org, repo, change.id)}>
				{change.message?.split("\n")[0]}
			</a>
			{status && <Dot tone={status.tone} hidden={status.label} />}
			<small>{change.timestamp != null && ago(change.timestamp, now)}</small>
			<a className="history-link" href={historyHref(org, repo, path, at)}>
				<Icon name="history" size={15} />
				파일 기록
			</a>
		</div>
	);
}
