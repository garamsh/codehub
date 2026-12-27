import { renderToStaticMarkup } from "react-dom/server";
import { expect, test } from "vitest";

import { ApiError } from "./api";
import { Conflicts, chosen, when } from "./changes-screen";
import { planProblem } from "./proposal-screen";
import type { Proposal } from "./proposals";

const proposal = (
	name: string,
	subject: string,
	timestamp: number,
): Proposal => ({
	name,
	changeset: "sha256:01",
	author: null,
	actor: { subject },
	timestamp,
	message: `${name} 고치기\n\n설명`,
	files: 1,
	added: null,
	removed: null,
	conflicts: [],
});

test("searches titles, keeps one author and orders by time", () => {
	const all = [
		proposal("a", "one", 1),
		proposal("b", "two", 3),
		proposal("c", "one", 2),
	];
	const names = (query: string) =>
		chosen(all, new URLSearchParams(query)).map((each) => each.name);
	expect(names("")).toEqual(["b", "c", "a"]);
	expect(names("sort=old")).toEqual(["a", "c", "b"]);
	expect(names("by=one")).toEqual(["c", "a"]);
	expect(names("q=C+%EA%B3%A0")).toEqual(["c"]);
	expect(names("q=설명")).toEqual([]);
});

test("never says that a change can be landed", () => {
	const shown = (conflicts: string[] | null) =>
		renderToStaticMarkup(<Conflicts conflicts={conflicts} />);
	expect(shown([])).toBe("");
	expect(shown(null)).toContain("겹침 확인 안 함");
	expect(shown(["a"])).toContain("main과 겹침");
});

test("words when a change was put forward", () => {
	expect(when(100, 1300, "올림")).toBe("20분 전에 올림");
	expect(when(100, 110, "올림")).toBe("방금 올림");
});

test("says why the server planned no check", () => {
	const said = (status: number) => planProblem(new ApiError(status, ""));
	expect(said(409)).toContain("main과 겹쳐");
	expect(said(422)).toBe("검사 설정을 읽지 못했습니다.");
	expect(said(404)).toBe("이 변경의 검사는 아직 볼 수 없습니다.");
	expect(said(403)).toBe("볼 권한이 없습니다.");
});
