import { ago } from "./ago";
import type { Api } from "./api";
import { AuthorName } from "./author-name";
import {
	type By,
	type Changeset,
	changeset,
	type Ref,
	type Repo,
	recentChangesets,
} from "./data";
import { Face } from "./face";
import { Icon } from "./icons";
import { checksHref } from "./route";
import { Dot, statusOf } from "./status";
import { useLoad } from "./use-load";

/** How many of the newest changes name the people and bots shown. */
const RECENT = 50;
/** The most releases shown. */
const RELEASES = 3;
const RELEASE = "release/";

/** Who the recent changes are by, each once. */
export function people(changes: By[]): By[] {
	const seen = new Map<string, By>();
	for (const change of changes) {
		const key = change.actor?.subject ?? change.author;
		if (key !== null && !seen.has(key)) {
			seen.set(key, change);
		}
	}
	return [...seen.values()];
}

/** The column beside a repository: what it is, its releases and who works on it. */
export function RepoInfo({
	api,
	org,
	repo,
	refs,
	now,
}: {
	api: Api;
	org: string;
	repo: Repo;
	refs: Ref[];
	now: number;
}) {
	const releases = refs.filter((ref) => ref.name.startsWith(RELEASE));
	const dated = useLoad(`releases:${org}/${repo.name}`, async () => {
		const all = await Promise.all(
			releases.map(async (ref) => ({
				name: ref.name.slice(RELEASE.length),
				timestamp: (await changeset(api, org, repo.name, ref.changeset))
					.timestamp,
			})),
		);
		return all
			.sort((a, b) => (b.timestamp ?? 0) - (a.timestamp ?? 0))
			.slice(0, RELEASES);
	});
	const recent = useLoad(
		`recent:${org}/${repo.name}`,
		() => recentChangesets(api, org, repo.name, RECENT),
		(changes) => changes.some((each) => each.checks.state === "running"),
	);
	const changes = recent.kind === "ready" ? recent.value : [];
	const by = people(changes);
	return (
		<div className="info">
			<section>
				<h2>소개</h2>
				{repo.description && <p>{repo.description}</p>}
				{repo.public !== null && (
					<div className="line">
						<Icon name={repo.public ? "globe" : "lock"} size={15} />
						{repo.public ? "누구나 볼 수 있음" : "조직만 볼 수 있음"}
					</div>
				)}
			</section>
			<Checked org={org} repo={repo.name} changes={changes} now={now} />
			{dated.kind === "ready" && dated.value.length > 0 && (
				<section>
					<h2>최근 판</h2>
					{dated.value.map((release) => (
						<div className="line" key={release.name}>
							<Icon name="tag" size={15} />
							{release.name}
							{release.timestamp !== null && (
								<small>{ago(release.timestamp, now)}</small>
							)}
						</div>
					))}
				</section>
			)}
			{by.length > 0 && (
				<section>
					<h2>함께하는 사람과 봇</h2>
					<ul className="faces">
						{by.map((each) => (
							<li key={each.actor?.subject ?? each.author}>
								<Face by={each} />
								<span className="visually-hidden">
									<AuthorName by={each} />
								</span>
							</li>
						))}
					</ul>
				</section>
			)}
		</div>
	);
}

/** Where the checks of `main` stand: what the newest change whose checks ended came to, and
 * how many are running. */
export function Checked({
	org,
	repo,
	changes,
	now,
}: {
	org: string;
	repo: string;
	changes: Changeset[];
	now: number;
}) {
	const ended = changes.find(
		(each) => each.checks.state !== "running" && statusOf(each.checks),
	);
	const status = ended && statusOf(ended.checks);
	const running = changes.filter((each) => each.checks.state === "running");
	const first = running[0];
	if (!status && !first) {
		return null;
	}
	return (
		<section>
			<h2>검사</h2>
			{ended && status && (
				<a className="line" href={checksHref(org, repo, { change: ended.id })}>
					<span className="mark">
						<Dot tone={status.tone} />
					</span>
					main {status.label}
					{ended.timestamp !== null && (
						<small>{ago(ended.timestamp, now)}</small>
					)}
				</a>
			)}
			{first && (
				<a className="line" href={checksHref(org, repo, { change: first.id })}>
					<span className="mark">
						<Dot tone="go" />
					</span>
					{running.length}개 검사 중
				</a>
			)}
		</section>
	);
}
