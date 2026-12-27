// What the screens read from the server, each checked for its shape.

import { type Api, getJson } from "./api";
import { encodePath } from "./route";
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
	/** The repository's identity, which a pool names it by. */
	id: number | null;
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
export async function everyPage<T>(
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

/** The author text of the changes of the person signed in, `<issuer> <subject>`. */
export function ownIdentity(api: Api): Promise<string> {
	return getJson(api, "principal", parseIdentity);
}

/** `body` of `/web/api/principal` as an author text. */
function parseIdentity(body: unknown): string {
	const own = record(body, "principal");
	return `${text(own.issuer, "issuer")} ${text(own.subject, "subject")}`;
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
			id: optionalNumber(answer.id, "id"),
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

/** The changeset that brought one line, as blame tells it. */
export interface BlameLine {
	changeset: string;
	author: string;
	timestamp: number;
}

/** The changesets of a file's lines in order, or null for a file that is not text. */
export function blame(
	api: Api,
	org: string,
	repo: string,
	id: string,
	path: string,
): Promise<BlameLine[] | null> {
	return getJson(
		api,
		`${repoPath(org, repo)}/changesets/${encodeURIComponent(id)}/blame/${encodePath(path)}`,
		(body) => {
			const answer = record(body, "blame");
			if (answer.type === "binary") {
				return null;
			}
			return list(answer.lines, "lines", (value) => {
				const line = record(value, "line");
				const timestamp = optionalNumber(line.timestamp, "timestamp");
				return {
					changeset: text(line.changeset, "changeset"),
					author: text(line.author, "author"),
					timestamp: timestamp ?? 0,
				};
			});
		},
	);
}

/** The most pages of a path's history read for one screen. */
const HISTORY_PAGES = 5;

/** The changesets that changed `path` as of `id`, newest first: one page after another until
 * `enough` of those read, or the history ends. */
export async function pathChangesets(
	api: Api,
	org: string,
	repo: string,
	id: string,
	path: string,
	limit: number,
	enough: (read: Changeset[]) => boolean,
): Promise<Changeset[]> {
	const all: Changeset[] = [];
	const base = `${repoPath(org, repo)}/changesets?path=${encodeURIComponent(path)}&limit=${limit}`;
	let from = `&at=${encodeURIComponent(id)}`;
	for (let pages = 0; pages < HISTORY_PAGES; pages += 1) {
		const page = await getJson(api, base + from, (body) => {
			const answer = record(body, "changesets");
			return {
				items: list(answer.changesets, "changesets", parseChangeset),
				next: optionalText(answer.next, "next"),
			};
		});
		all.push(...page.items);
		if (enough(all) || !page.next) {
			break;
		}
		from = `&cursor=${encodeURIComponent(page.next)}`;
	}
	return all;
}

/** One page of history: the changesets that changed `path`, or any path where it is empty,
 * newest first, as of `at`, or of `main` where it is null. */
export function historyPage(
	api: Api,
	org: string,
	repo: string,
	path: string,
	at: string | null,
	cursor: string | null,
): Promise<{ changesets: Changeset[]; next: string | null }> {
	const query = new URLSearchParams({ limit: "30" });
	if (path) {
		query.set("path", path);
	}
	// A cursor already names where the listing started.
	if (cursor) {
		query.set("cursor", cursor);
	} else if (at) {
		query.set("at", at);
	}
	return getJson(api, `${repoPath(org, repo)}/changesets?${query}`, (body) => {
		const answer = record(body, "changesets");
		return {
			changesets: list(answer.changesets, "changesets", parseChangeset),
			next: optionalText(answer.next, "next"),
		};
	});
}

/** One file of what a changeset changed. */
export interface FileChange {
	path: string;
	status: "added" | "modified" | "deleted";
	/** The difference: unified text, or why there is none here. */
	diff:
		| { type: "lines"; unified: string }
		| { type: "binary" | "kind" | "omitted" };
	added: number | null;
	removed: number | null;
}

/** What a changeset changed against its first parent: every file, or `path` alone, whole. */
export function changedFiles(
	api: Api,
	org: string,
	repo: string,
	id: string,
	path?: string,
): Promise<FileChange[]> {
	const query = path ? `?path=${encodeURIComponent(path)}` : "";
	return getJson(
		api,
		`${repoPath(org, repo)}/changesets/${encodeURIComponent(id)}/diff${query}`,
		(body) => list(record(body, "diff").diffs, "diffs", parseFileChange),
	);
}

function parseFileChange(body: unknown): FileChange {
	const value = record(body, "file change");
	const status = value.status;
	if (status !== "added" && status !== "modified" && status !== "deleted") {
		throw new Error("status is none of the three");
	}
	return {
		path: text(value.path, "path"),
		status,
		diff: parseDifference(value.diff),
		added: optionalNumber(value.added, "added"),
		removed: optionalNumber(value.removed, "removed"),
	};
}

function parseDifference(body: unknown): FileChange["diff"] {
	const value = record(body, "diff");
	const type = value.type;
	if (type === "lines") {
		return { type, unified: text(value.unified, "unified") };
	}
	if (type !== "binary" && type !== "kind" && type !== "omitted") {
		throw new Error("diff.type is none of the four");
	}
	return { type };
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

/** Who `value` says made a change. */
export function parseBy(value: Record<string, unknown>): By {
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
