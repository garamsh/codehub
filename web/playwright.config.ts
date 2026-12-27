import { defineConfig, devices } from "@playwright/test";

// The browser tests run against a web role that e2e/tests/web.rs of the repository starts, at
// CODEHUB_TEST_WEB_URL; `make e2e-web` runs them.
export default defineConfig({
	testDir: "e2e",
	forbidOnly: true,
	workers: 1,
	reporter: "list",
	use: {
		baseURL: process.env.CODEHUB_TEST_WEB_URL,
	},
	projects: [{ name: "chromium", use: { ...devices["Desktop Chrome"] } }],
});
