import { expect, test } from "@playwright/test";

import { env, signInAtDex } from "./sign-in";

test("signs in at the issuer, stays signed in on reload and in a second tab, and signs out", async ({
	page,
	context,
}) => {
	await page.goto("/acme");
	await signInAtDex(page);

	// Back at the path the sign-in started from, with no code or state left in the address.
	await expect(page).toHaveURL(`${env("CODEHUB_TEST_WEB_URL")}/acme`);
	const person = page.getByRole("button", { name: "alice" });
	await expect(person).toBeVisible();
	await expect(page.locator(".top-bar .crumb.current")).toHaveText("acme");
	// The session is the one HttpOnly cookie: nothing of it is readable by the page.
	expect(await page.evaluate(() => document.cookie)).toBe("");
	const cookies = await context.cookies();
	expect(cookies.map((cookie) => cookie.name)).toEqual(["__Host-codehub"]);
	expect(cookies[0]?.httpOnly).toBe(true);

	await page.reload();
	await expect(person).toBeVisible();

	const second = await context.newPage();
	await second.goto("/");
	await expect(second.getByRole("button", { name: "alice" })).toBeVisible();
	await expect(second.getByRole("banner")).toBeVisible();

	await person.click();
	await page.getByRole("button", { name: "로그아웃" }).click();
	await expect(page.getByText("로그아웃했습니다.")).toBeVisible();
	expect(await context.cookies()).toEqual([]);

	// The second tab holds no session either: opening it again sends it to sign in.
	await second.reload();
	await expect(second).toHaveURL(
		new RegExp(`^${env("CODEHUB_TEST_OIDC_ISSUER")}/`),
	);
});
