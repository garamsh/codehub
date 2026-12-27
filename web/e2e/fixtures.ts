// The API's answers for the screens' browser tests: the data of the drawings of the branch
// design/web-ui, answered at `/web/api/` and `/web/content/` in place of the server.

import type { Page } from "@playwright/test";

const address = (at: number) => `sha256:${at.toString(16).padStart(64, "0")}`;

interface Change {
	by: string;
	message: string;
	/** Seconds before now. */
	age: number;
	state: "passed" | "failed" | "running" | "none";
}

function changeset(id: string, change: Change) {
	const bot = change.by !== "박";
	const subject = `grn:acme/iam/bot/${change.by}`;
	return {
		id,
		parents: [],
		author: bot
			? `https://login.test sam (bot ${subject})`
			: `https://login.test ${change.by}`,
		actor: bot ? { subject } : null,
		timestamp: Math.floor(Date.now() / 1000) - change.age,
		message: change.message,
		checks: { state: change.state, reverted: false },
	};
}

const MINUTE = 60;
const HOUR = 3600;
const DAY = 86_400;

/** The repositories of the drawing's list, each with its newest change. */
const REPOS: [string, string, Change][] = [
	[
		"garam",
		"데스크톱 앱과 봇 실행기",
		{
			by: "Mina",
			message: "봇이 스킬을 찾게 하기",
			age: 12 * MINUTE,
			state: "passed",
		},
	],
	[
		"garam-server",
		"서버와 웹",
		{
			by: "Haru",
			message: "폴더 화면을 카드로 보여 주기",
			age: 3 * MINUTE,
			state: "running",
		},
	],
	[
		"codehub",
		"코드 저장소",
		{
			by: "Jin",
			message: "밤 시험에서 놓친 곳 잡기",
			age: 25 * MINUTE,
			state: "passed",
		},
	],
	[
		"mica",
		"봇이 일하는 컴퓨터",
		{
			by: "Kai",
			message: "화면 장치 이름 정리하기",
			age: 2 * HOUR,
			state: "passed",
		},
	],
	[
		"sluice",
		"밖으로 나가는 문",
		{ by: "Kai", message: "내부 주소 막기", age: DAY + HOUR, state: "passed" },
	],
	[
		"aurora",
		"클러스터와 배포",
		{
			by: "Ian",
			message: "인증서 갱신 주기 바꾸기",
			age: 8 * MINUTE,
			state: "failed",
		},
	],
];

/** The root folder of the drawing's repository: name, last message, its age. */
const ROOT: [string, "folder" | "regular", string, number][] = [
	[".config", "folder", "시험 묶음 나누기", DAY + HOUR],
	["crates", "folder", "밤 시험에서 놓친 곳 잡기", 25 * MINUTE],
	["deploy", "folder", "외부 부품 아홉 개 올리기", 35 * MINUTE],
	["dev", "folder", "시험용 열쇠를 코드로 만들기", 45 * MINUTE],
	["docs", "folder", "필요한 DB 버전 적기", 2 * HOUR],
	["e2e", "folder", "검사 계획과 대기 줄 나누기", HOUR],
	["loadtest", "folder", "동시에 합치는 시험 더하기", 3 * DAY],
	["AGENTS.md", "regular", "리뷰 규칙 짧게 쓰기", DAY + HOUR],
	["Cargo.toml", "regular", "외부 부품 아홉 개 올리기", 35 * MINUTE],
	["Makefile", "regular", "시험 묶음 나누기", DAY + HOUR],
	["README.md", "regular", "첫 설치 안내로 잇기", 2 * DAY + HOUR],
	["compose.yaml", "regular", "시험 묶음 나누기", DAY + HOUR],
];

export const README = `# codehub

사람과 수백 개의 봇이 한 코드에서 함께 일하도록 만든 코드 저장소입니다. 변경 하나하나를 서버가 받아 순서대로 합치고, 검사에 실패한 변경은 스스로 되돌립니다.

처음이라면 첫 설치 안내부터 보세요. 서버에 올리는 방법은 배포 안내에 있습니다.
`;

