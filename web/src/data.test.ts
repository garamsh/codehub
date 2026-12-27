import { describe, expect, test } from "vitest";

import { ApiError } from "./api";
import { parseChangeset, parseEntry, repositories } from "./data";

const changeset = {
	id: "sha256:ab",
	parents: [],
	author: null,
	actor: null,
	timestamp: null,
	message: null,
	checks: { state: "none", reverted: false },
};

describe("the server's answers", () => {
	test("are read where their fields are null for a caller who reads nothing of them", () => {
		expect(parseChangeset(changeset)).toMatchObject({
			author: null,
			timestamp: null,
		});
		expect(
			parseEntry({ name: "a", kind: "folder", last: null }).last,
		).toBeNull();
	});

	test("are refused where a shape is not the one named", () => {
		expect(() => parseChangeset({ ...changeset, author: 1 })).toThrow();
		expect(() =>
			parseChangeset({ ...changeset, checks: { state: "green" } }),
		).toThrow();
		expect(() => parseEntry({ name: "a", kind: "socket" })).toThrow();
		expect(() => parseEntry(null)).toThrow();
	});

	test("are read page by page until none is left", async () => {
		const asked: string[] = [];
		const found = await repositories((path) => {
			asked.push(path);
			const repo = { description: "", public: false, main: null };
			return Promise.resolve(
				Response.json(
					asked.length === 1
						? { repos: [{ ...repo, name: "a" }], next: "a" }
						: { repos: [{ ...repo, name: "b" }], next: null },
				),
			);
		}, "acme");
		expect(found.map((repo) => repo.name)).toEqual(["a", "b"]);
		expect(asked).toEqual([
			"orgs/acme/repos?limit=100",
			"orgs/acme/repos?limit=100&cursor=a",
		]);
	});

	test("carry the status of a refusal", async () => {
		const refused = repositories(
			() => Promise.resolve(Response.json({ detail: "no" }, { status: 403 })),
			"acme",
		);
		await expect(refused).rejects.toEqual(new ApiError(403, "no"));
	});
});
