import { defineConfig } from "vitest/config";

export default defineConfig({
	build: {
		// Every asset is a file under `assets/`: the role's CSP allows no `data:` URL.
		assetsInlineLimit: 0,
	},
	test: {
		// The browser tests under e2e/ are Playwright's.
		include: ["src/**/*.test.{ts,tsx}"],
	},
});
