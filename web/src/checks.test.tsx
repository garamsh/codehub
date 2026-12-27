import { renderToStaticMarkup } from "react-dom/server";
import { expect, test } from "vitest";

import { type Check, checkWords, parseChecks, took } from "./checks";
import { listWords, RunView } from "./checks-screen";
import type { Changeset } from "./data";

const change = (checks: Changeset["checks"]): Changeset => ({
	id: "sha256:01",
	author: null,
	actor: { subject: "jin" },
	timestamp: 1000,
	message: "고치기",
	checks,
});

const check = (over: Partial<Check>): Check => ({
	name: "시험",
	state: "failed",
	output: "",
	started: 0,
	ended: 48,
	revert: null,
	...over,
});

const drawn = (
	checks: Check[],
	reverted = false,
	shown: string | null = null,
) =>
	renderToStaticMarkup(
		<RunView
			change={change({ state: "failed", reverted })}
			checks={{ planned: true, checks }}
			check={shown}
			now={2000}
			changeAddress="/change"
			checkAddress={(name) => `?check=${name}`}
			copy={async () => {}}
		/>,
	);

test("says that a change was reverted", () => {
	const page = drawn([check({ revert: { outcome: "landed" } })], true);
	expect(page).toContain(
		"검사 하나가 실패해서 이 변경을 자동으로 되돌렸습니다.",
	);
});

test("says that the revert conflicted, and on which files", () => {
	const page = drawn([
		check({ revert: { outcome: "conflicted", paths: ["docs/<b>.md"] } }),
	]);
	expect(page).toContain("겹쳐 되돌리지 못했습니다.");
	expect(page).toContain("docs/&lt;b&gt;.md");
	expect(page).not.toContain("자동으로 되돌렸습니다");
});

test("says that the revert failed, and why", () => {
	const page = drawn([
		check({ revert: { outcome: "failed", reason: "no room" } }),
	]);
	expect(page).toContain("되돌리지 못했습니다.");
	expect(page).toContain("no room");
});

test("words each way a check can stand", () => {
	const said = (over: Partial<Check>) => checkWords(check(over), 100).shown;
	expect(said({ state: "skipped", started: null, ended: null })).toBe("건너뜀");
	expect(said({ state: "timed_out" })).toBe("시간 넘김");
	expect(said({ state: "cancelled" })).toBe("취소");
	expect(said({ state: "cached" })).toBe("이미 통과");
	expect(said({ state: "queued", started: null })).toBe("차례를 기다림");
	expect(said({ state: "waiting", started: null })).toBe("앞 검사를 기다림");
	expect(said({ state: "running", started: 52, ended: null })).toBe(
		"도는 중, 48초째",
	);
	expect(checkWords(check({ state: "passed", ended: 112 }), 0)).toEqual({
		shown: "1분 52초",
		said: "통과",
	});
});

test("words how long a check took", () => {
	expect(took(9)).toBe("9초");
	expect(took(60)).toBe("1분");
	expect(took(3720)).toBe("1시간 2분");
});

test("shows what the first check that did not pass wrote, as text", () => {
	const page = drawn([
		check({ name: "빌드", state: "passed", output: "fine" }),
		check({ output: "<img src=x>" }),
	]);
	expect(page).toContain("&lt;img src=x&gt;");
	expect(page).not.toContain("<img src=x>");
	expect(page).not.toContain("fine");
});

test("tells checks not planned yet from none run", () => {
	const none = (body: object) => parseChecks({ checks: [], ...body }).planned;
	expect(none({ planned: false })).toBe(false);
	expect(none({ planned: true })).toBe(true);
	// A server without the field plans as a change lands.
	expect(none({})).toBe(true);
	const page = (planned: boolean, state: "none" | "failed" = "none") =>
		renderToStaticMarkup(
			<RunView
				change={change({ state, reverted: false })}
				checks={{ planned, checks: [] }}
				check={null}
				now={0}
				changeAddress="/change"
				checkAddress={() => ""}
				copy={async () => {}}
			/>,
		);
	expect(page(false)).toContain("아직 계획 전");
	expect(page(true)).toContain("돌린 검사가 없습니다.");
	// The change's state says a check failed that the reader may not be shown.
	expect(page(true, "failed")).toContain("볼 수 있는 검사가 없습니다.");
});

test("words a row of the list", () => {
	const words = (state: Changeset["checks"]["state"], reverted = false) =>
		listWords(change({ state, reverted }), 1125);
	expect(words("running")).toBe("검사 중, 2분째");
	expect(words("failed", true)).toBe("실패, 되돌림");
	expect(words("passed")).toBe("통과, 2분 전");
	expect(words("none")).toBe("검사 없음");
});
