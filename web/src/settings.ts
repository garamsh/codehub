// What a repository's settings read and change: who holds a grant, whether everyone may read
// it, its job secrets by name and the runners of the pools that take its jobs.

import { type Api, apiError, getJson } from "./api";
import { everyPage, repoPath } from "./data";
import { list, optionalNumber, optionalText, record, text } from "./shape";

/** An identity a principal is verified as. */
export interface Identity {
	issuer: string;
	subject: string;
}

/** A grant held in the repository: `prefix` empty for the whole of it. */
export interface Grant {
	prefix: string;
	access: string;
}

export interface Member {
	principal: string;
	admin: boolean;
	identities: Identity[];
}

export interface Team {
	name: string;
	members: number;
}

export type Holder =
	| {
			kind: "principal";
			principal: string;
			identities: Identity[];
			grants: Grant[];
	  }
	| { kind: "team"; team: string; members: number; grants: Grant[] };

/** Who may use a repository, as its organisation's admin reads it. */
export interface Access {
	members: Member[];
	teams: Team[];
	holders: Holder[];
}

export async function access(
	api: Api,
	org: string,
	repo: string,
): Promise<Access> {
	const organisation = `orgs/${encodeURIComponent(org)}`;
	const [members, teams, holders] = await Promise.all([
		everyPage(api, `${organisation}/members`, "members", parseMember),
		everyPage(api, `${organisation}/teams`, "teams", parseTeam),
		everyPage(api, `${repoPath(org, repo)}/grants`, "holders", parseHolder),
	]);
	return { members, teams, holders };
}

function parseIdentity(value: unknown): Identity {
	const identity = record(value, "identity");
	return {
		issuer: text(identity.issuer, "issuer"),
		subject: text(identity.subject, "subject"),
	};
}

function parseMember(value: unknown): Member {
	const member = record(value, "member");
	return {
		principal: text(member.principal, "principal"),
		admin: text(member.role, "role") === "admin",
		identities: list(member.identities, "identities", parseIdentity),
	};
}

function parseTeam(value: unknown): Team {
	const team = record(value, "team");
	return {
		name: text(team.name, "name"),
		members: optionalNumber(team.members, "members") ?? 0,
	};
}

export function parseHolder(value: unknown): Holder {
	const holder = record(value, "holder");
	const grants = list(holder.grants, "grants", (each) => {
		const grant = record(each, "grant");
		return {
			prefix: text(grant.prefix, "prefix"),
			access: text(grant.access, "access"),
		};
	});
	if (typeof holder.team === "string") {
		return {
			kind: "team",
			team: holder.team,
			members: optionalNumber(holder.members, "members") ?? 0,
			grants,
		};
	}
	return {
		kind: "principal",
		principal: text(holder.principal, "principal"),
		identities: list(holder.identities, "identities", parseIdentity),
		grants,
	};
}

/** The three levels the screen gives; administering is the organisation's role. */
export type Level = "read" | "propose" | "write";

export const LEVEL_WORDS: Record<Level, string> = {
	read: "읽기",
	propose: "변경 올리기",
	write: "합치기",
};

const ACCESS_WORDS: Record<string, string> = {
	...LEVEL_WORDS,
	run: "명령 실행",
	image_pull: "이미지 받기",
	image_push: "이미지 올리기",
	release: "판 내기",
	secrets: "비밀 값 관리",
};

/** The grants each level is: a proposal is drafted over paths its author may read, and
 * `write` includes `read`. */
const GIVEN: Record<Level, string[]> = {
	read: ["read"],
	propose: ["read", "propose"],
	write: ["write"],
};

/** The level `grants` come to and the path it is on, or null where they are no one level of
 * one path, which the screen then only words. */
export function levelOf(
	grants: Grant[],
): { level: Level; prefix: string } | null {
	const prefix = grants[0]?.prefix;
	if (
		prefix === undefined ||
		grants.some(
			(grant) =>
				grant.prefix !== prefix || !Object.hasOwn(LEVEL_WORDS, grant.access),
		)
	) {
		return null;
	}
	const held = new Set(grants.map((grant) => grant.access));
	const level = held.has("write")
		? "write"
		: held.has("propose")
			? "propose"
			: "read";
	return { level, prefix };
}

/** The levels that can be given on `prefix`: `propose` is held for the whole repository. */
export function levels(prefix: string): Level[] {
	return prefix === "" ? ["read", "propose", "write"] : ["read", "write"];
}

/** What `grants` come to in words, a path's before each. */
export function grantWords(grants: Grant[]): string {
	const byPrefix = new Map<string, string[]>();
	for (const { prefix, access } of grants) {
		const words = byPrefix.get(prefix) ?? [];
		words.push(ACCESS_WORDS[access] ?? access);
		byPrefix.set(prefix, words);
	}
	return Array.from(byPrefix, ([prefix, words]) =>
		prefix ? `${prefix}: ${words.join(", ")}` : words.join(", "),
	).join(" / ");
}

/** What to add and to take away for a holder of `held` to come to `level` on `prefix`. */
export function changeOfLevel(
	held: Grant[],
	level: Level,
	prefix: string,
): { add: Grant[]; take: Grant[] } {
	const wanted = GIVEN[level];
	const here = held.filter((grant) => grant.prefix === prefix);
	return {
		add: wanted
			.filter((access) => !here.some((grant) => grant.access === access))
			.map((access) => ({ prefix, access })),
		take: here.filter(
			(grant) =>
				Object.hasOwn(LEVEL_WORDS, grant.access) &&
				!wanted.includes(grant.access),
		),
	};
}

