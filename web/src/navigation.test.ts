import { describe, expect, it } from "vitest";

import { followed } from "./navigation";

const HERE = "https://code.example/garam/codehub?at=1";
const plain = {
	button: 0,
	defaultPrevented: false,
	altKey: false,
	ctrlKey: false,
	metaKey: false,
	shiftKey: false,
};
const link = (href: string) => ({ href, target: "", download: false });

describe("followed", () => {
	it("moves to a screen of the app", () => {
		expect(followed(plain, link("/garam/codehub/files/src"), HERE)?.href).toBe(
			"https://code.example/garam/codehub/files/src",
		);
	});

	it("leaves a new tab, a new window and a download to the browser", () => {
		for (const key of ["altKey", "ctrlKey", "metaKey", "shiftKey"]) {
			expect(followed({ ...plain, [key]: true }, link("/garam"), HERE)).toBe(
				null,
			);
		}
		expect(followed({ ...plain, button: 1 }, link("/garam"), HERE)).toBe(null);
		expect(followed(plain, { ...link("/garam"), target: "_blank" }, HERE)).toBe(
			null,
		);
		expect(followed(plain, { ...link("/garam"), download: true }, HERE)).toBe(
			null,
		);
	});

	it("leaves what is no screen to the browser", () => {
		for (const href of [
			"https://elsewhere.example/garam",
			"/auth/login?return_to=%2F",
			"/web/content/a",
			"#heading",
			"?at=1#heading",
		]) {
			expect(followed(plain, link(href), HERE), href).toBe(null);
		}
	});
});
