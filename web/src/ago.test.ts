import { expect, test } from "vitest";

import { ago } from "./ago";

test("says how long ago in the screens' words", () => {
	const now = 10_000_000;
	expect(ago(now - 30, now)).toBe("방금");
	expect(ago(now + 30, now)).toBe("방금");
	expect(ago(now - 12 * 60, now)).toBe("12분 전");
	expect(ago(now - 2 * 3600, now)).toBe("2시간 전");
	expect(ago(now - 90_000, now)).toBe("어제");
	expect(ago(now - 3 * 86_400, now)).toBe("3일 전");
	expect(ago(0, now)).toMatch(/^19(69|70)\. /);
});
