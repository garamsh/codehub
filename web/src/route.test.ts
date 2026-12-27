import { describe, expect, test } from "vitest";

import {
	blameHref,
	changeHref,
	changesHref,
	checksHref,
	fileHref,
	historyHref,
	parseRoute,
	proposalHref,
	screenKey,
	screenTitle,
	settingsHref,
} from "./route";

describe("parseRoute", () => {
	test("reads the screens' addresses", () => {
		expect(parseRoute("/", "")).toEqual({ kind: "start" });
		expect(parseRoute("/acme", "")).toEqual({ kind: "org", org: "acme" });
		expect(parseRoute("/acme/app/", "")).toEqual({
			kind: "repo",
			org: "acme",
			repo: "app",
			at: null,
		});
		expect(
			parseRoute("/acme/app/files/src/a%20b.rs", "?at=sha256%3Aab"),
		).toEqual({
			kind: "files",
			org: "acme",
			repo: "app",
			path: "src/a b.rs",
			at: "sha256:ab",
			blame: false,
		});
	});

	test("reads back what it writes", () => {
		const [path, query] = blameHref("acme", "app", "a.rs", "sha256:ab").split(
			"?",
		);
		expect(parseRoute(path ?? "", `?${query}`)).toMatchObject({
			path: "a.rs",
			at: "sha256:ab",
			blame: true,
		});
		const href = fileHref("acme", "app", "a?b/#c.md");
		expect(parseRoute(href, "")).toMatchObject({ path: "a?b/#c.md" });
	});

	test("reads a history's path and a change's file back from their addresses", () => {
		expect(parseRoute(historyHref("acme", "app", ""), "")).toMatchObject({
			kind: "history",
			path: "",
		});
		expect(
			parseRoute(historyHref("acme", "app", "a b/c.rs"), ""),
		).toMatchObject({ kind: "history", path: "a b/c.rs" });
		const href = changeHref("acme", "app", "sha256:ab", "a&b.rs");
		const [path, query] = href.split("?");
		expect(parseRoute(path ?? "", `?${query}`)).toMatchObject({
			kind: "change",
			id: "sha256:ab",
			file: "a&b.rs",
		});
	});

	test("names no screen for the app's own paths or a segment that is not a name", () => {
		for (const path of [
			"/assets",
			"/auth/login",
			"/web/x",
			"/v1/orgs",
			"/acme/app/nothing",
			"/acme/app/files",
			"/acme/app/changes/a/b",
			"/acme/app/files/a%2F..",
			"/acme/app/files/%2e%2e",
			"/%E0%A4%A",
		]) {
			expect(parseRoute(path, ""), path).toEqual({ kind: "missing" });
		}
	});
});

describe("screenTitle", () => {
	test("differs with the screen, the path and the changeset", () => {
		const titles = [
			["/garam", ""],
			["/garam/codehub", ""],
			["/garam/codehub", "?at=0123456789"],
			["/garam/codehub/files/src", ""],
			["/garam/codehub/history", ""],
			["/garam/codehub/history/src", ""],
			["/garam/codehub/changes/sha256%3A0123456789", ""],
			["/garam/codehub/nothing", ""],
		].map(([path, query]) =>
			screenTitle(parseRoute(path ?? "", query ?? ""), "garam"),
		);
		expect(titles).toEqual([
			"garam · codehub",
			"garam/codehub · codehub",
			"garam/codehub @ 0123456 · codehub",
			"src · garam/codehub · codehub",
			"기록 · garam/codehub · codehub",
			"기록 · src · garam/codehub · codehub",
			"변경 0123456 · garam/codehub · codehub",
			"없는 주소 · codehub",
		]);
	});
});

test("leads to the list of changes and to one proposal", () => {
	const read = (href: string) => {
		const url = new URL(href, "https://codehub.test");
		return parseRoute(url.pathname, url.search);
	};
	expect(read(changesHref("acme", "app"))).toMatchObject({
		kind: "changes",
		merged: false,
	});
	expect(read(changesHref("acme", "app", true, "a&b"))).toMatchObject({
		kind: "changes",
		merged: true,
		cursor: "a&b",
	});
	expect(read(proposalHref("acme", "app", "fix/it now", "a b"))).toEqual({
		kind: "proposal",
		org: "acme",
		repo: "app",
		name: "fix/it now",
		file: "a b",
	});
});

test("keeps a list's screen while its search and order change", () => {
	const key = (query: string) => screenKey("/acme/app/changes", query);
	expect(key("?q=a&by=b&sort=old")).toBe(key(""));
	expect(key("?state=merged")).not.toBe(key(""));
});

test("leads to a change's checks and one check of them", () => {
	const href = checksHref("acme", "app", {
		change: "sha256:ab",
		check: "crates:db test",
		cursor: "a&b",
	});
	const [path = "", query = ""] = href.split("?");
	expect(parseRoute(path, `?${query}`)).toEqual({
		kind: "checks",
		org: "acme",
		repo: "app",
		change: "sha256:ab",
		check: "crates:db test",
		cursor: "a&b",
	});
	expect(checksHref("acme", "app")).toBe("/acme/app/checks");
	// The list stays drawn as the change and check shown beside it move.
	expect(screenKey(path, `?${query}`)).toBe(screenKey(path, "?cursor=a%26b"));
	expect(screenTitle(parseRoute(path, `?${query}`), null)).toBe(
		"검사 ab · acme/app · codehub",
	);
});

test("reads and writes the settings' address, a section's in its hash", () => {
	expect(parseRoute("/o/r/settings", "")).toEqual({
		kind: "settings",
		org: "o",
		repo: "r",
	});
	expect(parseRoute("/o/r/settings/x", "").kind).toBe("missing");
	expect(settingsHref("o", "r", "secrets")).toBe("/o/r/settings#secrets");
	expect(screenTitle(parseRoute("/o/r/settings", ""), "o")).toBe(
		"설정 · o/r · codehub",
	);
});
