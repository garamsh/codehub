// The screens in a browser, behind the web role and its Content Security Policy, with the
// API's answers given by `fixtures.ts` in place of the server.

import AxeBuilder from "@axe-core/playwright";
import { expect, type Page, test } from "@playwright/test";

import { answerApi } from "./fixtures";
import { env, signInAtDex } from "./sign-in";

const ORG = encodeURIComponent("가람");

async function open(page: Page, path: string) {
	await page.goto(path);
	await signInAtDex(page);
	await expect(page.getByRole("banner")).toBeVisible();
}

test("runs no script of a README, fetches no image of it and links only where allowed", async ({
	page,
}) => {
	await answerApi(page, {
		readme: [
			"# t",
			"<script>window.ran = 1</script>",
			'<img src="x" onerror="window.ran = 1">',
			"![pixel](https://tracker.invalid/p.png)",
			"[run](javascript:window.ran=1)",
			"[docs](docs/a.md)",
		].join("\n\n"),
	});
	const outside: string[] = [];
	page.on("request", (request) => {
		if (request.url().includes("tracker.invalid")) {
			outside.push(request.url());
		}
	});
	await open(page, `/${ORG}/codehub`);
	const readme = page.getByRole("region", { name: "README" });
	await expect(readme).toContainText("<script>window.ran = 1</script>");
	await expect(readme.locator("script, img")).toHaveCount(0);
	await expect(readme.getByRole("link", { name: "run" })).toHaveCount(0);
	await expect(readme.getByRole("link", { name: "docs" })).toHaveAttribute(
		"href",
		/\/codehub\/files\/docs\/a\.md/,
	);
	expect(await page.evaluate(() => "ran" in window)).toBe(false);
	expect(outside).toEqual([]);
});

test("passes the accessibility check and overflows at no width", async ({
	page,
}) => {
	await answerApi(page);
	await open(page, `/${ORG}`);
	const paths = [
		`/${ORG}`,
		`/${ORG}/codehub`,
		`/${ORG}/bare`,
		`/${ORG}/codehub/files/nothing`,
		"/locked",
	];
	for (const width of [1920, 390]) {
		await page.setViewportSize({ width, height: 900 });
		for (const path of paths) {
			await page.goto(path);
			await expect(page.locator("main")).toBeVisible();
			await page.waitForLoadState("networkidle");
			const found = await new AxeBuilder({ page }).analyze();
			expect(found.violations, `${path} at ${width}`).toEqual([]);
			expect(
				await page.evaluate(
					() => document.documentElement.scrollWidth - innerWidth,
				),
				`${path} at ${width}`,
			).toBeLessThanOrEqual(0);
		}
	}
});

test("shows an empty repository, an empty folder, a missing path and no permission", async ({
	page,
}) => {
	await answerApi(page);
	await open(page, `/${ORG}/bare`);
	await expect(page.getByText("아직 아무것도 없습니다.")).toBeVisible();
	await page.goto(`/${ORG}/codehub/files/docs/void`);
	await expect(page.getByText("빈 폴더입니다.")).toBeVisible();
	await page.goto(`/${ORG}/codehub/files/docs/nothing`);
	await expect(page.getByText("없는 경로입니다.")).toBeVisible();
	await page.goto("/locked");
	await expect(page.getByText("볼 권한이 없습니다.")).toBeVisible();
	await page.goto(`/${ORG}/nothing`);
	await expect(page.getByText("찾는 것이 없습니다.")).toBeVisible();
});

test("lists a folder of 5000 names, reached and used with the keyboard", async ({
	page,
}) => {
	await answerApi(page);
	await open(page, `/${ORG}/codehub/files/big`);
	await expect(page.getByRole("link", { name: "file-4999.rs" })).toHaveCount(
		1,
		{ timeout: 5000 },
	);
	await page.goto(`/${ORG}/codehub`);
	await page.getByRole("link", { name: "Makefile" }).waitFor();
	await page.keyboard.press("/");
	await page.keyboard.type("make");
	// The results, not the folder's own row of the same name.
	await page.locator(".top-find .results a", { hasText: "Makefile" }).waitFor();
	await page.keyboard.press("ArrowDown");
	await page.keyboard.press("Enter");
	await expect(page).toHaveURL(/\/codehub\/files\/Makefile$/);
});

test("moves between screens by their addresses, back and by reload", async ({
	page,
	context,
}) => {
	await answerApi(page);
	await page.setViewportSize({ width: 1280, height: 400 });
	await open(page, `/${ORG}`);
	await page.evaluate(() => Object.assign(window, { loaded: "once" }));
	await page
		.getByRole("main")
		.getByRole("link", { name: "codehub", exact: true })
		.click();
	await expect(page).toHaveURL(/\/codehub$/);
	await expect(page).toHaveTitle("가람/codehub · codehub");
	await expect(page.getByRole("link", { name: "compose.yaml" })).toBeVisible();

	await page.evaluate(() => window.scrollTo(0, 200));
	// Sent to the link where it is, so that it is not scrolled into view first.
	await page
		.getByRole("link", { name: "docs", exact: true })
		.dispatchEvent("click");
	await expect(page).toHaveTitle("docs · 가람/codehub · codehub");
	expect(await page.evaluate(() => scrollY)).toBe(0);

	// Back draws what was read before the server answers again.
	const api = "**/web/api/**";
	const hold = () => {};
	await page.route(api, hold);
	await page.goBack();
	await expect(page.getByRole("link", { name: "compose.yaml" })).toBeVisible();
	expect(await page.evaluate(() => scrollY)).toBe(200);
	expect(await page.evaluate(() => "loaded" in window)).toBe(true);
	await page.unroute(api, hold);

	// A new tab is the browser's, and leaves this one where it is.
	const opened = context.waitForEvent("page");
	await page
		.getByRole("link", { name: "docs", exact: true })
		.click({ modifiers: ["ControlOrMeta"] });
	await (await opened).close();
	await expect(page).toHaveURL(/\/codehub$/);

	await page.goForward();
	await page.reload();
	await expect(page).toHaveURL(/\/codehub\/files\/docs$/);
	await expect(page).toHaveTitle("docs · 가람/codehub · codehub");

	// What the server then refuses is not drawn from memory.
	await page.goBack();
	await expect(page.getByRole("link", { name: "compose.yaml" })).toBeVisible();
	await page.route(api, (route) =>
		route.fulfill({ status: 403, json: { detail: "forbidden" } }),
	);
	await page
		.getByRole("link", { name: "docs", exact: true })
		.dispatchEvent("click");
	await expect(page.getByText("볼 권한이 없습니다.")).toBeVisible();
	await page.route(api, hold);
	await page.goBack();
	await expect(page).toHaveURL(/\/codehub$/);
	await expect(page.getByRole("link", { name: "compose.yaml" })).toHaveCount(0);
});

test("goes to sign in once the session is gone", async ({ page, context }) => {
	await answerApi(page);
	await open(page, `/${ORG}`);
	await expect(page.getByRole("heading", { name: "저장소" })).toBeVisible();
	await context.clearCookies();
	await page.route("**/web/api/**", (route) =>
		route.fulfill({ status: 401, json: { detail: "signed out" } }),
	);
	// The click leaves the page before `click` would settle, so the event is only sent.
	await page
		.getByRole("button", { name: "조직 바꾸기" })
		.dispatchEvent("click");
	await expect(page).toHaveURL(
		new RegExp(`^${env("CODEHUB_TEST_OIDC_ISSUER")}/`),
	);
});
