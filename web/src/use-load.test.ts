import { afterEach, describe, expect, it } from "vitest";

import { forget, keep, recall } from "./use-load";

afterEach(forget);

describe("what is kept", () => {
	it("is shown until it is forgotten", () => {
		keep("a", 1);
		expect(recall("a")).toEqual({ kind: "ready", value: 1 });
		forget();
		expect(recall("a")).toEqual({ kind: "loading" });
	});

	it("drops the oldest beyond 200 values", () => {
		for (let n = 0; n <= 200; n++) {
			keep(String(n), n);
		}
		expect(recall("0")).toEqual({ kind: "loading" });
		expect(recall("1")).toEqual({ kind: "ready", value: 1 });
	});
});
