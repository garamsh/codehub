import { expect, type Page } from "@playwright/test";

/** A variable of dev/test.env, which `make e2e-web` exports. */
export function env(name: string): string {
	const value = process.env[name];
	if (!value) {
		throw new Error(`${name} is not set; run the tests with make e2e-web`);
	}
	return value;
}

/** Signs in at Dex's password form as alice, from a page the app sent there. */
export async function signInAtDex(page: Page) {
	await expect(page).toHaveURL(
		new RegExp(`^${env("CODEHUB_TEST_OIDC_ISSUER")}/`),
	);
	await page.locator("#login").fill("alice@example.test");
	await page.locator("#password").fill(env("CODEHUB_TEST_OIDC_PASSWORD_ALICE"));
	await page.locator("#submit-login").click();
}
