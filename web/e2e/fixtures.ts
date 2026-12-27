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

/** What a test changes of the answers. */
export interface Answers {
	/** The text of README.md. */
	readme?: string;
}

/** Answers `/web/api/` and `/web/content/` of `page` with the drawings' data. The folders:
 * `void` is empty, `big` holds 5000 files. Organisation `locked` answers 403. */
export async function answerApi(page: Page, answers: Answers = {}) {
	await page.route("**/web/content/**", (route) =>
		route.fulfill({
			contentType: "text/plain; charset=utf-8",
			body: answers.readme ?? README,
		}),
	);
	await page.route("**/web/api/**", (route) => {
		const url = new URL(route.request().url());
		const path = decodeURIComponent(url.pathname.slice("/web/api/".length));
		const answer = body(path, url.searchParams);
		return answer === undefined
			? route.fulfill({ status: 404, json: { detail: "not found" } })
			: route.fulfill(
					answer === null
						? { status: 403, json: { detail: "forbidden" } }
						: { json: answer },
				);
	});
}

/** The body of `path`, null where it is forbidden, undefined where there is nothing. */
function body(path: string, query: URLSearchParams): unknown {
	const [orgs, org, repos, name, what, id, view] = path.split("/");
	if (orgs !== "orgs") {
		return undefined;
	}
	if (org === undefined) {
		return { orgs: [{ name: "가람" }], next: null };
	}
	if (org === "locked") {
		return null;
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
	if (what === undefined) {
		return {
			name,
			description: "사람과 봇이 함께 쓰는 코드 저장소",
			public: false,
		};
	}
	if (what === "refs") {
		return {
			refs: [
				{ name: "main", changeset: address(index + 1) },
				{ name: "release/v0.1.0-dev.6", changeset: address(100) },
			],
		};
	}
	if (what === "changesets" && id === undefined) {
		const people = ["Jin", "Kai", "Mina", "Ian", "박"];
		return {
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
		return changeset(
			id ?? "",
			release
				? { by: "Jin", message: "판", age: DAY + HOUR, state: "passed" }
				: repo[2],
		);
	}
	if (view === "tree") {
		return { entries: tree(query.get("path") ?? "") };
	}
	if (view === "files") {
		return { files: ROOT.map(([file]) => ({ path: file })) };
	}
	return undefined;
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
		return [entry(["void", "folder", "빈 폴더", HOUR])];
	}
	if (path === "big") {
		return Array.from({ length: 5000 }, (_, at) =>
			entry([`file-${at}.rs`, "regular", "변경", HOUR]),
		);
	}
	return [];
}
