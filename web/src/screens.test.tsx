import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, test } from "vitest";

import { ApiError } from "./api";
import { downloadCommand } from "./download-menu";
import { FolderList } from "./folder-list";
import { createFailure } from "./new-repository";
import { problemText } from "./problem";
import { people } from "./repo-info";
import { matching } from "./search";
import { statusOf } from "./status";

describe("the screens' parts", () => {
	test("show a repository's names and messages as text", () => {
		const html = renderToStaticMarkup(
			<FolderList
				org="acme"
				repo="app"
				path="src"
				at={null}
				now={100}
				entries={[
					{
						name: "<img src=x onerror=alert(1)>",
						kind: "regular",
						last: {
							author: "a",
							actor: null,
							timestamp: 40,
							message: "<script>x</script>\nmore",
						},
					},
				]}
			/>,
		);
		expect(html).not.toMatch(/<(img|script)/);
		expect(html).toContain(
			'href="/acme/app/files/src/%3Cimg%20src%3Dx%20onerror%3Dalert(1)%3E"',
		);
		expect(html).toContain("1분 전");
		expect(html).not.toContain("more");
	});

	test("word a change's checks, and nothing where none apply", () => {
		expect(statusOf({ state: "passed", reverted: false })?.label).toBe("통과");
		expect(statusOf({ state: "passed", reverted: true })?.label).toBe("되돌림");
		expect(statusOf({ state: "none", reverted: false })).toBe(null);
	});

	test("tell no permission from nothing there", () => {
		expect(problemText(new ApiError(403, ""))).toBe("볼 권한이 없습니다.");
		expect(problemText(new ApiError(404, ""))).toBe("찾는 것이 없습니다.");
		expect(problemText(new Error("x"))).toContain("읽지 못했습니다.");
		expect(createFailure(403)).toBe("조직 관리자만 만들 수 있습니다.");
		expect(createFailure(409)).toContain("같은 이름");
	});

	test("find by every word, without regard to case", () => {
		const places = ["src/Main.rs", "docs/main.md"].map((label) => ({
			label,
			href: label,
			icon: "file" as const,
		}));
		expect(matching(places, "main SRC").map((place) => place.label)).toEqual([
			"src/Main.rs",
		]);
		expect(matching(places, "  ")).toEqual([]);
	});

	test("name each person and bot of the recent changes once", () => {
		const bot = { subject: "grn:a/b/bot/kai" };
		expect(
			people([
				{ author: "x ada", actor: null },
				{ author: "x ada (bot grn:a/b/bot/kai)", actor: bot },
				{ author: "y (bot grn:a/b/bot/kai)", actor: bot },
				{ author: "x ada", actor: null },
				{ author: null, actor: null },
			]),
		).toHaveLength(2);
	});

	test("show the ch commands that open a repository", () => {
		expect(downloadCommand("acme", "app")).toBe("ch use acme/app\nch open app");
	});
});
