import { describe, expect, test } from "vitest";

import { parseSelection, selected, selectionHash } from "./selection";

describe("selected lines", () => {
	test("are read from the address and written to it", () => {
		expect(parseSelection("#L10")).toEqual([10, 10]);
		expect(parseSelection("#L20-L10")).toEqual([10, 20]);
		expect(selectionHash([10, 20])).toBe("#L10-L20");
		expect(selectionHash([10, 10])).toBe("#L10");
		for (const hash of ["", "#L0", "#L1-", "#install"]) {
			expect(parseSelection(hash), hash).toBe(null);
		}
	});

	test("reach from the first selected line with a range click", () => {
		expect(selected([10, 10], 4, true)).toEqual([4, 10]);
		expect(selected([10, 20], 4, false)).toEqual([4, 4]);
		expect(selected(null, 4, true)).toEqual([4, 4]);
	});
});
