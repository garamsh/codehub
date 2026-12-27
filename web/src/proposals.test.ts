import { describe, expect, test } from "vitest";

import type { Api } from "./api";
import { parsePlanned, parseProposal, proposals } from "./proposals";

const PROPOSAL = {
	name: "one",
	changeset: "sha256:01",
	author: "https://login.test sam",
	actor: null,
	timestamp: 10,
	message: "하나",
	files: 2,
	added: 3,
	removed: 1,
	conflicts: [],
};

describe("parseProposal", () => {
	test("tells conflicts not looked for from none found", () => {
		expect(parseProposal(PROPOSAL).conflicts).toEqual([]);
		expect(
			parseProposal({ ...PROPOSAL, conflicts: null }).conflicts,
		).toBeNull();
	});

	test("keeps what the server withholds as absent", () => {
		const read = parseProposal({
			...PROPOSAL,
			author: null,
			timestamp: null,
			message: null,
			added: null,
			removed: null,
		});
		expect([read.author, read.message, read.added]).toEqual([null, null, null]);
	});
});

test("reads every page of the proposals", async () => {
	const asked: string[] = [];
	const api: Api = async (path) => {
		asked.push(path);
		const last = path.includes("cursor=");
		return Response.json({
			proposals: [{ ...PROPOSAL, name: last ? "two" : "one" }],
			next: last ? null : "a&b",
		});
	};
	const all = await proposals(api, "o", "r");
	expect(all.map((each) => each.name)).toEqual(["one", "two"]);
	expect(asked[1]).toContain("cursor=a%26b");
});

test("refuses an outcome it does not know", () => {
	expect(parsePlanned({ name: "test", outcome: null }).outcome).toBeNull();
	expect(() => parsePlanned({ name: "test", outcome: "maybe" })).toThrow();
});
