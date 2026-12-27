import { expect, test } from "vitest";

import { about, addPassed } from "./durations";

test("takes a check's time from the newest run of it that passed", () => {
	const found = new Map<string, number>();
	const run = (name: string, state: string, ended: number | null) => ({
		name,
		state,
		started: 100,
		ended,
	});
	addPassed(found, [run("build", "failed", 900), run("docs", "passed", null)]);
	addPassed(found, [run("build", "passed", 460)]);
	addPassed(found, [run("build", "passed", 999), run("docs", "cached", 101)]);
	expect([...found]).toEqual([["build", 360]]);
});

test("words a time in seconds below a minute and in minutes from there", () => {
	expect([about(0.2), about(10), about(60), about(360)]).toEqual([
		"약 1초",
		"약 10초",
		"약 1분",
		"약 6분",
	]);
});
