// What the screens read from the server, each checked for its shape.

import { type Api, getJson } from "./api";
import { list, optionalNumber, optionalText, record, text } from "./shape";

/** A repository as an organisation's list names it. */
export interface ListedRepo {
	name: string;
	description: string;
	public: boolean | null;
	/** The newest changeset of `main`, null where nothing has landed. */
	main: string | null;
}

/** A repository's own settings. */
export interface Repo {
	name: string;
	description: string;
	public: boolean | null;
}

/** A name of a repository's changeset: `main`, `release/<name>` and the others. */
export interface Ref {
	name: string;
	changeset: string;
}

/** Who made a change, as far as the server tells: the author text and the bot it names. */
export interface By {
	author: string | null;
	actor: { subject: string } | null;
}

/** A change, its fields null where the caller reads none of the paths it changes. */
export interface Changeset extends By {
	id: string;
	timestamp: number | null;
	message: string | null;
	checks: { state: CheckState; reverted: boolean };
}

/** What a changeset's checks came to. */
export type CheckState = "passed" | "failed" | "running" | "none";

/** One name in a folder. */
export interface Entry {
	name: string;
	kind: "folder" | "regular" | "executable" | "symlink";
	last: (By & { timestamp: number | null; message: string | null }) | null;
}

/** The path of an organisation's repository under `/web/api/`. */
export function repoPath(org: string, repo: string): string {
	return `orgs/${encodeURIComponent(org)}/repos/${encodeURIComponent(repo)}`;
}

/** Every page of a listing: `path` with its cursor until the server names no next one. */
async function everyPage<T>(
	api: Api,
	path: string,
	field: string,
	item: (value: unknown) => T,
): Promise<T[]> {
	const all: T[] = [];
	let cursor: string | null = null;
	do {
		const query: string = cursor ? `&cursor=${encodeURIComponent(cursor)}` : "";
		const page: { items: T[]; next: string | null } = await getJson(
			api,
			`${path}?limit=100${query}`,
			(body) => {
				const answer = record(body, path);
				return {
					items: list(answer[field], field, item),
					next: optionalText(answer.next, "next"),
				};
			},
		);
		all.push(...page.items);
		cursor = page.next;
	} while (cursor);
	return all;
}

/** The organisations the caller sees. */
export function organisations(api: Api): Promise<string[]> {
	return everyPage(api, "orgs", "orgs", (value) =>
		text(record(value, "org").name, "name"),
	);
}

/** The repositories of an organisation the caller sees. */
export function repositories(api: Api, org: string): Promise<ListedRepo[]> {
	return everyPage(
		api,
		`orgs/${encodeURIComponent(org)}/repos`,
		"repos",
		(value) => {
			const repo = record(value, "repo");
			return {
				name: text(repo.name, "name"),
				description: optionalText(repo.description, "description") ?? "",
				public: flag(repo.public),
				main: optionalText(repo.main, "main"),
			};
		},
	);
}

/** One repository. */
export function repository(api: Api, org: string, repo: string): Promise<Repo> {
	return getJson(api, repoPath(org, repo), (body) => {
		const answer = record(body, "repository");
		return {
			name: text(answer.name, "name"),
			description: optionalText(answer.description, "description") ?? "",
			public: flag(answer.public),
		};
	});
}

/** The repository's refs. */
export function refs(api: Api, org: string, repo: string): Promise<Ref[]> {
	return getJson(api, `${repoPath(org, repo)}/refs`, (body) =>
		list(record(body, "refs").refs, "refs", (value) => {
			const ref = record(value, "ref");
			return {
				name: text(ref.name, "name"),
				changeset: text(ref.changeset, "changeset"),
			};
		}),
	);
}

/** One changeset. */
export function changeset(
	api: Api,
	org: string,
	repo: string,
	id: string,
): Promise<Changeset> {
	return getJson(
		api,
		`${repoPath(org, repo)}/changesets/${encodeURIComponent(id)}`,
		parseChangeset,
	);
}

/** The newest `limit` changesets the caller sees, from `main`. */
export function recentChangesets(
	api: Api,
	org: string,
	repo: string,
	limit: number,
): Promise<Changeset[]> {
	return getJson(
		api,
		`${repoPath(org, repo)}/changesets?limit=${limit}`,
		(body) =>
			list(record(body, "changesets").changesets, "changesets", parseChangeset),
	);
}

/** The names in the folder `path` of a changeset, folders first. */
export function folder(
	api: Api,
	org: string,
	repo: string,
	id: string,
	path: string,
): Promise<Entry[]> {
	return getJson(
		api,
		`${repoPath(org, repo)}/changesets/${encodeURIComponent(id)}/tree?path=${encodeURIComponent(path)}`,
		(body) =>
			foldersFirst(list(record(body, "tree").entries, "entries", parseEntry)),
	);
}

/** The paths of every file of a changeset the caller reads. */
export function filePaths(
	api: Api,
	org: string,
	repo: string,
	id: string,
): Promise<string[]> {
	return getJson(
		api,
		`${repoPath(org, repo)}/changesets/${encodeURIComponent(id)}/files`,
		(body) =>
			list(record(body, "files").files, "files", (value) =>
				text(record(value, "file").path, "path"),
			),
	);
}

/** Folders before the rest, each group in the server's order. */
export function foldersFirst(entries: Entry[]): Entry[] {
	return [
		...entries.filter((entry) => entry.kind === "folder"),
		...entries.filter((entry) => entry.kind !== "folder"),
	];
}

function flag(value: unknown): boolean | null {
	return typeof value === "boolean" ? value : null;
}

function parseBy(value: Record<string, unknown>): By {
	const actor = value.actor;
	return {
		author: optionalText(value.author, "author"),
		actor:
			actor === null || actor === undefined
				? null
				: { subject: text(record(actor, "actor").subject, "subject") },
	};
}

/** `body` as a changeset. */
export function parseChangeset(body: unknown): Changeset {
	const value = record(body, "changeset");
	const checks = record(value.checks, "checks");
	const state = checks.state;
	if (
		state !== "passed" &&
		state !== "failed" &&
		state !== "running" &&
		state !== "none"
	) {
		throw new Error("checks.state is none of the four");
	}
	return {
		id: text(value.id, "id"),
		...parseBy(value),
		timestamp: optionalNumber(value.timestamp, "timestamp"),
		message: optionalText(value.message, "message"),
		checks: { state, reverted: checks.reverted === true },
	};
}

/** `body` as one name of a folder. */
export function parseEntry(body: unknown): Entry {
	const value = record(body, "entry");
	const kind = value.kind;
	if (
		kind !== "folder" &&
		kind !== "regular" &&
		kind !== "executable" &&
		kind !== "symlink"
	) {
		throw new Error("kind is none of the four");
	}
	let last: Entry["last"] = null;
	if (value.last !== null && value.last !== undefined) {
		const change = record(value.last, "last");
		last = {
			...parseBy(change),
			timestamp: optionalNumber(change.timestamp, "timestamp"),
			message: optionalText(change.message, "message"),
		};
	}
	return { name: text(value.name, "name"), kind, last };
}
