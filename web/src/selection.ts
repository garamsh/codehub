// The selected lines of a file, as the address's `#L10` and `#L10-L20` name them.

/** The first and last selected line, counted from 1. */
export type Selection = [number, number];

/** The lines `hash` names, or null where it names none. */
export function parseSelection(hash: string): Selection | null {
	const found = /^#L([1-9]\d*)(?:-L([1-9]\d*))?$/.exec(hash);
	if (!found) {
		return null;
	}
	const first = Number(found[1]);
	const last = found[2] === undefined ? first : Number(found[2]);
	return [Math.min(first, last), Math.max(first, last)];
}

/** The `#…` of `selection`, or nothing. */
export function selectionHash(selection: Selection | null): string {
	if (!selection) {
		return "";
	}
	const [first, last] = selection;
	return first === last ? `#L${first}` : `#L${first}-L${last}`;
}

/** The selection a click on `line` leaves: the line alone, or with `extend` the lines from the
 * first one selected to it. */
export function selected(
	current: Selection | null,
	line: number,
	extend: boolean,
): Selection {
	const from = extend && current ? current[0] : line;
	return [Math.min(from, line), Math.max(from, line)];
}
