import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, test } from "vitest";

import { blameChangesets } from "./blame-changesets";
import { CodeLines } from "./code-lines";
import { linesOf } from "./file-view";
import { highlight } from "./highlight";

/** The text of a line's runs. */
const joined = (tokens: { text: string }[]) =>
	tokens.map((token) => token.text).join("");

describe("a file's lines", () => {
	test("are drawn as text, whatever they hold", () => {
		const html = renderToStaticMarkup(
			<CodeLines
				lines={highlight("a.js", [
					'<script>x()</script> // <img src="y">',
					'"<b>"',
				])}
				blamed={null}
				now={0}
				selection={null}
				onSelect={() => {}}
			/>,
		);
		expect(html).not.toMatch(/<(script|img|b)[ >]/);
		expect(html).toContain("&lt;script&gt;");
	});

	test("keep every character when coloured", () => {
		const lines = [
			'pub const A: usize = 4; // "note" 1',
			"/* open",
			"still */ let B = Empty;",
			'let s = "a \\" // b";',
			"#[derive(Clone)]",
		];
		const coloured = highlight("a.rs", lines);
		expect(coloured.map(joined)).toEqual(lines);
		expect(coloured[1]).toEqual([{ kind: "comment", text: "/* open" }]);
		expect(coloured[2]?.[0]).toEqual({ kind: "comment", text: "still */" });
		expect(coloured[3]?.map((token) => token.kind)).toContain("string");
		expect(coloured[3]?.map((token) => token.kind)).not.toContain("comment");
		expect(coloured[4]?.map((token) => token.kind)).not.toContain("comment");
	});

	test("are plain in a file of no known language", () => {
		expect(highlight("README.md", ["# if 1"])).toEqual([
			[{ kind: "plain", text: "# if 1" }],
		]);
	});

	test("end at the last newline", () => {
		expect(linesOf("a\n\nb\n")).toEqual(["a", "", "b"]);
		expect(linesOf("")).toEqual([]);
	});

	test("name each run's change once, with the author for assistive technology", () => {
		const line = { changeset: "one", author: "kim", timestamp: 0 };
		const html = renderToStaticMarkup(
			<CodeLines
				lines={highlight("a.txt", ["x", "y"])}
				blamed={{
					org: "acme",
					repo: "app",
					lines: [line, line],
					changesets: new Map(),
				}}
				now={60}
				selection={null}
				onSelect={() => {}}
			/>,
		);
		expect(html.match(/1분 전/g)).toHaveLength(1);
		expect(html).toContain('<span class="visually-hidden">kim</span>');
	});
});

describe("blame's changesets", () => {
	const change = (id: string) => ({
		id,
		author: "a",
		actor: null,
		timestamp: 0,
		message: id,
		checks: { state: "none", reverted: false },
	});

	test("come from the path's history, the rest one by one", async () => {
		const asked: string[] = [];
		const found = await blameChangesets(
			(path) => {
				asked.push(path);
				if (path.includes("changesets?")) {
					return Promise.resolve(
						Response.json(
							path.includes("cursor=")
								? { changesets: [change("two")], next: null }
								: { changesets: [change("one")], next: "c" },
						),
					);
				}
				return Promise.resolve(
					path.endsWith("/moved")
						? Response.json(change("moved"))
						: Response.json({ detail: "no" }, { status: 404 }),
				);
			},
			"acme",
			"app",
			"head",
			"a b.rs",
			["one", "two", "moved", "hidden", "one"].map((changeset) => ({
				changeset,
				author: "a",
				timestamp: 0,
			})),
		);
		expect([...found.keys()].sort()).toEqual(["moved", "one", "two"]);
		expect(asked).toHaveLength(4);
		expect(asked[0]).toBe(
			"orgs/acme/repos/app/changesets?path=a%20b.rs&limit=100&at=head",
		);
	});
});