/** The file of the drawings `code` and `blame`: their 36 lines, then filled to the 152 the
 * drawing counts. */
export const CODE = [
	"//! The target a symbolic link of format version 1 may hold (ADR 0107). The server, `ch` and the",
	"//! job agent share it: the server refuses to record a link that breaks it, and `ch` and the agent",
	"//! refuse to lay one out, so that no link of a tree leads outside it.",
	"//!",
	"//! A target is a relative path in normal form: zero or more `..` parts, then zero or more names,",
	"//! at least one part in all, separated by single `/`. A name is non-empty, holds no NUL, and is",
	"//! neither `.` nor `..`. The `..` parts climb from the link's directory and may not climb above",
	"//! the repository root. Following such a link from inside the tree never leaves it: a `..` only",
	"//! climbs from a real directory, by no more than its depth, and a name only descends, through a",
	"//! link that keeps to the same rule.",
	"",
	"use std::fmt;",
	"",
	"/// The longest target, in bytes: one less than the 4096 bytes of Linux's `PATH_MAX`, which counts",
	"/// the terminating NUL.",
	"pub const MAX_TARGET: usize = 4095;",
	"",
	'const PARENT: &[u8] = b"..";',
	"",
	"/// Why bytes are not a target a link may hold.",
	"#[derive(Clone, Copy, PartialEq, Eq, Debug)]",
	"pub enum TargetError {",
	"    /// The target is empty.",
	"    Empty,",
	"    /// The target is longer than [`MAX_TARGET`] bytes; the length it has.",
	"    TooLong(u64),",
	"    /// The target starts with `/`.",
	"    Absolute,",
	"    /// A part is empty, `.`, or holds NUL, or a `..` follows a name.",
	"    NotNormal,",
	"    /// The `..` parts climb above the repository root.",
	"    Escapes,",
	"}",
	"",
	"impl fmt::Display for TargetError {",
	"    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {",
	...Array.from({ length: 116 }, (_, at) => `// ${at + 37}`),
].join("\n");

/** Where the drawing of a file is: its folders, open, and the file. */
export const CODE_PATH = "crates/layout-rule/src/link.rs";

/** The names of each folder around the drawing's file. */
const CODE_TREE: Record<string, [string, "folder" | "regular"][]> = {
	"": [
		["crates", "folder"],
		["deploy", "folder"],
		["docs", "folder"],
		["e2e", "folder"],
		["Cargo.toml", "regular"],
		["Makefile", "regular"],
		["README.md", "regular"],
	],
	crates: [
		["adapter-postgres", "folder"],
		["app", "folder"],
		["ch", "folder"],
		["layout-rule", "folder"],
		["ledger", "folder"],
		["runner", "folder"],
	],
	"crates/layout-rule": [
		["src", "folder"],
		["Cargo.toml", "regular"],
	],
	"crates/layout-rule/src": [
		["disk.rs", "regular"],
		["entry.rs", "regular"],
		["lib.rs", "regular"],
		["link.rs", "regular"],
	],
};

/** The changes of the drawing `blame`, and the first line each run of lines starts at. */
const BLAMED: Record<string, Change> = {
	[address(300)]: {
		by: "Jin",
		message: "파일 놓는 규칙을 한곳에 모으기",
		age: HOUR,
		state: "passed",
	},
	[address(301)]: {
		by: "Kai",
		message: "링크가 저장소 밖을 못 가리키게 하기",
		age: 3 * DAY,
		state: "passed",
	},
	[address(302)]: {
		by: "박",
		message: "오류 글을 알아보기 쉽게",
		age: DAY,
		state: "passed",
	},
};
const RUNS: [number, number][] = [
	[1, 300],
	[10, 301],
	[22, 300],
	[31, 302],
];

