import { renderToStaticMarkup } from "react-dom/server";
import { expect, test } from "vitest";

import { ApiError } from "./api";
import {
	type Access,
	changeOfLevel,
	computers,
	grantWords,
	levelOf,
	levels,
	type Runner,
	runnerState,
} from "./settings";
import { AccessSection } from "./settings-access";
import { changeFailure } from "./settings-dialog";
import { changedWords } from "./settings-jobs";
import { Elsewhere } from "./settings-screen";

const whole = (...access: string[]) =>
	access.map((each) => ({ prefix: "", access: each }));

test("reads the grants of one path as one of three levels", () => {
	expect(levelOf(whole("read"))).toEqual({ level: "read", prefix: "" });
	expect(levelOf(whole("propose", "read"))?.level).toBe("propose");
	expect(levelOf(whole("read", "write"))?.level).toBe("write");
	expect(levelOf([{ prefix: "docs", access: "write" }])).toEqual({
		level: "write",
		prefix: "docs",
	});
});

test("reads no level of another action or of two paths, and words them", () => {
	const two = [...whole("read"), { prefix: "docs", access: "write" }];
	expect(levelOf(two)).toBe(null);
	expect(grantWords(two)).toBe("읽기 / docs: 합치기");
	expect(levelOf(whole("read", "secrets"))).toBe(null);
	expect(grantWords(whole("read", "secrets"))).toBe("읽기, 비밀 값 관리");
});

test("offers no proposing on a path, where it cannot be granted", () => {
	expect(levels("")).toEqual(["read", "propose", "write"]);
	expect(levels("docs")).toEqual(["read", "write"]);
});

test("changes a level by what is missing and what is over, on its path alone", () => {
	expect(changeOfLevel(whole("write"), "read", "")).toEqual({
		add: whole("read"),
		take: whole("write"),
	});
	expect(changeOfLevel(whole("read"), "propose", "")).toEqual({
		add: whole("propose"),
		take: [],
	});
	expect(changeOfLevel(whole("read", "propose"), "write", "")).toEqual({
		add: whole("write"),
		take: whole("read", "propose"),
	});
});

const runner = (instances: Runner["instances"]): Runner => ({
	id: 7,
	labels: [],
	instances,
});

test("words what a runner is doing", () => {
	const at = (seen: number, jobs = 0) => ({ name: "pc", seen, jobs });
	expect(runnerState(runner([at(0, 2)]), 1000).words).toBe("2개 도는 중");
	expect(runnerState(runner([at(990)]), 1000).words).toBe("쉬는 중");
	expect(runnerState(runner([at(100)]), 1000)).toMatchObject({
		words: "마지막 연락",
		silentSince: 100,
	});
	expect(runnerState(runner([]), 1000).words).toBe("연결한 적 없음");
});

test("asks the runners of the pools that take the repository's jobs, and no other", async () => {
	const asked: string[] = [];
	const answer = await computers(
		async (path) => {
			asked.push(path);
			return Response.json(
				path.endsWith("/pools")
					? {
							pools: [
								{ name: "every", repository_ids: null },
								{ name: "mine", repository_ids: [3, 4] },
								{ name: "other", repository_ids: [5] },
								{ name: "none", repository_ids: [] },
							],
						}
					: { runners: [] },
			);
		},
		"org",
		4,
	);
	expect(answer.pools).toEqual(["every", "mine"]);
	expect(asked).toEqual([
		"orgs/org/pools",
		"orgs/org/pools/every/runners",
		"orgs/org/pools/mine/runners",
	]);
});

const identity = (subject: string) => [
	{ issuer: "https://login.test", subject },
];

const drawn = (access: Access) =>
	renderToStaticMarkup(
		<AccessSection
			api={async () => new Response()}
			org="org"
			repo="repo"
			access={access}
			changed={() => {}}
		/>,
	);

test("shows an admin's role as words, once, and a path beside its grants", () => {
	const page = drawn({
		members: [{ principal: "1", admin: true, identities: identity("ada") }],
		teams: [],
		holders: [
			{
				kind: "principal",
				principal: "1",
				identities: identity("ada"),
				grants: whole("read"),
			},
			{
				kind: "team",
				team: "product",
				members: 6,
				grants: [{ prefix: "<b>docs", access: "read" }],
			},
		],
	});
	expect(page.match(/>ada</g)).toHaveLength(1);
	expect(page).toContain(">관리<");
	expect(page).toContain("팀, 6명");
	expect(page).toContain("&lt;b&gt;docs");
});

test("words a combination that is no level, with nothing to choose", () => {
	const page = drawn({
		members: [],
		teams: [],
		holders: [
			{
				kind: "team",
				team: "ops",
				members: 1,
				grants: whole("read", "release"),
			},
		],
	});
	expect(page).toContain("읽기, 판 내기");
	expect(page).not.toContain('aria-expanded="false">읽기');
});

test("leads to where permissions are managed only where the role is given it", () => {
	const linked = renderToStaticMarkup(
		<Elsewhere url="https://garam.test/permissions" />,
	);
	expect(linked).toContain('href="https://garam.test/permissions"');
	const bare = renderToStaticMarkup(<Elsewhere url={null} />);
	expect(bare).toContain("권한은 외부에서 관리합니다.");
	expect(bare).not.toContain("<a");
});

test("words when a secret was set", () => {
	expect(changedWords(0, 3 * 86_400)).toBe("3일 전에 바꿈");
	expect(changedWords(100, 100)).toBe("방금 바꿈");
	expect(changedWords(0, 86_400)).toBe("어제 바꿈");
});

test("says why a change was not made without the server's words", () => {
	expect(changeFailure(new ApiError(400, "value s3cret is bad"))).toBe(
		"받을 수 없는 값입니다.",
	);
	expect(changeFailure(new Error("s3cret"))).toBe("바꾸지 못했습니다.");
});
