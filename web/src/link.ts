// Where a link of a repository's text may lead: http, https, or a path of the repository.

import { fileHref, repoHref } from "./route";

/** The repository's text a link stands in: its repository, the folder it is in and the version
 * shown. */
export interface Source {
	org: string;
	repo: string;
	folder: string;
	at: string | null;
}

/** The address `href` leads to from `source`, or null where it is not to be a link. */
export function safeHref(
	href: string,
	source: Source,
): { url: string; external: boolean } | null {
	if (/^https?:\/\//i.test(href)) {
		return { url: href, external: true };
	}
	// Any other scheme, a host without one, and the backslashes a browser reads as slashes.
	if (/^[a-z][a-z0-9+.-]*:/i.test(href) || /[\\\t\r\n]/.test(href)) {
		return null;
	}
	if (href.startsWith("//")) {
		return null;
	}
	const path = href.split(/[?#]/)[0] ?? "";
	if (path === "") {
		return null;
	}
	const segments = path.startsWith("/")
		? []
		: source.folder.split("/").filter(Boolean);
	for (const raw of path.split("/")) {
		let segment: string;
		try {
			segment = decodeURIComponent(raw);
		} catch {
			return null;
		}
		if (segment === "" || segment === ".") {
			continue;
		}
		if (segment === "..") {
			if (segments.pop() === undefined) {
				return null;
			}
		} else if (segment.includes("/") || segment.includes("\\")) {
			return null;
		} else {
			segments.push(segment);
		}
	}
	const target = segments.join("/");
	return {
		url: target
			? fileHref(source.org, source.repo, target, source.at)
			: repoHref(source.org, source.repo, source.at),
		external: false,
	};
}
