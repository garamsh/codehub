import { describe, expect, test } from "vitest";

import {
	callApi,
	type Fetch,
	type Locks,
	logout,
	REFRESH_LOCK,
	readSession,
	refresh,
	refreshDelay,
	signInUrl,
} from "./session";

/** Locks that run the callbacks under one name one after another, as the Web Locks API does. */
function queuedLocks(): Locks {
	const tails = new Map<string, Promise<unknown>>();
	return {
		request(name, callback) {
			const run = (tails.get(name) ?? Promise.resolve()).then(callback);
			tails.set(
				name,
				run.catch(() => undefined),
			);
			return run;
		},
	};
}

/** A role that answers each request with the answer its path is given, and records what was
 * sent; an answer held back is sent when `release` is called. */
function role(answers: Record<string, () => Response>) {
	const sent: string[] = [];
	const held: Array<() => void> = [];
	let holding = false;
	const fetch: Fetch = (url, init) => {
		sent.push(`${init?.method ?? "GET"} ${url}`);
		const answer = answers[url];
		if (!answer) {
			throw new Error(`no answer for ${url}`);
		}
		if (!holding) {
			return Promise.resolve(answer());
		}
		return new Promise((resolve) => held.push(() => resolve(answer())));
	};
	return {
		fetch,
		sent,
		hold: () => {
			holding = true;
		},
		release: () => {
			holding = false;
			for (const send of held.splice(0)) {
				send();
			}
		},
	};
}

const status = (code: number) => () => new Response(null, { status: code });

/** Lets every promise that can settle settle. */
const settled = () => new Promise((resolve) => setTimeout(resolve, 0));

describe("readSession", () => {
	test("reads the name, the session's end, the access token's expiry and the garam link", async () => {
		const { fetch } = role({
			"/auth/session": () =>
				Response.json({
					name: "Ada",
					ends_at: 2000,
					expires_at: 1300,
					garam_url: null,
				}),
		});
		expect(await readSession(fetch)).toEqual({
			name: "Ada",
			endsAt: 2000,
			expiresAt: 1300,
			garamUrl: null,
			permissionsUrl: null,
		});
	});

	test("reads where permissions are managed, an address of the web alone", async () => {
		const read = async (permissions_url: unknown) => {
			const { fetch } = role({
				"/auth/session": () =>
					Response.json({
						name: "Ada",
						ends_at: 2000,
						expires_at: 1300,
						garam_url: null,
						permissions_url,
					}),
			});
			return (await readSession(fetch))?.permissionsUrl;
		};
		expect(await read("https://garam.test/p")).toBe("https://garam.test/p");
		expect(await read(null)).toBe(null);
		expect(await read("javascript:alert(1)")).toBe(null);
	});

	test("is null where the role answers 401, and an error on another failure or shape", async () => {
		expect(
			await readSession(role({ "/auth/session": status(401) }).fetch),
		).toBe(null);
		await expect(
			readSession(role({ "/auth/session": status(502) }).fetch),
		).rejects.toThrow("502");
		await expect(
			readSession(
				role({ "/auth/session": () => Response.json({ name: "Ada" }) }).fetch,
			),
		).rejects.toThrow("expires_at");
	});
});

describe("refresh and logout", () => {
	test("refresh is true on 204, false where the role signed the session out, an error otherwise", async () => {
		const locks = queuedLocks();
		expect(
			await refresh(locks, role({ "/auth/refresh": status(204) }).fetch),
		).toBe(true);
		expect(
			await refresh(locks, role({ "/auth/refresh": status(401) }).fetch),
		).toBe(false);
		await expect(
			refresh(locks, role({ "/auth/refresh": status(502) }).fetch),
		).rejects.toThrow("502");
	});

	test("a second refresh is not sent until the first is answered", async () => {
		const locks = queuedLocks();
		const server = role({ "/auth/refresh": status(204) });
		server.hold();
		const first = refresh(locks, server.fetch);
		const second = refresh(locks, server.fetch);
		await settled();
		expect(server.sent).toEqual(["POST /auth/refresh"]);
		server.release();
		await first;
		await settled();
		server.release();
		await second;
		expect(server.sent).toEqual(["POST /auth/refresh", "POST /auth/refresh"]);
	});

	test("signing out waits for a refresh another tab is running, under the same lock", async () => {
		const names: string[] = [];
		const queued = queuedLocks();
		const locks: Locks = {
			request(name, callback) {
				names.push(name);
				return queued.request(name, callback);
			},
		};
		const server = role({
			"/auth/refresh": status(204),
			"/auth/logout": status(204),
		});
		server.hold();
		const refreshing = refresh(locks, server.fetch);
		const signingOut = logout(locks, server.fetch);
		await settled();
		expect(server.sent).toEqual(["POST /auth/refresh"]);
		server.release();
		await refreshing;
		await settled();
		server.release();
		await signingOut;
		expect(server.sent).toEqual(["POST /auth/refresh", "POST /auth/logout"]);
		expect(names).toEqual([REFRESH_LOCK, REFRESH_LOCK]);
	});
});

describe("callApi", () => {
	test("sends a request refused with 401 once more after a refresh", async () => {
		let calls = 0;
		const server = role({
			"/web/api/orgs": () =>
				new Response(null, { status: ++calls === 1 ? 401 : 200 }),
			"/auth/refresh": status(204),
		});
		const answer = await callApi("orgs", {}, queuedLocks(), server.fetch);
		expect(answer.status).toBe(200);
		expect(server.sent).toEqual([
			"GET /web/api/orgs",
			"POST /auth/refresh",
			"GET /web/api/orgs",
		]);
	});

	test("answers the 401 where the refresh signed the session out, and refreshes nothing on success", async () => {
		const signedOut = role({
			"/web/api/orgs": status(401),
			"/auth/refresh": status(401),
		});
		expect(
			(await callApi("orgs", {}, queuedLocks(), signedOut.fetch)).status,
		).toBe(401);
		expect(signedOut.sent).toEqual(["GET /web/api/orgs", "POST /auth/refresh"]);
		const fine = role({ "/web/api/orgs": status(200) });
		expect((await callApi("orgs", {}, queuedLocks(), fine.fetch)).status).toBe(
			200,
		);
		expect(fine.sent).toEqual(["GET /web/api/orgs"]);
	});
});

describe("refreshDelay", () => {
	test("is 60 to 90 seconds before the access token expires", () => {
		expect(refreshDelay(1000, 0, 0)).toBe(940_000);
		expect(refreshDelay(1000, 0, 1)).toBe(910_000);
		expect(refreshDelay(1000, 100, 0.5)).toBe(825_000);
	});

	test("is never longer than a timer can wait", () => {
		expect(refreshDelay(10 ** 10, 0, 0)).toBe(2_147_483_647);
	});

	test("is never shorter than 5 seconds, even past the expiry", () => {
		expect(refreshDelay(1000, 950, 0)).toBe(5_000);
		expect(refreshDelay(1000, 2000, 0)).toBe(5_000);
	});
});

test("signInUrl carries the path back percent-encoded", () => {
	expect(signInUrl("/orgs/a b/repos?x=1&y=2")).toBe(
		"/auth/login?return_to=%2Forgs%2Fa%20b%2Frepos%3Fx%3D1%26y%3D2",
	);
});
