import { renderToStaticMarkup } from "react-dom/server";
import { expect, test } from "vitest";

import type { Changeset } from "./data";
import { type Around, checkedWords, HomeAside } from "./home-aside";
import { Checked } from "./repo-info";

const change = (
	id: string,
	timestamp: number,
	state: Changeset["checks"]["state"],
	reverted = false,
): Changeset => ({
	id,
	author: null,
	actor: { subject: "jin" },
	timestamp,
	message: `${id} 고치기`,
	checks: { state, reverted },
});

test("words what a change's checks came to", () => {
	expect(checkedWords(change("a", 100, "running"), 300)).toBe("3분째 검사 중");
	expect(checkedWords(change("a", 100, "failed", true), 0)).toBe(
		"실패해서 되돌림",
	);
	expect(checkedWords(change("a", 100, "passed"), 0)).toBe("통과");
});

test("shows the newest three of every repository's, leaving out unchecked ones", () => {
	const around = new Map<string, Partial<Around>>([
		["app", { recent: [change("a", 1, "passed"), change("n", 9, "none")] }],
		["lib", { recent: [3, 4, 5].map((at) => change(`l${at}`, at, "failed")) }],
	]);
	const page = renderToStaticMarkup(
		<HomeAside org="acme" around={around} now={10} />,
	);
	expect(page.indexOf("l5")).toBeLessThan(page.indexOf("l3"));
	expect(page).not.toContain("a 고치기");
	expect(page).not.toContain("n 고치기");
	expect(page).not.toContain("확인할 변경");
});

test("says where main's checks stand and how many run", () => {
	const page = renderToStaticMarkup(
		<Checked
			org="acme"
			repo="app"
			changes={[
				change("r", 9, "running"),
				change("n", 8, "none"),
				change("p", 7, "passed"),
			]}
			now={10}
		/>,
	);
	expect(page).toContain("main 통과");
	expect(page).toContain('href="/acme/app/checks?change=p"');
	expect(page).toContain("1개 검사 중");
});
