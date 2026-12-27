import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, test } from "vitest";

import { authorName } from "./author";
import { AuthorName } from "./author-name";
import { botLayers, Face } from "./face";

const issuer = "https://login.test";

describe("authorName", () => {
	test("is the subject of a person's identity", () => {
		expect(authorName({ author: `${issuer} ada`, actor: null })).toEqual({
			short: "ada",
			full: `${issuer} ada`,
			bot: false,
		});
	});

	test("is the bot's last GRN segment where the server names an actor", () => {
		const author = `${issuer} ada (bot grn:acme/iam/bot/kai)`;
		expect(
			authorName({ author, actor: { subject: "grn:acme/iam/bot/kai" } }),
		).toEqual({ short: "kai", full: author, bot: true });
	});

	test("takes a bot from actor alone, never from the text", () => {
		const author = `${issuer} ada (bot grn:acme/iam/bot/kai)`;
		expect(authorName({ author, actor: null })?.bot).toBe(false);
	});

	test("keeps an imported author text as it is, and names no one for null", () => {
		expect(authorName({ author: "Ada <ada@a.test>", actor: null })?.short).toBe(
			"Ada <ada@a.test>",
		);
		expect(authorName({ author: null, actor: null })).toBe(null);
	});
});

describe("AuthorName", () => {
	test("gives the whole text to the keyboard and to assistive technology", () => {
		const html = renderToStaticMarkup(
			<AuthorName by={{ author: `${issuer} ada`, actor: null }} />,
		);
		expect(html).toContain('tabindex="0"');
		expect(html).toContain(`<span class="full">${issuer} ada</span>`);
		expect(html).toContain('aria-hidden="true">ada</span>');
	});
});

describe("Face", () => {
	test("is one bot head for one bot, chosen by its name", () => {
		const names = Array.from({ length: 40 }, (_, at) => `bot-${at}`);
		const looks = new Set(names.map((name) => botLayers(name).join()));
		expect(looks.size).toBeGreaterThan(5);
		expect(botLayers("kai")).toEqual(botLayers("kai"));
	});

	test("is a person's first letter", () => {
		const html = renderToStaticMarkup(
			<Face by={{ author: `${issuer} ada`, actor: null }} />,
		);
		expect(html).toContain(">A</span>");
		expect(html).not.toContain("<img");
	});
});
