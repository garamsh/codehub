// The checks of one changeset (#595), and what they came to in the screens' words.

import { type Api, getJson } from "./api";
import { repoPath } from "./data";
import { list, optionalNumber, record, text } from "./shape";

/** What came of reverting a changeset because a check did not pass. */
export type Revert =
	| { outcome: "landed" }
	| { outcome: "conflicted"; paths: string[] }
	| { outcome: "failed"; reason: string };

/** One check of a changeset. */
export interface Check {
	name: string;
	state: CheckRun;
	/** The end of what it wrote, as the server keeps it. */
	output: string;
	started: number | null;
	ended: number | null;
	revert: Revert | null;
}

const STATES = [
	"waiting",
	"queued",
	"running",
	"passed",
	"failed",
	"timed_out",
	"cancelled",
	"skipped",
	"cached",
] as const;

export type CheckRun = (typeof STATES)[number];

/** The checks of a changeset, and whether they are known yet. */
export interface Checks {
	/** False where the server has not planned them, so that none listed is no answer. */
	planned: boolean;
	checks: Check[];
}

export function changeChecks(
	api: Api,
	org: string,
	repo: string,
	id: string,
): Promise<Checks> {
	return getJson(
		api,
		`${repoPath(org, repo)}/changesets/${encodeURIComponent(id)}/checks`,
		parseChecks,
	);
}

export function parseChecks(body: unknown): Checks {
	const value = record(body, "checks");
	return {
		// A server that plans as a change lands says nothing of it.
		planned: value.planned !== false,
		checks: list(value.checks, "checks", parseCheck),
	};
}

function parseCheck(body: unknown): Check {
	const value = record(body, "check");
	const state = STATES.find((each) => each === value.state);
	if (!state) {
		throw new Error("state is no check's");
	}
	return {
		name: text(value.name, "name"),
		state,
		output: text(value.output_tail, "output_tail"),
		started: optionalNumber(value.started_at, "started_at"),
		ended: optionalNumber(value.ended_at, "ended_at"),
		revert: parseRevert(value.revert),
	};
}

function parseRevert(body: unknown): Revert | null {
	if (body === null || body === undefined) {
		return null;
	}
	const value = record(body, "revert");
	switch (value.outcome) {
		case "landed":
			return { outcome: "landed" };
		case "conflicted":
			return {
				outcome: "conflicted",
				paths: list(value.paths, "paths", (path) => text(path, "path")),
			};
		case "failed":
			return { outcome: "failed", reason: text(value.reason, "reason") };
		default:
			throw new Error("outcome is no revert's");
	}
}

/** Whether a check has yet to end. */
export function unfinished(check: Check): boolean {
	return ["waiting", "queued", "running"].includes(check.state);
}

/** Whether a check ran and did not pass, which is what a change is reverted for. */
export function failed(check: Check): boolean {
	return check.state === "failed" || check.state === "timed_out";
}

/** How long `seconds` is. */
export function took(seconds: number): string {
	const whole = Math.max(0, Math.round(seconds));
	if (whole < 60) {
		return `${whole}초`;
	}
	if (whole < 3600) {
		const rest = whole % 60;
		return `${Math.floor(whole / 60)}분${rest ? ` ${rest}초` : ""}`;
	}
	const minutes = Math.floor((whole % 3600) / 60);
	return `${Math.floor(whole / 3600)}시간${minutes ? ` ${minutes}분` : ""}`;
}

const WORDS: Record<CheckRun, string> = {
	waiting: "앞 검사를 기다림",
	queued: "차례를 기다림",
	running: "도는 중",
	passed: "통과",
	failed: "실패",
	timed_out: "시간 넘김",
	cancelled: "취소",
	skipped: "건너뜀",
	cached: "이미 통과",
};

/** What a check's row says: `shown` at its end, and `said` only to assistive technology where
 * what is shown does not say what the check came to. */
export function checkWords(
	check: Check,
	now: number,
): { shown: string; said: string | null } {
	const word = WORDS[check.state];
	if (check.state === "running" && check.started !== null) {
		return { shown: `${word}, ${took(now - check.started)}째`, said: null };
	}
	const ran = check.state === "passed" || check.state === "failed";
	if (ran && check.started !== null && check.ended !== null) {
		return { shown: took(check.ended - check.started), said: word };
	}
	return { shown: word, said: null };
}
