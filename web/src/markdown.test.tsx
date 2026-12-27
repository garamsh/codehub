import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, test } from "vitest";

import { Markdown } from "./markdown";

const source = { org: "acme", repo: "app", folder: "docs", at: null };

function html(text: string): string {
	return renderToStaticMarkup(<Markdown text={text} source={source} />);
}

describe("Markdown of a repository, which is untrusted", () => {
	test("shows HTML as the characters it is written in", () => {
		for (const text of [
			"<script>alert(1)</script>",
			'<img src=x onerror="alert(1)">',
			'a <a href="javascript:alert(1)">b</a> c',
			"<iframe src=https://evil.test></iframe>",
			"- <svg onload=alert(1)>",
			"| <b>x</b> |\n|---|\n| <script>y</script> |",
		]) {
			const drawn = html(text);
			expect(drawn).not.toMatch(/<(script|img|a|iframe|svg|b)[\s>]/);
			expect(drawn).toContain("&lt;");
		}
	});

	test("fetches no image: it shows the label, linked where the address is http", () => {
		const drawn = html(
			"![tracker](https://evil.test/pixel.png) ![logo](a.png)",
		);
		expect(drawn).not.toContain("<img");
		expect(drawn).toContain(
			'<a href="https://evil.test/pixel.png" rel="noreferrer">tracker</a>',
		);
		expect(drawn).toContain('<a href="/acme/app/files/docs/a.png">logo</a>');
	});

	test("links only http, https and paths of the repository", () => {
		for (const href of [
			"javascript:alert(1)",
			"JaVaScRiPt:alert(1)",
			"java&#115;cript:alert(1)",
			"&#106;avascript:alert(1)",
			"data:text/html,x",
			"vbscript:x",
			"file:///etc/passwd",
			"//evil.test/x",
			"../../../../auth/logout",
			"#heading",
		]) {
			const drawn = html(`[x](${href})`);
			// Nothing to follow but a path of the repository, however the address is spelled.
			for (const [, url] of drawn.matchAll(/href="([^"]*)"/g)) {
				expect(url, href).toMatch(/^\/acme\/app(\/|$)/);
			}
		}
		expect(html("[x](javascript:alert(1))")).toBe("<p>x</p>");
		// The control: what is allowed stays a link.
		expect(html("[x](https://a.test/p)")).toContain('href="https://a.test/p"');
		expect(html("[x](../src/main.rs)")).toContain(
			'href="/acme/app/files/src/main.rs"',
		);
	});

	test("draws headings, lists, code and tables", () => {
		const drawn = html(
			"# T\n\n- a\n\n`<b>` &amp; more\n\n```\n<x>\n```\n\n| h |\n|---|\n| c |",
		);
		expect(drawn).toContain("<h2>T</h2>");
		expect(drawn).toContain("<li>a</li>");
		expect(drawn).toContain("<code>&lt;b&gt;</code> &amp; more");
		expect(drawn).toContain("<pre><code>&lt;x&gt;</code></pre>");
		expect(drawn).toContain("<td>c</td>");
	});
});