/** Who a grant is given to. */
export type Holding = { principal: string } | { team: string };

/** A request that changes something: an `ApiError` where the server refuses it. */
export async function change(
	api: Api,
	method: "PUT" | "POST" | "DELETE",
	path: string,
	body?: unknown,
): Promise<void> {
	const answer = await api(
		path,
		body === undefined
			? { method }
			: {
					method,
					headers: { "content-type": "application/json" },
					body: JSON.stringify(body),
				},
	);
	if (!answer.ok) {
		throw await apiError(answer);
	}
}

export async function giveGrant(
	api: Api,
	org: string,
	repo: string,
	to: Holding,
	grant: Grant,
): Promise<void> {
	if ("team" in to) {
		const team = encodeURIComponent(to.team);
		await change(
			api,
			"PUT",
			`${repoPath(org, repo)}/teams/${team}/grants`,
			grant,
		);
		return;
	}
	await change(api, "PUT", `${repoPath(org, repo)}/grants`, {
		principal: to.principal,
		...grant,
	});
}

export async function takeGrant(
	api: Api,
	org: string,
	repo: string,
	from: Holding,
	grant: Grant,
): Promise<void> {
	const query = new URLSearchParams({
		prefix: grant.prefix,
		access: grant.access,
	});
	let path = `${repoPath(org, repo)}/grants`;
	if ("team" in from) {
		path = `${repoPath(org, repo)}/teams/${encodeURIComponent(from.team)}/grants`;
	} else {
		query.set("principal", from.principal);
	}
	await change(api, "DELETE", `${path}?${query}`);
}

/** A job secret by name; no value is ever read. */
export interface Secret {
	name: string;
	/** When it was last set, null where not known. */
	updated: number | null;
}

export function secrets(
	api: Api,
	org: string,
	repo: string,
): Promise<Secret[]> {
	return getJson(api, `${repoPath(org, repo)}/secrets`, (body) =>
		list(record(body, "secrets").secrets, "secrets", (value) => {
			const secret = record(value, "secret");
			return {
				name: text(secret.name, "name"),
				updated: optionalNumber(secret.updated_at, "updated_at"),
			};
		}),
	);
}

export function secretPath(org: string, repo: string, name: string): string {
	return `${repoPath(org, repo)}/secrets/${encodeURIComponent(name)}`;
}

export interface Instance {
	name: string;
	seen: number;
	jobs: number;
}

/** A runner's registration and the machines that claim under it. */
export interface Runner {
	id: number;
	labels: string[];
	instances: Instance[];
}

export interface Computers {
	/** The names of the pools that take the repository's jobs. */
	pools: string[];
	runners: Runner[];
}

/** The pools of the organisation that take jobs of the repository `id`, and their runners. */
export async function computers(
	api: Api,
	org: string,
	id: number,
): Promise<Computers> {
	const organisation = `orgs/${encodeURIComponent(org)}`;
	const all = await getJson(api, `${organisation}/pools`, (body) =>
		list(record(body, "pools").pools, "pools", (value) => {
			const pool = record(value, "pool");
			return {
				name: text(pool.name, "name"),
				repositories:
					pool.repository_ids === null
						? null
						: list(pool.repository_ids, "repository_ids", (each) =>
								optionalNumber(each, "repository_id"),
							),
			};
		}),
	);
	const pools = all
		.filter((pool) => pool.repositories?.includes(id) ?? true)
		.map((pool) => pool.name);
	const runners = await Promise.all(
		pools.map((pool) =>
			getJson(
				api,
				`${organisation}/pools/${encodeURIComponent(pool)}/runners`,
				parseRunners,
			),
		),
	);
	return { pools, runners: runners.flat() };
}

export function parseRunners(body: unknown): Runner[] {
	return list(record(body, "runners").runners, "runners", (value) => {
		const runner = record(value, "runner");
		return {
			id: optionalNumber(runner.id, "id") ?? 0,
			labels: list(runner.labels, "labels", (each) => text(each, "label")),
			instances: list(runner.instances, "instances", (each) => {
				const instance = record(each, "instance");
				return {
					name: optionalText(instance.name, "name") ?? "",
					seen: optionalNumber(instance.seen_at, "seen_at") ?? 0,
					jobs: list(instance.jobs, "jobs", (job) => job).length,
				};
			}),
		};
	});
}

/** How long without a claim or a heartbeat, in seconds, before a runner no longer reads as
 * waiting for work. */
const SILENT_AFTER = 120;

/** What a runner is doing, as its row words it: `tone` the dot's. */
export function runnerState(
	runner: Runner,
	now: number,
): { words: string; tone: "go" | "ok" | ""; silentSince: number | null } {
	const jobs = runner.instances.reduce((sum, each) => sum + each.jobs, 0);
	if (jobs > 0) {
		return { words: `${jobs}개 도는 중`, tone: "go", silentSince: null };
	}
	if (runner.instances.length === 0) {
		return { words: "연결한 적 없음", tone: "", silentSince: null };
	}
	const seen = Math.max(...runner.instances.map((each) => each.seen));
	return now - seen > SILENT_AFTER
		? { words: "마지막 연락", tone: "", silentSince: seen }
		: { words: "쉬는 중", tone: "ok", silentSince: null };
}

export function runnerName(runner: Runner): string {
	return (
		runner.instances.map((each) => each.name).join(", ") ||
		runner.labels.join(", ") ||
		`실행기 ${runner.id}`
	);
}
