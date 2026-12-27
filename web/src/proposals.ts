// What the screens read of proposals, the changes put forward and not yet landed.

import { type Api, getJson } from "./api";
import { type By, parseBy, repoPath } from "./data";
import { list, optionalNumber, optionalText, record, text } from "./shape";

/** A proposal, and what it changes of the files the caller reads. */
export interface Proposal extends By {
	/** The name after `proposal/`. */
	name: string;
	changeset: string;
	timestamp: number | null;
	message: string | null;
	files: number;
	/** Null where the server does not count the lines. */
	added: number | null;
	removed: number | null;
	/** The files landing it now would conflict on, null where the server does not look. An
	 * empty list does not say it can be landed. */
	conflicts: string[] | null;
}

/** A check landing a proposal now would plan; `outcome` is null where the caller may not read
 * all the check reads. */
export interface PlannedCheck {
	name: string;
	outcome: "run" | "cached" | null;
}

/** Every proposal of a repository, in the server's order. */
export async function proposals(
	api: Api,
	org: string,
	repo: string,
): Promise<Proposal[]> {
	const all: Proposal[] = [];
	let cursor: string | null = null;
	do {
		const query: string = cursor ? `?cursor=${encodeURIComponent(cursor)}` : "";
		const page: { items: Proposal[]; next: string | null } = await getJson(
			api,
			`${repoPath(org, repo)}/proposals${query}`,
			(body) => {
				const answer = record(body, "proposals");
				return {
					items: list(answer.proposals, "proposals", parseProposal),
					next: optionalText(answer.next, "next"),
				};
			},
		);
		all.push(...page.items);
		cursor = page.next;
	} while (cursor);
	return all;
}

/** The checks landing the proposal `name` would plan. */
export function proposalPlan(
	api: Api,
	org: string,
	repo: string,
	name: string,
): Promise<PlannedCheck[]> {
	return getJson(
		api,
		`${repoPath(org, repo)}/proposals/${encodeURIComponent(name)}/checks/plan`,
		(body) => list(record(body, "plan").checks, "checks", parsePlanned),
	);
}

/** `body` as a proposal. */
export function parseProposal(body: unknown): Proposal {
	const value = record(body, "proposal");
	const files = optionalNumber(value.files, "files");
	if (files === null) {
		throw new Error("files is no number");
	}
	return {
		name: text(value.name, "name"),
		changeset: text(value.changeset, "changeset"),
		...parseBy(value),
		timestamp: optionalNumber(value.timestamp, "timestamp"),
		message: optionalText(value.message, "message"),
		files,
		added: optionalNumber(value.added, "added"),
		removed: optionalNumber(value.removed, "removed"),
		conflicts:
			value.conflicts === null
				? null
				: list(value.conflicts, "conflicts", (path) => text(path, "path")),
	};
}

/** `body` as a planned check. */
export function parsePlanned(body: unknown): PlannedCheck {
	const value = record(body, "planned check");
	const outcome = value.outcome;
	if (outcome !== "run" && outcome !== "cached" && outcome !== null) {
		throw new Error("outcome is none of the three");
	}
	return { name: text(value.name, "name"), outcome };
}
