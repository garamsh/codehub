import { ago } from "./ago";
import type { Api } from "./api";
import { authorName } from "./author";
import { AuthorName } from "./author-name";
import {
	type By,
	changeset,
	type Ref,
	type Repo,
	recentChangesets,
} from "./data";
import { Face } from "./face";
import { Icon } from "./icons";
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
		const name = authorName(change);
		const key = change.actor?.subject ?? name?.full;
		if (key !== undefined && !seen.has(key)) {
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
	const dated = useLoad(`${org}/${repo.name}/releases`, async () => {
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
	const recent = useLoad(`${org}/${repo.name}/recent`, async () =>
		people(await recentChangesets(api, org, repo.name, RECENT)),
	);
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
			{recent.kind === "ready" && recent.value.length > 0 && (
				<section>
					<h2>함께하는 사람과 봇</h2>
					<ul className="faces">
						{recent.value.map((by) => (
							<li key={by.actor?.subject ?? by.author}>
								<Face by={by} />
								<span className="visually-hidden">
									<AuthorName by={by} />
								</span>
							</li>
						))}
					</ul>
				</section>
			)}
		</div>
	);
}
