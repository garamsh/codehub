import { type ReactNode, useEffect, useRef, useState } from "react";

import { Icon } from "./icons";

/** A place a search leads to. */
export interface Found {
	label: string;
	href: string;
	icon: "repo" | "file";
}

/** The most results a search lists. */
const SHOWN = 20;

/** The places whose label holds every word of `query`, without regard to case. */
export function matching(places: Found[], query: string): Found[] {
	const words = query.toLowerCase().split(/\s+/).filter(Boolean);
	if (words.length === 0) {
		return [];
	}
	return places
		.filter((place) => {
			const label = place.label.toLowerCase();
			return words.every((word) => label.includes(word));
		})
		.slice(0, SHOWN);
}

/** A box that finds among the places `load` answers, read when the box is first used. The
 * arrow keys move between the results, Escape empties the box, and `focusKey` focuses it. */
export function Search({
	className,
	placeholder,
	load,
	focusKey,
	keys,
	children,
}: {
	className: string;
	placeholder: string;
	load: () => Promise<Found[]>;
	focusKey?: string;
	keys?: (listener: (event: KeyboardEvent) => void) => () => void;
	children?: ReactNode;
}) {
	const [query, setQuery] = useState("");
	const [places, setPlaces] = useState<Found[] | null>(null);
	const asked = useRef(false);
	const input = useRef<HTMLInputElement>(null);

	useEffect(() => {
		if (!focusKey || !keys) {
			return;
		}
		return keys((event) => {
			const { target } = event;
			const typing =
				target !== null &&
				"tagName" in target &&
				/^(INPUT|TEXTAREA)$/.test(String(target.tagName));
			if (event.key === focusKey && !typing) {
				event.preventDefault();
				input.current?.focus();
			}
		});
	}, [focusKey, keys]);

	const read = () => {
		if (!asked.current) {
			asked.current = true;
			load().then(setPlaces, () => {
				asked.current = false;
			});
		}
	};
	const found = matching(places ?? [], query);

	return (
		// biome-ignore lint/a11y/noStaticElementInteractions: it only hears its own controls' keys and focus.
		<div
			className={className}
			onKeyDown={(event) => {
				const items = [
					input.current,
					...event.currentTarget.querySelectorAll("a"),
				];
				const at = items.findIndex((item) => item === event.target);
				if (event.key === "ArrowDown" || event.key === "ArrowUp") {
					event.preventDefault();
					items[at + (event.key === "ArrowDown" ? 1 : -1)]?.focus();
				} else if (event.key === "Escape") {
					setQuery("");
					input.current?.focus();
				}
			}}
			onBlur={(event) => {
				if (!event.currentTarget.contains(event.relatedTarget)) {
					setQuery("");
				}
			}}
		>
			<label className="field">
				<Icon name="search" size={15} />
				<input
					ref={input}
					type="search"
					placeholder={placeholder}
					aria-label={placeholder}
					value={query}
					onFocus={read}
					onChange={(event) => setQuery(event.target.value)}
				/>
				{children}
			</label>
			{query.trim() && places && (
				<ul className="menu results">
					{found.map((place) => (
						<li key={place.href}>
							<a href={place.href}>
								<Icon name={place.icon} size={15} />
								{place.label}
							</a>
						</li>
					))}
					{found.length === 0 && <li className="none">없습니다.</li>}
				</ul>
			)}
		</div>
	);
}