/** What a test changes of the answers. */
export interface Answers {
	/** The text of README.md. */
	readme?: string;
	/** Whether the folders are those around the drawing's file. */
	code?: boolean;
	/** The bytes of a file by its path, and the status they are answered with. */
	files?: Record<string, { body: string | Buffer; status?: number }>;
	/** Whether the settings' listings are refused, as to a person who is no admin. */
	refused?: boolean;
	/** Whether an outside decides who may do what. */
	external?: boolean;
}

/** The address of the changeset whose difference the fixtures answer. */
export const LANDED = address(500);

/** The difference of that changeset's first file. */
const UNIFIED = `@@ -18,3 +18,4 @@
 /// <script>window.ran = 1</script>
-const OLD: i32 = 1;
+const NEW: i32 = 2;
+const MORE: i32 = 3;
 fn main() {}
@@ -97 +98 @@
 }
`;

/** Answers `/web/api/` and `/web/content/` of `page` with the drawings' data. The folders:
 * `void` is empty, `docs/big` holds 5000 files. Organisation `locked` answers 403. */
export async function answerApi(page: Page, answers: Answers = {}) {
	await page.route("**/web/content/**", (route) => {
		const path = decodeURIComponent(
			new URL(route.request().url()).pathname.split("/files/")[1] ?? "",
		);
		const file = answers.files?.[path];
		return route.fulfill({
			status: file?.status ?? 200,
			contentType: "text/plain; charset=utf-8",
			body:
				file?.body ??
				(path.endsWith("link.rs") ? CODE : (answers.readme ?? README)),
		});
	});
	await page.route("**/web/api/**", (route) => {
		if (route.request().method() !== "GET") {
			return route.fulfill({ status: 204 });
		}
		const url = new URL(route.request().url());
		const path = decodeURIComponent(url.pathname.slice("/web/api/".length));
		const answer = body(path, url.searchParams, answers);
		return answer === undefined
			? route.fulfill({ status: 404, json: { detail: "not found" } })
			: route.fulfill(
					answer === null
						? { status: 403, json: { detail: "forbidden" } }
						: { json: answer },
				);
	});
}

/** The checks of a change that was reverted, in the shape of the drawing `checks`. */
const FAILED_RUN = (
	[
		["빌드", "passed", "built", null],
		["시험", "failed", "test result: FAILED <img src=x>", "landed"],
		["느린 시험", "timed_out", "", null],
		["문서 링크", "cancelled", "", null],
		["배포", "skipped", "", null],
	] as const
).map(([name, state, output_tail, outcome]) => ({
	name,
	state,
	output_tail,
	started_at: state === "skipped" ? null : 0,
	ended_at: state === "skipped" ? null : 48,
	revert: outcome && { outcome, changeset: address(300) },
}));

/** The open proposals of the drawing `changes`. */
const PROPOSALS = [
	{
		name: "database-version",
		by: "Jin",
		message:
			'PostgreSQL이 18보다 낮으면 시작 전에 알리기\n\n설명 <img src=x onerror="window.ran = 1">',
		age: 20 * MINUTE,
		files: 2,
		added: 118,
		removed: 3,
		conflicts: [] as string[] | null,
	},
	{
		name: "install/pictures",
		by: "박",
		message: "첫 설치 안내에 그림 더하기",
		age: 2 * HOUR,
		files: 4,
		added: 36,
		removed: 8,
		conflicts: ["docs/first.md"],
	},
];

function proposal(each: (typeof PROPOSALS)[number]) {
	const { id, author, actor, timestamp, message } = changeset(LANDED, {
		...each,
		state: "none",
	});
	const { name, files, added, removed, conflicts } = each;
	return {
		name,
		changeset: id,
		author,
		actor,
		timestamp,
		message,
		files,
		added,
		removed,
		conflicts,
	};
}

const person = (subject: string) => [{ issuer: "https://login.test", subject }];

/** Who may use a repository, as the drawing `settings` shows it. */
const MEMBERS = [
	{ principal: "p1", role: "admin", identities: person("박서연") },
	{ principal: "p2", role: "member", identities: person("Jin") },
	{ principal: "p3", role: "member", identities: person("Kai") },
	{ principal: "p4", role: "member", identities: person("Mina") },
];

