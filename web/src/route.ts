// The screens' addresses (#594): reading a path into the screen it names, and writing one.

/** The screen an address names. */
export type Route =
	| { kind: "start" }
	| { kind: "org"; org: string }
	| { kind: "repo"; org: string; repo: string; at: string | null }
	| {
			kind: "files";
			org: string;
			repo: string;
			path: string;
			at: string | null;
			/** Whether a file shows who changed each line. */
			blame: boolean;
	  }
	| {
			kind: "history";
			org: string;
			repo: string;
			/** The folder or file whose changes are listed; empty for the whole repository. */
			path: string;
			at: string | null;
			/** Where the page of the list shown starts, null for the newest. */
			cursor: string | null;
	  }
	| {
			kind: "change";
			org: string;
			repo: string;
			id: string;
			/** The changed file shown, null for the first. */
			file: string | null;
	  }
	| {
			kind: "changes";
			org: string;
			repo: string;
			/** Whether the landed changes are listed in place of the open ones. */
			merged: boolean;
			cursor: string | null;
	  }
	| {
			kind: "proposal";
			org: string;
			repo: string;
			/** The name after `proposal/`. */
			name: string;
			file: string | null;
	  }
	| {
			kind: "checks";
			org: string;
			repo: string;
			/** The changeset whose checks are shown, null for the newest listed. */
			change: string | null;
			/** The check whose output is shown, null for the screen's choice. */
			check: string | null;
			/** Where the page of the list shown starts, null for the newest. */
			cursor: string | null;
	  }
	| { kind: "settings"; org: string; repo: string }
	| { kind: "missing" };

/** First segments that are the app's own paths, which no organisation's screen takes. */
const RESERVED = new Set(["assets", "auth", "web", "v1"]);

/** The screen `path` and `query` name. */
export function parseRoute(path: string, query: string): Route {
	const segments: string[] = [];
	for (const raw of path.split("/")) {
		if (raw === "") {
			continue;
		}
		const segment = decodeSegment(raw);
		if (segment === null) {
			return { kind: "missing" };
		}
		segments.push(segment);
	}
	const parameters = new URLSearchParams(query);
	const at = parameters.get("at");
	const [org, repo, screen, ...rest] = segments;
	if (org === undefined) {
		return { kind: "start" };
	}
	if (RESERVED.has(org)) {
		return { kind: "missing" };
	}
	if (repo === undefined) {
		return { kind: "org", org };
	}
	if (screen === undefined) {
		return { kind: "repo", org, repo, at };
	}
	if (screen === "files" && rest.length > 0) {
		const blame = parameters.get("view") === "blame";
		return { kind: "files", org, repo, path: rest.join("/"), at, blame };
	}
	if (screen === "history") {
		const cursor = parameters.get("cursor");
		return { kind: "history", org, repo, path: rest.join("/"), at, cursor };
	}
	if (screen === "checks" && rest.length === 0) {
		const change = parameters.get("change");
		const check = parameters.get("check");
		const cursor = parameters.get("cursor");
		return { kind: "checks", org, repo, change, check, cursor };
	}
	if (screen === "settings" && rest.length === 0) {
		return { kind: "settings", org, repo };
	}
	if (screen === "changes" && rest.length === 0) {
		const merged = parameters.get("state") === "merged";
		const cursor = parameters.get("cursor");
		return { kind: "changes", org, repo, merged, cursor };
	}
	if (screen === "proposals" && rest.length > 0) {
		const file = parameters.get("file");
		return { kind: "proposal", org, repo, name: rest.join("/"), file };
	}
	const [id] = rest;
	if (screen === "changes" && id !== undefined && rest.length === 1) {
		const file = parameters.get("file");
		return { kind: "change", org, repo, id, file };
	}
	return { kind: "missing" };
}

/** What tells one screen from another: the address without what its screen changes in place,
 * the view of a file, the file of a changeset shown, the search and order of a list, and the
 * change and check the checks screen shows. */
export function screenKey(path: string, query: string): string {
	const parameters = new URLSearchParams(query);
	parameters.delete("view");
	parameters.delete("file");
	parameters.delete("q");
	parameters.delete("by");
	parameters.delete("sort");
	parameters.delete("change");
	parameters.delete("check");
	return `${path}?${parameters}`;
}

/** What the browser names the page of `route`, `org` the organisation `/` shows. */
export function screenTitle(route: Route, org: string | null): string {
	if (route.kind === "missing") {
		return "없는 주소 · codehub";
	}
	if (!("repo" in route)) {
		return org ? `${org} · codehub` : "codehub";
	}
	const at = "at" in route && route.at ? ` @ ${short(route.at)}` : "";
	return `${subject(route)}${route.org}/${route.repo}${at} · codehub`;
}

