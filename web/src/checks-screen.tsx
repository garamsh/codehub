import { ago } from "./ago";
import type { Api } from "./api";
import {
	type Check,
	type Checks,
	changeChecks,
	checkWords,
	failed,
	unfinished,
} from "./checks";
import { type Changeset, changeset, historyPage } from "./data";
import { Face } from "./face";
import { Icon } from "./icons";
import { Problem, problemText } from "./problem";
import { RepoTabs } from "./repo-tabs";
import { changeHref, checksHref } from "./route";
import { Dot, statusOf } from "./status";
import { useLoad } from "./use-load";
import "./checks.css";

/** The checks of a repository's landed changes: the changes in the order they landed, and
 * the checks of one of them with what one of its checks wrote. */
export function ChecksScreen({
	api,
	org,
	repo,
	change,
	check,
	cursor,
	copy,
}: {
	api: Api;
	org: string;
	repo: string;
	change: string | null;
	check: string | null;
	cursor: string | null;
	copy: (text: string) => Promise<void>;
}) {
	const page = useLoad(
		`checks:${org}/${repo}+${cursor}`,
		() => historyPage(api, org, repo, "", null, cursor),
		(value) => value.changesets.some((each) => each.checks.state === "running"),
	);
	if (page.kind === "failed") {
		return <Problem error={page.error} />;
	}
	const tabs = <RepoTabs api={api} org={org} repo={repo} current="checks" />;
	if (page.kind !== "ready") {
		return tabs;
	}
	const { changesets, next } = page.value;
	const shown = change ?? changesets[0]?.id;
	const now = Math.floor(Date.now() / 1000);
	return (
		<>
			{tabs}
			<main className="checks">
				<nav className="landed" aria-labelledby="landed">
					<h2 id="landed">합친 순서</h2>
					<ul>
						{changesets.map((each) => (
							<li key={each.id}>
								<a
									className="entry"
									aria-current={each.id === shown ? "true" : undefined}
									href={checksHref(org, repo, { change: each.id, cursor })}
								>
									<ListDot checks={each.checks} />
									<span className="about">
										<span className="message">{titleOf(each)}</span>
										<small>{listWords(each, now)}</small>
									</span>
									<Face by={each} />
								</a>
							</li>
						))}
					</ul>
					{next && (
						<a
							className="button"
							href={checksHref(org, repo, { cursor: next })}
						>
							다음
						</a>
					)}
				</nav>
				{shown ? (
					<Run
						key={shown}
						api={api}
						org={org}
						repo={repo}
						id={shown}
						check={check}
						cursor={cursor}
						now={now}
						copy={copy}
					/>
				) : (
					<div className="run">
						<h1 className="visually-hidden">검사</h1>
						<p className="box empty">아직 변경이 없습니다.</p>
					</div>
				)}
			</main>
		</>
	);
}

function titleOf(change: Changeset): string {
	return change.message?.split("\n")[0] || change.id.slice(0, 19);
}

function ListDot({ checks }: { checks: Changeset["checks"] }) {
	const status = statusOf(checks);
	return status ? <Dot tone={status.tone} /> : <span className="dot" />;
}

/** What a row of the list says of a change's checks. */
export function listWords(change: Changeset, now: number): string {
	const { state, reverted } = change.checks;
	const since = change.timestamp;
	if (reverted) {
		return state === "failed" ? "실패, 되돌림" : "되돌림";
	}
	switch (state) {
		case "running": {
			const minutes = since === null ? 0 : Math.floor((now - since) / 60);
			return minutes > 0 ? `검사 중, ${minutes}분째` : "검사 중";
		}
		case "passed":
			return since === null ? "통과" : `통과, ${ago(since, now)}`;
		case "failed":
			return "실패";
		case "none":
			return "검사 없음";
	}
}

/** The checks of one changeset. */
function Run({
	api,
	org,
	repo,
	id,
	check,
	cursor,
	now,
	copy,
}: {
	api: Api;
	org: string;
	repo: string;
	id: string;
	check: string | null;
	cursor: string | null;
	now: number;
	copy: (text: string) => Promise<void>;
}) {
	const loaded = useLoad(
		`run:${org}/${repo}@${id}`,
		async () => {
			const [change, checks] = await Promise.all([
				changeset(api, org, repo, id),
				changeChecks(api, org, repo, id),
			]);
			return { change, checks };
		},
		({ change, checks }) =>
			change.checks.state === "running" || checks.checks.some(unfinished),
	);
	if (loaded.kind === "failed") {
		return (
			<div className="run">
				<p className="box empty">{problemText(loaded.error)}</p>
			</div>
		);
	}
	if (loaded.kind !== "ready") {
		return <div className="run" />;
	}
	const { change, checks } = loaded.value;
	return (
		<RunView
			change={change}
			checks={checks}
			check={check}
			now={now}
			changeAddress={changeHref(org, repo, id)}
			checkAddress={(name) =>
				checksHref(org, repo, { change: id, check: name, cursor })
			}
			copy={copy}
		/>
	);
}