const TEAMS = [{ name: "제품팀", members: 6 }];

const held = (...access: string[]) =>
	access.map((each) => ({ prefix: "", access: each }));

const HOLDERS = [
	{ principal: "p2", identities: person("Jin"), grants: held("write") },
	{
		principal: "p3",
		identities: person("Kai"),
		grants: held("propose", "read"),
	},
	{ team: "제품팀", members: 6, grants: held("read") },
];

function secretNames() {
	const now = Math.floor(Date.now() / 1000);
	return [
		{ name: "REGISTRY_TOKEN", updated_at: now - 3 * DAY },
		{ name: "S3_TEST_KEY", updated_at: now - 8 * DAY },
	];
}

const POOLS = [
	{ name: "default", repository_ids: null },
	{ name: "elsewhere", repository_ids: [9] },
];

function runners() {
	const now = Math.floor(Date.now() / 1000);
	return [
		{
			id: 1,
			labels: [],
			instances: [{ name: "aurora 클러스터", seen_at: now, jobs: [1, 2] }],
		},
		{
			id: 2,
			labels: [],
			instances: [{ name: "사무실 PC", seen_at: now, jobs: [] }],
		},
	];
}

/** The body of `path`, null where it is forbidden, undefined where there is nothing. */
function body(path: string, query: URLSearchParams, answers: Answers): unknown {
	const [orgs, org, repos, name, what, id, view] = path.split("/");
	if (orgs === "principal") {
		return { id: "1", issuer: "https://login.test", subject: "박" };
	}
	if (orgs !== "orgs") {
		return undefined;
	}
	if (org === undefined) {
		return { orgs: [{ name: "가람" }], next: null };
	}
	if (org === "locked") {
		return null;
	}
	if (repos === "members") {
		return answers.refused ? null : { members: MEMBERS, next: null };
	}
	if (repos === "teams") {
		return answers.refused ? null : { teams: TEAMS, next: null };
	}
	if (repos === "pools") {
		if (answers.refused) {
			return null;
		}
		if (name === undefined) {
			return { pools: POOLS };
		}
		return { runners: name === "default" ? runners() : [] };
	}
	if (repos !== "repos") {
		return undefined;
	}
	const index = REPOS.findIndex(([repo]) => repo === name);
	if (name === undefined) {
		return {
			repos: REPOS.map(([repo, description], at) => ({
				name: repo,
				description,
				public: false,
				main: address(at + 1),
			})),
			next: null,
		};
	}
	if (name === "bare") {
		if (what === undefined) {
			return { name, description: "", public: false };
		}
		return what === "refs" ? { refs: [] } : { changesets: [] };
	}
	const repo = REPOS[index];
	if (!repo) {
		return undefined;
	}
	if (what === "grants") {
		return answers.refused ? null : { holders: HOLDERS, next: null };
	}
	if (what === "secrets") {
		return answers.refused ? null : { secrets: secretNames() };
	}
	if (what === "proposals") {
		if (id === undefined) {
			return { proposals: PROPOSALS.map(proposal), next: null };
		}
		if (id !== "plan" || query.get("name") !== "database-version") {
			return undefined;
		}
		return {
			checks: [
				["빌드와 시험", "run"],
				["DB 시험", "cached"],
				["문서 링크", null],
			].map(([check, outcome]) => ({ name: check, outcome })),
		};
	}
	if (what === "changesets" && view === "checks") {
		if (id === address(200)) {
			return { planned: false, checks: [] };
		}
		if (id === address(201)) {
			return { checks: FAILED_RUN };
		}
		return {
			checks: [
				{
					name: "빌드와 시험",
					state: "passed",
					output_tail: "",
					started_at: 0,
					ended_at: 360,
					revert: null,
				},
			],
		};
	}
	if (what === undefined) {
		return {
			name,
			id: 1,
			description: "사람과 봇이 함께 쓰는 코드 저장소",
			public: answers.external ? null : false,
		};
	}
	if (what === "refs") {
		return {
			refs: [
				{ name: "main", changeset: address(index + 1) },
				{ name: "proposal/database-version", changeset: LANDED },
				{ name: "proposal/install/pictures", changeset: LANDED },
				{ name: "release/v0.1.0-dev.6", changeset: address(100) },
			],
		};
	}
	if (what === "changesets" && id === undefined) {
		if (query.get("path")) {
			return {
				changesets: Object.entries(BLAMED).map(([at, change]) =>
					changeset(at, change),
				),
				next: null,
			};
		}
		if (query.get("cursor")) {
			return {
				changesets: [
					changeset(address(210), {
						by: "Kai",
						message: "첫 변경",
						age: 9 * DAY,
						state: "failed",
					}),
				],
				next: null,
			};
		}
		const people = ["Jin", "Kai", "Mina", "Ian", "박"];
		return {
			next: query.get("limit") === "30" ? "older" : null,
			changesets: people.map((by, at) =>
				changeset(address(200 + at), {
					by,
					message: "변경",
					age: (at + 1) * HOUR,
					state: "passed",
				}),
			),
		};
	}
	if (what === "changesets" && view === undefined) {
		const release = id === address(100);
		if (id === LANDED) {
			return changeset(id, {
				by: "Jin",
				message:
					'낮은 버전이면 시작 전에 알리기\n\n설명 <img src=x onerror="window.ran = 1">',
				age: HOUR,
				state: "passed",
			});
		}
		return changeset(
			id ?? "",
			release
				? { by: "Jin", message: "판", age: DAY + HOUR, state: "passed" }
				: repo[2],
		);
	}
	if (view === "diff") {
		const whole = query.get("path") === "docs/deployment.md";
		const omitted = {
			path: "docs/deployment.md",
			status: "modified",
			diff: whole
				? {
						type: "lines",
						unified: "@@ -5 +5 @@\n-old version\n+new version\n",
					}
				: { type: "omitted" },
			added: 1,
			removed: 1,
		};
		return {
			base: address(1),
			diffs: whole
				? [omitted]
				: [
						{
							path: "src/database.rs",
							status: "modified",
							diff: { type: "lines", unified: UNIFIED },
							added: 2,
							removed: 1,
						},
						omitted,
						{
							path: "logo.png",
							status: "added",
							diff: { type: "binary" },
							added: null,
							removed: null,
						},
					],
		};
	}
	if (view === "tree") {
		const folder = query.get("path") ?? "";
		return { entries: answers.code ? codeTree(folder) : tree(folder) };
	}
	if (view === "blame") {
		return {
			type: "lines",
			lines: CODE.split("\n").map((_, at) => {
				const run = RUNS.findLast(([first]) => first <= at + 1);
				const id = address(run?.[1] ?? 300);
				return {
					changeset: id,
					author: "https://login.test sam",
					timestamp: changeset(id, BLAMED[id] as Change).timestamp,
				};
			}),
		};
	}
	if (view === "files") {
		return { files: ROOT.map(([file]) => ({ path: file })) };
	}
	return undefined;
}

function codeTree(path: string) {
	return (CODE_TREE[path] ?? []).map(([name, kind]) => ({
		name,
		kind,
		last: null,
	}));
}

function tree(path: string) {
	const entry = ([file, kind, message, age]: (typeof ROOT)[number]) => ({
		name: file,
		kind,
		last: {
			author: "https://login.test sam",
			actor: null,
			timestamp: Math.floor(Date.now() / 1000) - age,
			message,
		},
	});
	if (path === "") {
		return ROOT.map(entry);
	}
	if (path === "docs") {
		return [
			entry(["void", "folder", "빈 폴더", HOUR]),
			entry(["big", "folder", "파일 많은 폴더", HOUR]),
		];
	}
	if (path === "docs/big") {
		return Array.from({ length: 5000 }, (_, at) =>
			entry([`file-${at}.rs`, "regular", "변경", HOUR]),
		);
	}
	return [];
}
