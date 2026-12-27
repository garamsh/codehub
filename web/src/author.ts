// The one place a person's or a bot's shown name is decided.

import { createContext, useContext } from "react";

import type { By } from "./data";

/** The name to show for who made a change, and the whole text it stands for. */
export interface Name {
	short: string;
	full: string;
	bot: boolean;
}

/** The person looking at the screens: the author text of their own changes, and the name the
 * session gives them. */
export interface Viewer {
	author: string;
	name: string;
}

/** The viewer, null until the server has said who they are. */
export const ViewerContext = createContext<Viewer | null>(null);

/** The name of who made a change, or null where the server names no one. The one place a shown
 * name is chosen. The author text is an identity, `<issuer> <subject>`, followed by
 * ` (bot <subject>)` where a bot acted (ADR 0101); whether one did is the server's `actor`, not
 * read from the text. The viewer's own change shows their name, where the whole identity is
 * theirs and no bot acted. An author text of another form, as an imported commit's, is shown
 * as it is. */
export function authorName(
	{ author, actor }: By,
	viewer: Viewer | null,
): Name | null {
	if (author === null) {
		return null;
	}
	if (!actor && author === viewer?.author) {
		return { short: viewer.name, full: viewer.name, bot: false };
	}
	const subject = actor
		? actor.subject
		: (/^https?:\/\/\S+ (.+)$/s.exec(author)?.[1] ?? author);
	const short = /^grn:.*\/([^/]+)$/.exec(subject)?.[1] ?? subject;
	return { short, full: author, bot: actor !== null };
}

/** `authorName` for the viewer of the screen. */
export function useAuthorName(by: By): Name | null {
	return authorName(by, useContext(ViewerContext));
}
