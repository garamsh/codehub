// The app's side of the web role's session (ADR 0127): reading it, refreshing it and signing
// out under one lock shared by the browser's tabs, and calling `/web/api/`.

/** What `GET /auth/session` answers, its times in seconds since the epoch. */
export interface Session {
	/** The name to show for the person signed in. */
	name: string;
	/** When the session ends and the person signs in again. */
	endsAt: number;
	/** When the access token expires, which the app refreshes ahead of. */
	expiresAt: number;
	/** The garam link of the top bar, where the role is given one. */
	garamUrl: string | null;
	/** Where permissions are managed for an installation an outside decides, where the role
	 * is given it. */
	permissionsUrl?: string | null;
}

/** The request function the app calls the role with: `fetch`, or a substitute in the tests. */
export type Fetch = (url: string, init?: RequestInit) => Promise<Response>;

/** The part of the Web Locks API the app takes. */
export interface Locks {
	request<T>(name: string, callback: () => Promise<T>): Promise<T>;
}

/** The lock every tab of the browser refreshes and signs out under. */
export const REFRESH_LOCK = "codehub-refresh";

/** How long before the access token expires the app refreshes at the latest, in seconds. */
const REFRESH_MARGIN = 60;

/** How much earlier than that, at most, chosen at random so that tabs spread out, in seconds. */
const REFRESH_SPREAD = 30;

/** The shortest wait before a refresh, in milliseconds, so that a clock ahead of the server's
 * does not refresh in a loop. */
const SHORTEST_WAIT = 5_000;

/** The longest wait a timer takes, in milliseconds; a longer one fires at once. */
const LONGEST_WAIT = 2_147_483_647;

/** The browser's Web Locks, or, where it has none, a lock that only runs the callback. */
export function browserLocks(): Locks {
	if ("locks" in navigator) {
		return navigator.locks;
	}
	return { request: (_name, callback) => callback() };
}

/** The session the role answers, or null where there is none. */
export async function readSession(fetch: Fetch): Promise<Session | null> {
	const answer = await fetch("/auth/session", {
		headers: { accept: "application/json" },
	});
	if (answer.status === 401) {
		return null;
	}
	if (!answer.ok) {
		throw new Error(`GET /auth/session answered ${answer.status}`);
	}
	return parseSession(await answer.json());
}

/** `value` where it is an address of the web, else null: it becomes a link. */
function webAddress(value: unknown): string | null {
	return typeof value === "string" && /^https?:\/\//i.test(value)
		? value
		: null;
}

/** `body` as a session, or an error naming what is missing. */
function parseSession(body: unknown): Session {
	if (typeof body !== "object" || body === null) {
		throw new Error("GET /auth/session answered no object");
	}
	const { name, ends_at, expires_at, garam_url, permissions_url } =
		body as Record<string, unknown>;
	if (
		typeof name !== "string" ||
		typeof ends_at !== "number" ||
		typeof expires_at !== "number" ||
		!(typeof garam_url === "string" || garam_url === null)
	) {
		throw new Error(
			"GET /auth/session answered no name, ends_at, expires_at or garam_url",
		);
	}
	return {
		name,
		endsAt: ends_at,
		expiresAt: expires_at,
		garamUrl: garam_url,
		permissionsUrl: webAddress(permissions_url),
	};
}

/** Refreshes the session under the lock: true where a session is held afterwards, false where
 * the role signed it out. */
export function refresh(locks: Locks, fetch: Fetch): Promise<boolean> {
	return locks.request(REFRESH_LOCK, async () => {
		const answer = await fetch("/auth/refresh", { method: "POST" });
		if (answer.status === 401) {
			return false;
		}
		if (!answer.ok) {
			throw new Error(`POST /auth/refresh answered ${answer.status}`);
		}
		return true;
	});
}

/** Signs out under the lock, so that a refresh another tab started ends first. */
export function logout(locks: Locks, fetch: Fetch): Promise<void> {
	return locks.request(REFRESH_LOCK, async () => {
		const answer = await fetch("/auth/logout", { method: "POST" });
		if (!answer.ok) {
			throw new Error(`POST /auth/logout answered ${answer.status}`);
		}
	});
}

/** Sends a request to `/web/api/<path>`, as `callRole` does. */
export function callApi(
	path: string,
	init: RequestInit,
	locks: Locks,
	fetch: Fetch,
): Promise<Response> {
	return callRole(`/web/api/${path}`, init, locks, fetch);
}

/** Sends a request to the web role at `url`; on a 401 it refreshes and, where a session is held
 * afterwards, sends it once more. A 401 it answers means the person is signed out. `init`'s
 * body is sent twice, so it is not a stream. */
export async function callRole(
	url: string,
	init: RequestInit,
	locks: Locks,
	fetch: Fetch,
): Promise<Response> {
	const first = await fetch(url, init);
	if (first.status !== 401 || !(await refresh(locks, fetch))) {
		return first;
	}
	return fetch(url, init);
}

/** How long to wait, in milliseconds, before refreshing an access token that expires at
 * `expiresAt`, at `now`, both in seconds: 60 to 90 seconds before it expires, by `random`, a
 * number from 0 to 1, and no longer than a timer can wait. */
export function refreshDelay(
	expiresAt: number,
	now: number,
	random: number,
): number {
	const at = expiresAt - REFRESH_MARGIN - random * REFRESH_SPREAD;
	return Math.min(
		LONGEST_WAIT,
		Math.max(SHORTEST_WAIT, Math.round((at - now) * 1000)),
	);
}

/** Where to sign in so as to come back to `path`, a path with its query. */
export function signInUrl(path: string): string {
	return `/auth/login?return_to=${encodeURIComponent(path)}`;
}
