// A file's bytes, from the web role's `/web/content/` (ADR 0127).

import { atQuery, encodePath } from "./route";
import type { Fetch } from "./session";

/** The largest README drawn as Markdown, in bytes. */
export const README_LIMIT = 256 * 1024;

/** The largest file whose lines are shown, in bytes: what `/web/content/` answers. */
export const FILE_LIMIT = 2 * 1024 * 1024;

/** A file's text, or why it is not to be shown here. */
export type Content =
	| { kind: "text"; text: string }
	| { kind: "large" }
	| { kind: "binary" }
	| { kind: "failed" };

/** The address of a file's bytes. */
export function contentUrl(
	org: string,
	repo: string,
	path: string,
	at: string | null,
): string {
	return `/web/content/orgs/${encodeURIComponent(org)}/repos/${encodeURIComponent(repo)}/files/${encodePath(path)}${atQuery(at)}`;
}

/** The text of a file of at most `limit` bytes. */
export async function readText(
	fetch: Fetch,
	url: string,
	limit: number,
): Promise<Content> {
	const answer = await fetch(url);
	if (answer.status === 413) {
		return { kind: "large" };
	}
	if (!answer.ok) {
		return { kind: "failed" };
	}
	const bytes = new Uint8Array(await answer.arrayBuffer());
	if (bytes.length > limit) {
		return { kind: "large" };
	}
	if (bytes.includes(0)) {
		return { kind: "binary" };
	}
	try {
		return {
			kind: "text",
			text: new TextDecoder("utf-8", { fatal: true }).decode(bytes),
		};
	} catch {
		return { kind: "binary" };
	}
}
