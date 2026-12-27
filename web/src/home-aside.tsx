// The column beside the repository list (#595): the open changes and the newest checks of the
// repositories the screen has shown.

import { useEffect, useRef, useState } from "react";

import { ago } from "./ago";
import type { Api } from "./api";
import { type Changeset, recentChangesets, refs } from "./data";
import { Face } from "./face";
import { type Proposal, proposals } from "./proposals";
import { checksHref, proposalHref } from "./route";
import { Dot, statusOf } from "./status";
import { useLoad } from "./use-load";

/** The newest changes of a repository looked through for checks. */
const LOOKED_AT = 5;
/** The most rows of each of the two lists. */
const SHOWN = 3;

/** What one repository adds to the column. */
export interface Around {
	open: Proposal[];
	recent: Changeset[];
}

/** Whether the element `ref` names has been in view. */
export function useSeen<T extends Element>() {
	const ref = useRef<T>(null);
	const [seen, setSeen] = useState(false);
	useEffect(() => {
		const element = ref.current;
		if (!element || seen) {
			return;
		}
		const watch = new IntersectionObserver((entries) => {
			if (entries.some((entry) => entry.isIntersecting)) {
				setSeen(true);
			}
		});
		watch.observe(element);
		return () => watch.disconnect();
	}, [seen]);
	return [ref, seen] as const;
}

/** Reads what `repo` adds to the column once `seen`, and hands it to `report`. What a
 * repository fails to answer is left out: its row says nothing of it either. */
export function useAround(
	api: Api,
	org: string,
	repo: string,
	seen: boolean,
	report: (repo: string, part: Partial<Around>) => void,
): void {
	// The list of proposals costs the server far more than the refs, so it is read only
	// where a ref says there is one.
	const open = useLoad(`around-open:${org}/${repo}:${seen}`, async () => {
		if (!seen) {
			return null;
		}
		const all = await refs(api, org, repo);
		return all.some((ref) => ref.name.startsWith("proposal/"))
			? proposals(api, org, repo)
			: [];
	});
	const recent = useLoad(
		`around-recent:${org}/${repo}:${seen}`,
		async () => (seen ? recentChangesets(api, org, repo, LOOKED_AT) : null),
		(changes) =>
			changes?.some((each) => each.checks.state === "running") ?? false,
	);
	const openValue = open.kind === "ready" ? open.value : null;
	const recentValue = recent.kind === "ready" ? recent.value : null;
	useEffect(() => {
		if (openValue) {
			report(repo, { open: openValue });
		}
	}, [repo, openValue, report]);
	useEffect(() => {
		if (recentValue) {
			report(repo, { recent: recentValue });
		}
	}, [repo, recentValue, report]);
}

/** The newest `SHOWN` of what `pick` takes from every repository. */
function newest<T extends { timestamp: number | null }>(
	around: ReadonlyMap<string, Partial<Around>>,
	pick: (part: Partial<Around>) => T[],
): [string, T][] {
	return [...around]
		.flatMap(([repo, part]) =>
			pick(part).map((each): [string, T] => [repo, each]),
		)
		.sort(([, a], [, b]) => (b.timestamp ?? 0) - (a.timestamp ?? 0))
		.slice(0, SHOWN);
}

/** What the column says of a change's checks. */
export function checkedWords(change: Changeset, now: number): string {
	const { state, reverted } = change.checks;
	if (reverted) {
		return state === "failed" ? "실패해서 되돌림" : "되돌림";
	}
	if (state === "running" && change.timestamp !== null) {
		const minutes = Math.floor((now - change.timestamp) / 60);
		return minutes > 0 ? `${minutes}분째 검사 중` : "검사 중";
	}
	return statusOf(change.checks)?.label ?? "";
}

export function HomeAside({
	org,
	around,
	now,
}: {
	org: string;
	around: ReadonlyMap<string, Partial<Around>>;
	now: number;
}) {
	const open = newest(around, (part) => part.open ?? []);
	const checked = newest(around, (part) =>
		(part.recent ?? []).filter((each) => statusOf(each.checks)),
	);
	return (
		<div className="home-aside">
			{open.length > 0 && (
				<section aria-labelledby="home-open">
					<h2 id="home-open">확인할 변경</h2>
					<ul>
						{open.map(([repo, proposal]) => (
							<li key={`${repo}/${proposal.name}`}>
								<Face by={proposal} />
								<span className="about">
									<a href={proposalHref(org, repo, proposal.name)}>
										{proposal.message?.split("\n")[0] || proposal.name}
									</a>
									<small>
										{repo}
										{proposal.timestamp !== null &&
											`, ${ago(proposal.timestamp, now)}`}
									</small>
								</span>
							</li>
						))}
					</ul>
				</section>
			)}
			{checked.length > 0 && (
				<section aria-labelledby="home-checked">
					<h2 id="home-checked">최근 검사</h2>
					<ul>
						{checked.map(([repo, change]) => (
							<li key={`${repo}/${change.id}`}>
								<span className="mark">
									<Dot tone={statusOf(change.checks)?.tone ?? "ok"} />
								</span>
								<span className="about">
									<a href={checksHref(org, repo, { change: change.id })}>
										{change.message?.split("\n")[0] || change.id.slice(0, 19)}
									</a>
									<small>
										{repo}, {checkedWords(change, now)}
									</small>
								</span>
							</li>
						))}
					</ul>
				</section>
			)}
		</div>
	);
}
