// The changesets blame names, read for their messages and for who made them.

import type { Api } from "./api";
import {
	type BlameLine,
	type Changeset,
	changeset,
	pathChangesets,
} from "./data";

/** How many changesets are read at once, one by one, where the path's history lacks them. */
const AT_ONCE = 6;

/** The changesets of `lines`: those of the path's history, a page at a time, and each of the
 * rest by itself. One that cannot be read is left out. */
export async function blameChangesets(
	api: Api,
	org: string,
	repo: string,
	id: string,
	path: string,
	lines: BlameLine[],
): Promise<Map<string, Changeset>> {
	const wanted = new Set(lines.map((line) => line.changeset));
	const found = new Map<string, Changeset>();
	const keep = (read: Changeset[]) => {
		for (const change of read) {
			if (wanted.delete(change.id)) {
				found.set(change.id, change);
			}
		}
	};
	if (wanted.size > 1) {
		keep(
			await pathChangesets(api, org, repo, id, path, 100, (read) => {
				const ids = new Set(read.map((change) => change.id));
				return [...wanted].every((each) => ids.has(each));
			}),
		);
	}
	const rest = [...wanted];
	const readNext = async () => {
		for (let next = rest.pop(); next; next = rest.pop()) {
			try {
				keep([await changeset(api, org, repo, next)]);
			} catch {
				// The line keeps the author blame tells.
			}
		}
	};
	await Promise.all(Array.from({ length: AT_ONCE }, readNext));
	return found;
}
