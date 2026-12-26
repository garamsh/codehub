import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, test } from "vitest";

import type { Route } from "./route";
import { TopBar } from "./top-bar";

const session = {
	name: "ada lovelace",
	endsAt: 2000,
	expiresAt: 1300,
	garamUrl: "https://garam.test" as string | null,
};

function bar(
	route: Route,
	org: string | null,
	garamUrl = session.garamUrl,
): string {
	return renderToStaticMarkup(
		<TopBar
			session={{ ...session, garamUrl }}
			route={route}
			org={org}
			api={() => Promise.reject(new Error("unused"))}
			keys={() => () => {}}
			onLogout={() => {}}
		/>,
	);
}

describe("TopBar", () => {
	test("shows the organisation, the search box, the garam link and the person", () => {
		const html = bar({ kind: "org", org: "acme" }, "acme");
		expect(html).toContain('href="/acme">acme</a>');
		expect(html).toContain('placeholder="저장소, 파일 찾기"');
		expect(html).toContain('href="https://garam.test"');
		expect(html).toContain('aria-label="ada lovelace"');
		expect(html).toContain(">A</button>");
		expect(html).toContain('class="top-bar lined"');
	});

	test("leads back to the organisation from a repository", () => {
		const html = bar(
			{ kind: "repo", org: "acme", repo: "app", at: null },
			"acme",
		);
		expect(html).toContain('href="/acme">acme</a>');
		expect(html).toContain('href="/acme/app">app</a>');
	});

	test("shows no garam link where the role has none, and no organisation where none is shown", () => {
		const html = bar({ kind: "missing" }, null, null);
		expect(html).not.toContain("garam");
		expect(html).not.toContain('class="crumb');
		expect(html).not.toContain("<input");
		// The control: the bar itself is drawn.
		expect(html).toContain('class="top-bar');
	});
});
