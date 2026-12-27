import { useEffect, useState } from "react";

/** A value being read, read, or not readable. */
export type Loaded<T> =
	| { kind: "loading" }
	| { kind: "ready"; value: T }
	| { kind: "failed"; error: unknown };

/** The most values kept for a screen opened again. */
const KEPT = 200;

/** What was last read by key, in memory alone. */
const kept = new Map<string, unknown>();

/** Keeps `value` as what `key` reads, dropping the oldest beyond the bound. */
export function keep(key: string, value: unknown): void {
	kept.delete(key);
	kept.set(key, value);
	for (const oldest of kept.keys()) {
		if (kept.size <= KEPT) {
			break;
		}
		kept.delete(oldest);
	}
}

/** Drops everything kept: the person signed out, or the server refused a read. */
export function forget(): void {
	kept.clear();
}

/** What is kept for `key`, as a value already read. */
export function recall<T>(key: string): Loaded<T> {
	return kept.has(key)
		? { kind: "ready", value: kept.get(key) as T }
		: { kind: "loading" };
}

/** What `load` answers, read again when `key` changes. What `key` last read is shown at once
 * while it is read again, so `key` names what `load` reads and no other value's type. */
export function useLoad<T>(key: string, load: () => Promise<T>): Loaded<T> {
	const [state, setState] = useState(() => ({ key, loaded: recall<T>(key) }));
	// biome-ignore lint/correctness/useExhaustiveDependencies: `key` names what `load` reads.
	useEffect(() => {
		let current = true;
		load().then(
			(value) => {
				if (current) {
					keep(key, value);
					setState({ key, loaded: { kind: "ready", value } });
				}
			},
			(error: unknown) => {
				if (current) {
					setState({ key, loaded: { kind: "failed", error } });
				}
			},
		);
		return () => {
			current = false;
		};
	}, [key]);
	return state.key === key ? state.loaded : recall<T>(key);
}
