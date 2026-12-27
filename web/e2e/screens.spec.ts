// The screens in a browser, behind the web role and its Content Security Policy, with the
// API's answers given by `fixtures.ts` in place of the server.

import AxeBuilder from "@axe-core/playwright";
import { expect, type Page, test } from "@playwright/test";

import { answerApi, CODE_PATH, LANDED } from "./fixtures";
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
	await open(page, `/${ORG}/codehub/files/docs/big`);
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

test("keeps each repository of the list in one short row", async ({ page }) => {
	await answerApi(page);
	await open(page, `/${ORG}`);
	const row = page.getByRole("main").getByRole("listitem").first();
	await expect(row.locator(".message")).not.toBeEmpty();
	await page.waitForLoadState("networkidle");
	expect((await row.boundingBox())?.height).toBeLessThan(100);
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
	await page.clock.install();
	await answerApi(page);
	let beside = 0;
	page.on("requestfinished", (request) => {
		if (/\/proposals$|changesets\?limit=5$/.test(request.url())) {
			beside += 1;
		}
	});
	await open(page, `/${ORG}`);
	// Each row asks for its newest change after the list shows. A request the screen sends
	// once the answers are 401 signs it out before the click below.
	await expect(
		page.getByRole("main").locator(".repo-row .message"),
	).toHaveCount(6);
	// And for what it adds beside the list. No check still running is read again after this.
	await expect.poll(() => beside).toBe(12);
	await page.clock.pauseAt(Date.now() + 1_000);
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

const FILE = `/${ORG}/codehub/files/${CODE_PATH}`;

test("shows a file's text as text, runs none of it and switches to who changed it", async ({
	page,
}) => {
	await answerApi(page, {
		code: true,
		files: {
			[CODE_PATH]: {
				body: '<script>window.ran = 1</script>\n<img src="x" onerror="window.ran = 1">\n',
			},
		},
	});
	await open(page, FILE);
	const code = page.getByRole("region", { name: "내용" });
	await expect(code).toContainText("<script>window.ran = 1</script>");
	await expect(code.locator("script, img")).toHaveCount(0);
	expect(await page.evaluate(() => "ran" in window)).toBe(false);
	await page.getByRole("link", { name: "수정 이력" }).press("Enter");
	await expect(page).toHaveURL(/\?view=blame$/);
	await expect(code.locator(".who.start").first()).toContainText(
		"파일 놓는 규칙을 한곳에 모으기",
	);
});

test("says why a large or a binary file is not shown", async ({ page }) => {
	await answerApi(page, {
		code: true,
		files: {
			"crates/layout-rule/src/disk.rs": { body: "too large", status: 413 },
			"crates/layout-rule/src/lib.rs": { body: Buffer.from([1, 0, 2]) },
		},
	});
	const src = `/${ORG}/codehub/files/crates/layout-rule/src`;
	await open(page, `${src}/disk.rs`);
	await expect(page.getByText("파일이 커서 보여 주지 않습니다.")).toBeVisible();
	await expect(page.getByRole("button", { name: "내려받기" })).toBeVisible();
	await expect(page.getByRole("link", { name: "수정 이력" })).toHaveCount(0);
	await page.goto(`${src}/lib.rs`);
	await expect(page.getByText("글이 아닌 파일입니다.")).toBeVisible();
	await expect(page.getByRole("link", { name: "내려받기" })).toHaveAttribute(
		"download",
		"lib.rs",
	);
});

test("opens a file of 10000 lines and scrolls to its end", async ({ page }) => {
	await answerApi(page, {
		code: true,
		files: {
			[CODE_PATH]: {
				body: Array.from(
					{ length: 10_000 },
					(_, at) =>
						`pub const LINE_${at}: usize = ${at}; // ${"x".repeat(60)}`,
				).join("\n"),
			},
		},
	});
	await open(page, FILE);
	await expect(page.getByText("10000줄")).toBeVisible({ timeout: 5000 });
	await page.getByRole("region", { name: "내용" }).focus();
	await page.keyboard.press("End");
	await expect(page.getByText("LINE_9999")).toBeInViewport();
});

test("passes the accessibility check on a file and overflows at no width", async ({
	page,
}) => {
	await answerApi(page, { code: true });
	await open(page, FILE);
	for (const width of [1920, 390]) {
		await page.setViewportSize({ width, height: 900 });
		for (const path of [FILE, `${FILE}?view=blame`]) {
			await page.goto(path);
			await page.waitForLoadState("networkidle");
			await expect(page.getByRole("region", { name: "내용" })).toBeVisible();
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

test("keeps the selected lines in the address and comes back to them", async ({
	page,
}) => {
	const text = Array.from({ length: 400 }, (_, at) => `// ${at + 1}`).join(
		"\n",
	);
	await answerApi(page, {
		code: true,
		files: { [CODE_PATH]: { body: text } },
	});
	let reads = 0;
	page.on("request", (request) => {
		if (request.url().includes("/web/content/")) {
			reads += 1;
		}
	});
	await open(page, FILE);
	const code = page.getByRole("region", { name: "내용" });
	const entries = await page.evaluate(() => history.length);
	const line = (at: number) =>
		code.getByRole("link", { name: `${at}`, exact: true });
	await line(200).click();
	await line(202).click({ modifiers: ["Shift"] });
	await expect(page).toHaveURL(/#L200-L202$/);
	await expect(code.locator("li.selected")).toHaveCount(3);
	expect(await page.evaluate(() => history.length)).toBe(entries);

	// The other view keeps the lines and asks for the text no more.
	const read = reads;
	await page.getByRole("link", { name: "수정 이력" }).click();
	await expect(page).toHaveURL(/\?view=blame#L200-L202$/);
	await expect(code.locator("li.selected")).toHaveCount(3);
	expect(reads).toBe(read);

	await page.reload();
	await expect(code.locator("li.selected")).toHaveCount(3);
	await expect(code.locator("li.selected").first()).toBeInViewport();

	// Back to the file: where it was scrolled to, not where the lines are.
	await code.evaluate((box) => {
		box.scrollTop = 40;
	});
	await page
		.getByRole("navigation", { name: "경로" })
		.getByRole("link", { name: "src" })
		.click();
	await expect(code).toHaveCount(0);
	await page.goBack();
	await expect(code.locator("li.selected")).toHaveCount(3);
	await expect.poll(() => code.evaluate((box) => box.scrollTop)).toBe(40);
});

test("lists the changes a page at a time and leads to one", async ({
	page,
}) => {
	await answerApi(page);
	await open(page, `/${ORG}/codehub/history`);
	const changes = page.getByRole("main").getByRole("listitem");
	await expect(changes).toHaveCount(5);
	await expect(page).toHaveTitle("기록 · 가람/codehub · codehub");
	// The viewer's own change bears their name; another's, the subject or the bot's name.
	const own = await page.evaluate(
		async () => (await (await fetch("/auth/session")).json()).name,
	);
	await expect(changes.nth(4)).toContainText(own);
	await expect(changes.nth(0)).toContainText("Jin");
	await page.getByRole("link", { name: "다음" }).press("Enter");
	await expect(page).toHaveURL(/\/history\?cursor=older$/);
	await expect(changes).toHaveCount(1);
	await page.reload();
	await expect(changes).toHaveCount(1);
	await page.goBack();
	await expect(changes).toHaveCount(5);
	await page.goForward();
	await page.getByRole("link", { name: "첫 변경" }).press("Enter");
	await expect(page).toHaveURL(/\/codehub\/changes\/[^/]+$/);
	await expect(page).toHaveTitle(/^변경 .+ · 가람\/codehub · codehub$/);
});

test("shows a change's difference as text, file by file", async ({ page }) => {
	await answerApi(page);
	const change = `/${ORG}/codehub/changes/${encodeURIComponent(LANDED)}`;
	let reads = 0;
	page.on("request", (request) => {
		if (/\/diff(\?|$)/.test(request.url())) {
			reads += 1;
		}
	});
	// Opened by its link.
	await open(page, change);
	const code = page.getByRole("region", { name: "내용" });
	await expect(code).toContainText("<script>window.ran = 1</script>");
	await expect(page.getByRole("complementary")).toContainText("<img src=x");
	await expect(page.getByRole("main").locator("script")).toHaveCount(0);
	await expect(page.getByRole("main").locator("img[src=x]")).toHaveCount(0);
	expect(await page.evaluate(() => "ran" in window)).toBe(false);
	await expect(code.locator("li.add")).toHaveCount(2);
	await expect(code.locator("li.del")).toContainText("const OLD");
	await expect(code).toContainText("97번째 줄부터");
	const read = reads;
	await page.getByRole("link", { name: "deployment.md" }).press("Enter");
	await expect(page).toHaveURL(/\?file=/);
	await expect(code).toContainText("new version");
	await page.goBack();
	await expect(code).toContainText("const OLD");
	await page.goForward();
	await expect(code).toContainText("new version");
	// Only the difference left out of the change's answer is asked for, and only once.
	expect(reads).toBe(read + 1);
	await page.reload();
	await expect(code).toContainText("new version");
	await page.getByRole("link", { name: "logo.png" }).click();
	await expect(code).toContainText("글이 아닌 파일입니다.");
});

test("passes the accessibility check on changes and overflows at no width", async ({
	page,
}) => {
	await answerApi(page);
	await open(page, `/${ORG}/codehub/history`);
	const change = `/${ORG}/codehub/changes/${encodeURIComponent(LANDED)}`;
	for (const width of [1920, 390]) {
		await page.setViewportSize({ width, height: 900 });
		for (const path of [`/${ORG}/codehub/history`, change]) {
			await page.goto(path);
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

test("lists the open changes, searches them in the address and opens one", async ({
	page,
}) => {
	await answerApi(page);
	await open(page, `/${ORG}/codehub/changes`);
	await expect(page).toHaveTitle("변경 · 가람/codehub · codehub");
	const main = page.getByRole("main");
	const rows = main.getByRole("list").first().getByRole("listitem");
	await expect(rows).toHaveCount(2);
	await expect(rows.nth(0)).not.toContainText("겹");
	await expect(rows.nth(1)).toContainText("main과 겹침");
	await expect(main).toContainText("최근에 합친 변경");
	const entries = await page.evaluate(() => history.length);
	await page.getByRole("searchbox", { name: "변경 찾기" }).fill("그림");
	await expect(rows).toHaveCount(1);
	await expect(page).toHaveURL(/\/changes\?q=/);
	expect(await page.evaluate(() => history.length)).toBe(entries);

	await rows
		.getByRole("link", { name: "첫 설치 안내에 그림 더하기" })
		.press("Enter");
	await expect(page).toHaveURL(/\/proposals\/install\/pictures$/);
	await expect(page).toHaveTitle(
		"변경 install/pictures · 가람/codehub · codehub",
	);

	await page.goBack();
	await expect(rows).toHaveCount(1);
	await page.getByRole("link", { name: "합침", exact: true }).press("Enter");
	await expect(page).toHaveURL(/\?state=merged$/);
	await expect(main.getByRole("listitem")).toHaveCount(5);
	await page.reload();
	await expect(main.getByRole("listitem")).toHaveCount(5);
});

test("shows one open change with its difference and the checks it would run", async ({
	page,
}) => {
	await answerApi(page);
	// Opened by its link.
	await open(page, `/${ORG}/codehub/proposals/database-version`);
	const side = page.getByRole("complementary");
	await expect(side.getByRole("listitem")).toHaveText([
		"빌드와 시험약 6분",
		"DB 시험이미 통과",
		"문서 링크알 수 없음",
	]);
	await expect(side).toContainText("<img src=x");
	await expect(page.getByRole("region", { name: "내용" })).toContainText(
		"const OLD",
	);
	await page.getByRole("link", { name: "deployment.md" }).press("Enter");
	await expect(page).toHaveURL(/\/proposals\/database-version\?file=/);
});

test("says that a change's checks cannot be seen where the server plans none", async ({
	page,
}) => {
	await answerApi(page);
	await open(page, `/${ORG}/codehub/proposals/install/pictures`);
	await expect(page.getByRole("complementary")).toContainText(
		"이 변경의 검사는 아직 볼 수 없습니다.",
	);
});

test("passes the accessibility check on open changes and overflows at no width", async ({
	page,
}) => {
	await answerApi(page);
	await open(page, `/${ORG}/codehub/changes`);
	for (const width of [1920, 390]) {
		await page.setViewportSize({ width, height: 900 });
		for (const path of [
			`/${ORG}/codehub/changes`,
			`/${ORG}/codehub/changes?state=merged`,
			`/${ORG}/codehub/proposals/install/pictures`,
		]) {
			await page.goto(path);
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

test("opens a change's checks and what one wrote, each at its address", async ({
	page,
}) => {
	await answerApi(page);
	await open(page, `/${ORG}/codehub/checks`);
	await expect(page).toHaveTitle("검사 · 가람/codehub · codehub");
	const main = page.getByRole("main");
	await expect(main).toContainText("아직 계획 전");
	const landed = page.getByRole("navigation", { name: "합친 순서" });
	await landed.getByRole("link").nth(1).press("Enter");
	await expect(page).toHaveURL(/\/checks\?change=sha256/);
	await expect(main).toContainText("검사 2개가 실패해서");
	await expect(main.locator(".ran li")).toHaveText([
		"빌드통과48초",
		"시험실패48초",
		"느린 시험시간 넘김",
		"문서 링크취소",
		"배포건너뜀",
	]);
	const output = page.getByRole("region", { name: "시험" });
	await expect(output).toContainText("test result: FAILED <img src=x>");
	await main.getByRole("link", { name: /빌드/ }).press("Enter");
	await expect(page).toHaveURL(/&check=/);
	await expect(page.getByRole("region", { name: "빌드" })).toContainText(
		"built",
	);
	await page.goBack();
	await expect(output).toContainText("test result");
	await page.reload();
	await expect(output).toContainText("test result");
	expect(await page.evaluate(() => "ran" in window)).toBe(false);
});

test("reads a running check again while the screen is seen, and not while hidden", async ({
	page,
}) => {
	await page.clock.install();
	await answerApi(page);
	let reads = 0;
	await page.route("**/web/api/**/checks", (route) => {
		reads += 1;
		return route.fulfill({
			json: {
				checks: [
					{
						name: "시험",
						state: reads < 3 ? "running" : "passed",
						output_tail: "",
						started_at: 0,
						ended_at: reads < 3 ? null : 9,
						revert: null,
					},
				],
			},
		});
	});
	await open(page, `/${ORG}/codehub/checks`);
	const row = page.getByRole("main").locator(".ran li");
	await expect(row).toContainText("도는 중");
	const see = (state: string) =>
		page.evaluate((value) => {
			Object.defineProperty(document, "visibilityState", {
				configurable: true,
				get: () => value,
			});
			document.dispatchEvent(new Event("visibilitychange"));
		}, state);
	await see("hidden");
	await page.clock.runFor(30_000);
	expect(reads).toBe(1);
	await see("visible");
	await page.clock.runFor(5_000);
	await expect.poll(() => reads).toBe(2);
	await expect(row).toContainText("도는 중");
	await page.clock.runFor(5_000);
	await expect(row).toContainText("9초");
	await page.clock.runFor(30_000);
	expect(reads).toBe(3);
});

test("passes the accessibility check on checks and overflows at no width", async ({
	page,
}) => {
	await answerApi(page);
	await open(page, `/${ORG}/codehub/checks`);
	for (const width of [1920, 390]) {
		await page.setViewportSize({ width, height: 900 });
		for (const path of [
			`/${ORG}/codehub/checks`,
			`/${ORG}/codehub/checks?change=sha256%3A${"c9".padStart(64, "0")}`,
			`/${ORG}/bare/checks`,
		]) {
			await page.goto(path);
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

test("shows beside the list what waits in the repositories in view", async ({
	page,
}) => {
	await answerApi(page);
	const asked = new Set<string>();
	page.on("request", (request) => {
		const found = /\/repos\/([^/]+)\/refs$/.exec(request.url());
		if (found?.[1]) {
			asked.add(found[1]);
		}
	});
	// Low enough that the last repositories are out of view.
	await page.setViewportSize({ width: 1920, height: 400 });
	await open(page, `/${ORG}`);
	const main = page.getByRole("main");
	await expect(
		main.getByRole("region", { name: "확인할 변경" }).getByRole("link"),
	).toHaveCount(3);
	await expect(main.getByRole("region", { name: "최근 검사" })).toContainText(
		"통과",
	);
	await page.waitForLoadState("networkidle");
	expect([...asked]).toContain("garam");
	expect([...asked]).not.toContain("aurora");
	await main.locator(".repo-row").last().scrollIntoViewIfNeeded();
	await expect.poll(() => asked.has("aurora")).toBe(true);
});

test("says beside a repository where its checks stand, and leads to them", async ({
	page,
}) => {
	await answerApi(page);
	await open(page, `/${ORG}/codehub`);
	await page.getByRole("link", { name: /main 통과/ }).press("Enter");
	await expect(page).toHaveURL(/\/codehub\/checks\?change=sha256/);
});

/** The writes `page` sends, as `<method> <path under the repository or organisation>`, with
 * the body where one is sent. */
function writes(page: Page): string[] {
	const sent: string[] = [];
	page.on("request", (request) => {
		const found = /\/web\/api\/orgs\/[^/]+\/(.*)$/.exec(request.url());
		if (request.method() !== "GET" && found?.[1]) {
			const body = request.postData();
			sent.push(
				`${request.method()} ${decodeURIComponent(found[1])}${body ? ` ${body}` : ""}`,
			);
		}
	});
	return sent;
}

test("gives and takes permissions, asking first before what is hard to take back", async ({
	page,
}) => {
	await answerApi(page);
	await open(page, `/${ORG}/codehub/settings`);
	const sent = writes(page);
	const access = page.getByRole("region", { name: "누가 쓸 수 있나" });
	await expect(access.getByRole("listitem")).toHaveCount(4);

	const jin = access.getByRole("listitem").filter({ hasText: "Jin" });
	await jin.getByRole("button", { name: "합치기" }).press("Enter");
	await jin.getByRole("button", { name: "읽기" }).press("Enter");
	await expect
		.poll(() => sent)
		.toEqual([
			'PUT repos/codehub/grants {"principal":"p2","prefix":"","access":"read"}',
			"DELETE repos/codehub/grants?prefix=&access=write&principal=p2",
		]);

	sent.length = 0;
	await access.getByRole("button", { name: "제품팀 더 보기" }).click();
	await access.getByRole("button", { name: "빼기" }).click();
	const asked = page.getByRole("dialog", { name: "권한 빼기" });
	await expect(asked).toBeVisible();
	await page.keyboard.press("Escape");
	await expect(asked).toHaveCount(0);
	expect(sent).toEqual([]);

	const everyone = page.getByRole("switch", { name: "누구나 읽기" });
	await everyone.press("Enter");
	await expect(page.getByRole("dialog")).toBeVisible();
	expect(sent).toEqual([]);
	await page
		.getByRole("dialog")
		.getByRole("button", { name: "바꾸기" })
		.click();
	await expect.poll(() => sent).toEqual(["PUT repos/codehub/public"]);

	sent.length = 0;
	await access.getByRole("button", { name: "더하기" }).click();
	const adding = page.getByRole("dialog", { name: "권한 더하기" });
	await adding.getByLabel("누구에게").selectOption({ label: "Mina" });
	await adding
		.getByLabel("할 수 있는 일")
		.selectOption({ label: "변경 올리기" });
	await adding.getByRole("button", { name: "더하기" }).click();
	await expect
		.poll(() => sent)
		.toEqual([
			'PUT repos/codehub/grants {"principal":"p4","prefix":"","access":"read"}',
			'PUT repos/codehub/grants {"principal":"p4","prefix":"","access":"propose"}',
		]);
	await expect(page).toHaveURL(/\/codehub\/settings$/);
});

test("sends a secret's value once and keeps it nowhere", async ({ page }) => {
	const value = "s3cret-value-7f1a";
	const logged: string[] = [];
	page.on("console", (message) => logged.push(message.text()));
	await answerApi(page);
	await open(page, `/${ORG}/codehub/settings`);
	const sent = writes(page);
	// The first change is refused with the value quoted back, the second taken.
	let refuse = true;
	await page.route("**/secrets/DEPLOY_KEY", (route) => {
		if (!refuse) {
			return route.fallback();
		}
		refuse = false;
		return route.fulfill({ status: 400, json: { detail: `bad ${value}` } });
	});
	const secrets = page.getByRole("region", { name: "검사에 쓰는 비밀 값" });
	await expect(secrets).toContainText("3일 전에 바꿈");
	await secrets.getByRole("button", { name: "더하기" }).click();
	const dialog = page.getByRole("dialog", { name: "비밀 값 더하기" });
	await dialog.getByLabel("이름").fill("DEPLOY_KEY");
	await dialog.getByLabel("값").fill(`${value}\nsecond line`);
	await dialog.getByRole("button", { name: "더하기" }).click();
	await expect(dialog.getByRole("alert")).toHaveText("받을 수 없는 값입니다.");
	await dialog.getByRole("button", { name: "더하기" }).click();
	await expect(dialog).toHaveCount(0);
	expect(sent).toHaveLength(2);
	expect(sent[1]).toBe(
		`PUT repos/codehub/secrets/DEPLOY_KEY {"value":"${value}\\nsecond line"}`,
	);
	const left = await page.evaluate(() =>
		[
			location.href,
			JSON.stringify(localStorage),
			JSON.stringify(sessionStorage),
			JSON.stringify(history.state),
			document.documentElement.outerHTML,
		].join("\n"),
	);
	expect(left).not.toContain(value);
	expect(logged.join("\n")).not.toContain(value);
});

test("connects and removes a computer", async ({ page }) => {
	await answerApi(page);
	await open(page, `/${ORG}/codehub/settings`);
	const sent = writes(page);
	const computers = page.getByRole("region", { name: "검사를 돌리는 컴퓨터" });
	await expect(computers.getByRole("listitem")).toContainText([
		"2개 도는 중",
		"쉬는 중",
	]);
	await computers.getByRole("button", { name: "연결" }).click();
	const dialog = page.getByRole("dialog", { name: "컴퓨터 연결" });
	await dialog.getByLabel(/SPIFFE/).fill("spiffe://garam.sh/pc");
	await dialog.getByLabel(/라벨/).fill("linux, x86");
	await dialog.getByRole("button", { name: "연결" }).click();
	await expect
		.poll(() => sent)
		.toEqual([
			'POST runners {"spiffe_id":"spiffe://garam.sh/pc","labels":["linux","x86"],"repository":"codehub"}',
		]);

	sent.length = 0;
	await computers.getByRole("button", { name: "사무실 PC 더 보기" }).click();
	await computers.getByRole("button", { name: "빼기" }).click();
	await page.getByRole("dialog").getByRole("button", { name: "빼기" }).click();
	await expect.poll(() => sent).toEqual(["DELETE runners/2"]);
});

test("shows a person who is no admin no member, permission or secret", async ({
	page,
}) => {
	await answerApi(page, { refused: true });
	await open(page, `/${ORG}/codehub/settings`);
	const main = page.getByRole("main");
	await expect(main).toContainText("볼 수 있는 설정이 없습니다.");
	await expect(main.getByRole("button")).toHaveCount(0);
	await expect(main).not.toContainText("REGISTRY_TOKEN");
});

test("shows no permissions where an outside decides them, and asks for none", async ({
	page,
}) => {
	await answerApi(page, { external: true });
	const asked: string[] = [];
	page.on("request", (request) => asked.push(request.url()));
	await open(page, `/${ORG}/codehub/settings`);
	await expect(page.getByRole("main")).toContainText(
		"권한은 외부에서 관리합니다.",
	);
	await expect(
		page.getByRole("region", { name: "검사에 쓰는 비밀 값" }),
	).toBeVisible();
	await expect(page.getByRole("region", { name: "공개" })).toHaveCount(0);
	expect(asked.filter((url) => /\/(grants|members|teams)\b/.test(url))).toEqual(
		[],
	);
});

test("comes back to a settings section by its address, reload and back", async ({
	page,
}) => {
	await answerApi(page);
	await page.setViewportSize({ width: 1280, height: 400 });
	await open(page, `/${ORG}/codehub/settings`);
	const heading = page.getByRole("link", { name: "검사를 돌리는 컴퓨터" });
	await page.getByRole("link", { name: "공개" }).click();
	await expect(page).toHaveURL(/settings#public$/);
	await heading.click();
	await expect(page).toHaveURL(/settings#runners$/);
	await page.goBack();
	await expect(page).toHaveURL(/settings#public$/);
	await page.goForward();
	await page.reload();
	await expect(heading).toBeInViewport();
});

test("passes the accessibility check on settings and overflows at no width", async ({
	page,
}) => {
	await answerApi(page);
	await open(page, `/${ORG}/codehub/settings`);
	for (const width of [1920, 390]) {
		await page.setViewportSize({ width, height: 900 });
		for (const dialog of [false, true]) {
			await page.goto(`/${ORG}/codehub/settings`);
			await page.waitForLoadState("networkidle");
			if (dialog) {
				await page
					.getByRole("region", { name: "검사에 쓰는 비밀 값" })
					.getByRole("button", { name: "더하기" })
					.click();
			}
			const found = await new AxeBuilder({ page }).analyze();
			expect(found.violations, `${width} ${dialog}`).toEqual([]);
			expect(
				await page.evaluate(
					() => document.documentElement.scrollWidth - innerWidth,
				),
				`${width} ${dialog}`,
			).toBeLessThanOrEqual(0);
		}
	}
});
