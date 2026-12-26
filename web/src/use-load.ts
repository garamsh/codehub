import { useEffect, useState } from "react";

/** A value being read, read, or not readable. */
export type Loaded<T> =
	| { kind: "loading" }
	| { kind: "ready"; value: T }
	| { kind: "failed"; error: unknown };

/** What `load` answers, read again when `key` changes. */
export function useLoad<T>(key: string, load: () => Promise<T>): Loaded<T> {
	const [state, setState] = useState<{ key: string; loaded: Loaded<T> }>({
		key,
		loaded: { kind: "loading" },
	});
	// biome-ignore lint/correctness/useExhaustiveDependencies: `key` names what `load` reads.
	useEffect(() => {
		let current = true;
		load().then(
			(value) => {
				if (current) {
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
	return state.key === key ? state.loaded : { kind: "loading" };
}
