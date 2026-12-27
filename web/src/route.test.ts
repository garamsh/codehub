import { describe, expect, test } from "vitest";

import { blameHref, fileHref, parseRoute, screenTitle } from "./route";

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

	test("names no screen for the app's own paths or a segment that is not a name", () => {
		for (const path of [
			"/assets",
			"/auth/login",
			"/web/x",
			"/v1/orgs",
			"/acme/app/nothing",
			"/acme/app/files",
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
			["/garam/codehub/nothing", ""],
		].map(([path, query]) =>
			screenTitle(parseRoute(path ?? "", query ?? ""), "garam"),
		);
		expect(titles).toEqual([
			"garam · codehub",
			"garam/codehub · codehub",
			"garam/codehub @ 0123456 · codehub",
			"src · garam/codehub · codehub",
			"없는 주소 · codehub",
		]);
	});
});
