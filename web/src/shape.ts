// Checking the shape of what the server answers: a body is `unknown` until one of these has
// read it.

/** `value` as an object, or an error naming `what`. */
export function record(value: unknown, what: string): Record<string, unknown> {
	if (typeof value !== "object" || value === null || Array.isArray(value)) {
		throw new Error(`${what} is no object`);
	}
	return value as Record<string, unknown>;
}

/** `value` as a list with `item` read from each, or an error naming `what`. */
export function list<T>(
	value: unknown,
	what: string,
	item: (value: unknown) => T,
): T[] {
	if (!Array.isArray(value)) {
		throw new Error(`${what} is no list`);
	}
	return value.map(item);
}

/** `value` as a string, or an error naming `what`. */
export function text(value: unknown, what: string): string {
	if (typeof value !== "string") {
		throw new Error(`${what} is no string`);
	}
	return value;
}

/** `value` as a string or, where it is null or absent, null. */
export function optionalText(value: unknown, what: string): string | null {
	return value === null || value === undefined ? null : text(value, what);
}

/** `value` as a number or, where it is null or absent, null. */
export function optionalNumber(value: unknown, what: string): number | null {
	if (value === null || value === undefined) {
		return null;
	}
	if (typeof value !== "number") {
		throw new Error(`${what} is no number`);
	}
	return value;
}
