import { describe, expect, test } from "vitest";

import { parseHunks } from "./diff";

describe("a unified difference", () => {
	test("numbers each line on the sides it is on", () => {
		const hunks = parseHunks(
			"--- a\n+++ b\n@@ -3,2 +3,2 @@ fn\n a\n-b\n+c\n\\ No newline at end of file\n@@ -9 +9 @@\n d\n",
		);
		expect(hunks.map((hunk) => hunk.from)).toEqual([3, 9]);
		expect(hunks[0]?.lines).toEqual([
			{ sign: " ", before: 3, after: 3, text: "a" },
			{ sign: "-", before: 4, after: null, text: "b" },
			{ sign: "+", before: null, after: 4, text: "c" },
		]);
	});

	test("starts an added file's hunk at its first new line", () => {
		expect(parseHunks("@@ -0,0 +1 @@\n+a\n")[0]?.from).toBe(1);
	});
});
