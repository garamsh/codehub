// The one place a person's or a bot's shown name is decided.

import type { By } from "./data";

/** The name to show for who made a change, and the whole text it stands for. */
export interface Name {
	short: string;
	full: string;
	bot: boolean;
}

/** The name of who made a change, or null where the server names no one. The author text is an
 * identity, `<issuer> <subject>`, followed by ` (bot <subject>)` where a bot acted (ADR 0101);
 * whether one did is the server's `actor`, not read from the text. An author text of another
 * form, as an imported commit's, is shown as it is. */
export function authorName({ author, actor }: By): Name | null {
	if (author === null) {
		return null;
	}
	const subject = actor
		? actor.subject
		: (/^https?:\/\/\S+ (.+)$/s.exec(author)?.[1] ?? author);
	const short = /^grn:.*\/([^/]+)$/.exec(subject)?.[1] ?? subject;
	return { short, full: author, bot: actor !== null };
}
