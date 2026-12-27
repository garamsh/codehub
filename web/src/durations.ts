// How long a check took the last time it passed, read from the newest changes of `main`.

import { type Api, getJson } from "./api";
import { recentChangesets, repoPath } from "./data";
import { list, optionalNumber, record, text } from "./shape";

/** The most changes looked at for a check's last pass. */
const LOOKED_AT = 10;

/** A run of a check: what it came to, and when it was taken and ended. */
export interface Run {
	name: string;
	state: string;
	started: number | null;
	ended: number | null;
}

/** The seconds each of `names` took when it last passed, for those found passing. */
export async function lastDurations(
	api: Api,
	org: string,
	repo: string,
	names: string[],
): Promise<Map<string, number>> {
	const found = new Map<string, number>();
	if (names.length === 0) {
		return found;
	}
	const changes = await recentChangesets(api, org, repo, LOOKED_AT);
	for (const change of changes) {
		if (names.every((name) => found.has(name))) {
			break;
		}
		if (change.checks.state === "none") {
			continue;
		}
		const runs = await getJson(
			api,
			`${repoPath(org, repo)}/changesets/${encodeURIComponent(change.id)}/checks`,
			(body) => list(record(body, "checks").checks, "checks", parseRun),
		);
		addPassed(found, runs);
	}
	return found;
}

/** Adds the time of each passed run of a check that `found` does not yet have. */
export function addPassed(found: Map<string, number>, runs: Run[]): void {
	for (const run of runs) {
		if (
			run.state === "passed" &&
			run.started !== null &&
			run.ended !== null &&
			!found.has(run.name)
		) {
			found.set(run.name, run.ended - run.started);
		}
	}
}

function parseRun(body: unknown): Run {
	const value = record(body, "check");
	return {
		name: text(value.name, "name"),
		state: text(value.state, "state"),
		started: optionalNumber(value.started_at, "started_at"),
		ended: optionalNumber(value.ended_at, "ended_at"),
	};
}

/** About how long `seconds` is: seconds below a minute, minutes from there. */
export function about(seconds: number): string {
	return seconds < 60
		? `약 ${Math.max(1, Math.round(seconds))}초`
		: `약 ${Math.round(seconds / 60)}분`;
}