/** What is read of one changeset, drawn: what became of it, its checks, and what the check
 * shown wrote: the one asked for, or the first that did not pass. */
export function RunView({
	change,
	checks,
	check,
	now,
	changeAddress,
	checkAddress,
	copy,
}: {
	change: Changeset;
	checks: Checks;
	check: string | null;
	now: number;
	changeAddress: string;
	checkAddress: (name: string) => string;
	copy: (text: string) => Promise<void>;
}) {
	const open =
		checks.checks.find((each) => each.name === check) ??
		checks.checks.find((each) => failed(each) && each.output);
	return (
		<div className="run">
			<header>
				<h1>{titleOf(change)}</h1>
				<a className="button" href={changeAddress}>
					변경 보기
				</a>
			</header>
			<Reverted change={change} checks={checks.checks} />
			{!checks.planned ? (
				<p className="box empty">아직 계획 전</p>
			) : checks.checks.length === 0 ? (
				<p className="box empty">
					{change.checks.state === "none"
						? "돌린 검사가 없습니다."
						: "볼 수 있는 검사가 없습니다."}
				</p>
			) : (
				<ul className="box ran">
					{checks.checks.map((each) => (
						<li key={each.name}>
							<Result
								check={each}
								now={now}
								href={checkAddress(each.name)}
								open={each === open}
							/>
						</li>
					))}
				</ul>
			)}
			{open && (
				<section className="box output" aria-labelledby="output">
					<div className="bar">
						<h2 id="output">{open.name}</h2>
						<span>끝부분</span>
						{open.output && (
							<button
								type="button"
								aria-label="복사"
								onClick={() => void copy(open.output)}
							>
								<Icon name="copy" size={16} />
							</button>
						)}
					</div>
					{open.output ? (
						// biome-ignore lint/a11y/noNoninteractiveTabindex: it scrolls, so a keyboard must reach it.
						<pre tabIndex={0}>{open.output}</pre>
					) : (
						<p className="empty">보여 줄 글이 없습니다.</p>
					)}
				</section>
			)}
		</div>
	);
}

/** One check's row, a link to what it wrote. */
function Result({
	check,
	now,
	href,
	open,
}: {
	check: Check;
	now: number;
	href: string;
	open: boolean;
}) {
	const words = checkWords(check, now);
	const tone = failed(check)
		? "bad"
		: check.state === "passed" || check.state === "cached"
			? "ok"
			: check.state === "running"
				? "go"
				: "";
	return (
		<a className="result" href={href} aria-current={open ? "true" : undefined}>
			<span className={`dot ${tone}`} />
			<span className="name">{check.name}</span>
			{words.said && <span className="visually-hidden">{words.said}</span>}
			<small>{words.shown}</small>
			<Icon name="chevronRight" size={14} />
		</a>
	);
}

/** What was done about a change whose check did not pass. */
function Reverted({ change, checks }: { change: Changeset; checks: Check[] }) {
	const reverts = checks.flatMap((each) => (each.revert ? [each.revert] : []));
	// One revert lands for a changeset, whatever became of the other attempts.
	const landed =
		change.checks.reverted || reverts.some((each) => each.outcome === "landed");
	const revert = reverts[0];
	if (!landed && !revert) {
		return null;
	}
	const count = checks.filter(failed).length;
	return (
		<div className="note">
			<Icon name="back" size={18} />
			{landed ? (
				<p>
					{count > 0 &&
						`검사 ${count === 1 ? "하나가" : `${count}개가`} 실패해서 `}
					이 변경을 {count > 0 ? "자동으로 " : ""}되돌렸습니다. 다른 변경은
					그대로입니다.
				</p>
			) : revert?.outcome === "conflicted" ? (
				<div>
					<p>
						되돌리려 했지만 뒤의 변경과 겹쳐 되돌리지 못했습니다. 이 변경은
						그대로 있습니다.
					</p>
					<ul>
						{revert.paths.map((path) => (
							<li key={path}>{path}</li>
						))}
					</ul>
				</div>
			) : (
				<div>
					<p>되돌리지 못했습니다. 이 변경은 그대로 있습니다.</p>
					{revert?.outcome === "failed" && <p>{revert.reason}</p>}
				</div>
			)}
		</div>
	);
}
