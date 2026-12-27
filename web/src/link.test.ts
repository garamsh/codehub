import { describe, expect, test } from "vitest";

import { safeHref } from "./link";

const source = { org: "acme", repo: "app", folder: "docs", at: "sha256:ab" };

describe("safeHref", () => {
	test("resolves a path of the repository from the text's folder, at the version shown", () => {
		expect(safeHref("guide/a b.md#x", source)?.url).toBe(
			"/acme/app/files/docs/guide/a%20b.md?at=sha256%3Aab",
		);
		expect(safeHref("/README.md", source)?.url).toBe(
			"/acme/app/files/README.md?at=sha256%3Aab",
		);
		expect(safeHref("..", source)?.url).toBe("/acme/app?at=sha256%3Aab");
	});

	test("refuses other schemes, other hosts and paths that leave the repository", () => {
		for (const href of [
			"javascript:x",
			"mailto:a@b.test",
			"//evil.test",
			"\\\\evil.test",
			"/\\evil.test",
			"../..",
			"%2e%2e/%2e%2e",
			"a%2fb",
			"a%5cb",
			"%zz",
			"",
			"#top",
		]) {
			expect(safeHref(href, source), href).toBe(null);
		}
	});
});
