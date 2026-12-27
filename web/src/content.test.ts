import { describe, expect, test } from "vitest";

import { contentUrl, readText } from "./content";

const answering =
	(body: BodyInit, status = 200) =>
	() =>
		Promise.resolve(new Response(body, { status }));

describe("readText", () => {
	test("is the text of a file within the limit", async () => {
		await expect(readText(answering("가"), "/x", 10)).resolves.toEqual({
			kind: "text",
			text: "가",
		});
	});

	test("says large or binary instead of showing either", async () => {
		await expect(readText(answering("", 413), "/x", 10)).resolves.toEqual({
			kind: "large",
		});
		await expect(readText(answering("abcd"), "/x", 3)).resolves.toEqual({
			kind: "large",
		});
		for (const bytes of [
			[97, 0, 98],
			[0xff, 0xfe],
		]) {
			await expect(
				readText(answering(new Uint8Array(bytes)), "/x", 10),
			).resolves.toEqual({ kind: "binary" });
		}
	});

	test("addresses a file's bytes with its path encoded and its version", () => {
		expect(contentUrl("acme", "app", "a b/c?.md", "sha256:ab")).toBe(
			"/web/content/orgs/acme/repos/app/files/a%20b/c%3F.md?at=sha256%3Aab",
		);
	});
});