/** What of its repository a screen shows, before the repository's name. */
function subject(route: Extract<Route, { repo: string }>): string {
	switch (route.kind) {
		case "files":
			return `${route.blame ? "수정 이력 · " : ""}${route.path} · `;
		case "history":
			return route.path ? `기록 · ${route.path} · ` : "기록 · ";
		case "change":
			return `변경 ${short(route.id)} · `;
		case "changes":
			return route.merged ? "합친 변경 · " : "변경 · ";
		case "proposal":
			return `변경 ${route.name} · `;
		case "checks":
			return route.change ? `검사 ${short(route.change)} · ` : "검사 · ";
		case "settings":
			return "설정 · ";
		case "repo":
			return "";
	}
}

/** A changeset's id cut to the part that tells it from others at a glance. */
function short(id: string): string {
	return id.replace(/^sha256:/, "").slice(0, 7);
}

/** A path's segment decoded, or null where it is not percent-encoded text or names no one
 * segment of a repository path. */
function decodeSegment(raw: string): string | null {
	try {
		const segment = decodeURIComponent(raw);
		return segment === "." || segment === ".." || segment.includes("/")
			? null
			: segment;
	} catch {
		return null;
	}
}

/** A repository path with each segment percent-encoded. */
export function encodePath(path: string): string {
	return path.split("/").map(encodeURIComponent).join("/");
}

/** The address of an organisation's repository list. */
export function orgHref(org: string): string {
	return `/${encodeURIComponent(org)}`;
}

/** The address of a repository's screen, at `at` where given. */
export function repoHref(
	org: string,
	repo: string,
	at?: string | null,
): string {
	return `${orgHref(org)}/${encodeURIComponent(repo)}${atQuery(at)}`;
}

/** The address of a file or folder of a repository, at `at` where given. */
export function fileHref(
	org: string,
	repo: string,
	path: string,
	at?: string | null,
): string {
	return `${repoHref(org, repo)}/files/${encodePath(path)}${atQuery(at)}`;
}

/** The address of a file's screen with who changed each line. */
export function blameHref(
	org: string,
	repo: string,
	path: string,
	at?: string | null,
): string {
	const version = at ? `&at=${encodeURIComponent(at)}` : "";
	return `${fileHref(org, repo, path)}?view=blame${version}`;
}

/** The address of the changes of a repository, or of one folder or file of it. */
export function historyHref(
	org: string,
	repo: string,
	path: string,
	at?: string | null,
	cursor?: string,
): string {
	const below = path ? `/${encodePath(path)}` : "";
	const query = new URLSearchParams();
	if (at) {
		query.set("at", at);
	}
	if (cursor) {
		query.set("cursor", cursor);
	}
	const page = query.size > 0 ? `?${query}` : "";
	return `${repoHref(org, repo)}/history${below}${page}`;
}

/** The address of one changeset's screen, showing `file` where given. */
export function changeHref(
	org: string,
	repo: string,
	id: string,
	file?: string,
): string {
	const shown = file ? `?file=${encodeURIComponent(file)}` : "";
	return `${repoHref(org, repo)}/changes/${encodeURIComponent(id)}${shown}`;
}

/** The address of a repository's open changes, or of a page of its landed ones. */
export function changesHref(
	org: string,
	repo: string,
	merged = false,
	cursor?: string,
): string {
	const page = cursor ? `&cursor=${encodeURIComponent(cursor)}` : "";
	const state = merged ? `?state=merged${page}` : "";
	return `${repoHref(org, repo)}/changes${state}`;
}

/** The address of one proposal's screen, showing `file` where given. */
export function proposalHref(
	org: string,
	repo: string,
	name: string,
	file?: string,
): string {
	const shown = file ? `?file=${encodeURIComponent(file)}` : "";
	return `${repoHref(org, repo)}/proposals/${encodePath(name)}${shown}`;
}

/** The address of a repository's checks: the change shown, its check shown and the page of
 * the list, each where given. */
export function checksHref(
	org: string,
	repo: string,
	shown: {
		change?: string;
		check?: string;
		cursor?: string | null;
	} = {},
): string {
	const query = new URLSearchParams();
	for (const name of ["change", "check", "cursor"] as const) {
		const value = shown[name];
		if (value) {
			query.set(name, value);
		}
	}
	const chosen = query.size > 0 ? `?${query}` : "";
	return `${repoHref(org, repo)}/checks${chosen}`;
}

/** The address of a repository's settings, one of its sections' where given. */
export function settingsHref(
	org: string,
	repo: string,
	section?: string,
): string {
	const part = section ? `#${section}` : "";
	return `${repoHref(org, repo)}/settings${part}`;
}

/** `?at=` of `at`, or nothing. */
export function atQuery(at: string | null | undefined): string {
	return at ? `?at=${encodeURIComponent(at)}` : "";
}
