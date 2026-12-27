import { useEffect, useState } from "react";

import { ApiError } from "./api";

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

/** How long after a read the next one of a value still changing starts, in milliseconds. */
const AGAIN = 5_000;

/** Calls `run` once, `AGAIN` after the screen is or comes to be visible; what it answers
 * takes that back. */
function whenSeen(run: () => void): () => void {
	let timer: ReturnType<typeof setTimeout> | undefined;
	const stop = () => {
		clearTimeout(timer);
		document.removeEventListener("visibilitychange", arm);
	};
	const arm = () => {
		clearTimeout(timer);
		if (document.visibilityState === "visible") {
			timer = setTimeout(() => {
				stop();
				run();
			}, AGAIN);
		}
	};
	document.addEventListener("visibilitychange", arm);
	arm();
	return stop;
}

/** What `load` answers, read again when `key` changes. What `key` last read is shown at once
 * while it is read again, so `key` names what `load` reads and no other value's type.
 *
 * While `changing` holds of what was read, it is read again every few seconds the screen is
 * visible; a later read the server fails, rather than refuses, keeps what was read. */
export function useLoad<T>(
	key: string,
	load: () => Promise<T>,
	changing?: (value: T) => boolean,
	/** Counts the changes made to what `key` names: a new count reads it again. */
	version = 0,
): Loaded<T> {
	const [state, setState] = useState(() => ({ key, loaded: recall<T>(key) }));
	// biome-ignore lint/correctness/useExhaustiveDependencies: `key` names what `load` reads.
	useEffect(() => {
		let current = true;
		let stop: (() => void) | undefined;
		let read = false;
		const go = () => {
			load().then(
				(value) => {
					if (!current) {
						return;
					}
					read = true;
					keep(key, value);
					setState({ key, loaded: { kind: "ready", value } });
					if (changing?.(value)) {
						stop = whenSeen(go);
					}
				},
				(error: unknown) => {
					if (!current) {
						return;
					}
					if (read && !refused(error)) {
						stop = whenSeen(go);
					} else {
						setState({ key, loaded: { kind: "failed", error } });
					}
				},
			);
		};
		go();
		return () => {
			current = false;
			stop?.();
		};
	}, [key, version]);
	return state.key === key ? state.loaded : recall<T>(key);
}

/** Whether the server says the person may not read, or that there is nothing to read. */
function refused(error: unknown): boolean {
	return error instanceof ApiError && [401, 403, 404].includes(error.status);
}
