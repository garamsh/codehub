import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, test } from "vitest";

import { organisationOf, TopBar } from "./top-bar";

const session = {
	name: "ada lovelace",
	endsAt: 2000,
	expiresAt: 1300,
	garamUrl: "https://garam.test" as string | null,
};

describe("organisationOf", () => {
	test("is the organisation a path under /orgs/ names, decoded", () => {
		expect(organisationOf("/orgs/acme/repos/app")).toBe("acme");
		expect(organisationOf("/orgs/%EA%B0%80%EB%9E%8C")).toBe("가람");
	});

	test("is null where the path names none, or not as percent-encoded text", () => {
		expect(organisationOf("/")).toBe(null);
		expect(organisationOf("/orgs/")).toBe(null);
		expect(organisationOf("/repos/acme")).toBe(null);
		expect(organisationOf("/orgs/%E0%A4%A")).toBe(null);
	});
});

describe("TopBar", () => {
	test("shows the organisation, the garam link and the person's initial", () => {
		const html = renderToStaticMarkup(
			<TopBar session={session} organisation="acme" onLogout={() => {}} />,
		);
		expect(html).toContain('<span class="organisation">acme</span>');
		expect(html).toContain('href="https://garam.test"');
		expect(html).toContain('aria-label="ada lovelace"');
		expect(html).toContain(">A</button>");
	});

	test("shows no garam link where the role has none, and no organisation on a path naming none", () => {
		const html = renderToStaticMarkup(
			<TopBar
				session={{ ...session, garamUrl: null }}
				organisation={null}
				onLogout={() => {}}
			/>,
		);
		expect(html).not.toContain("garam");
		expect(html).not.toContain('class="organisation"');
		// The control: the bar itself is drawn.
		expect(html).toContain('class="top-bar"');
	});
});
