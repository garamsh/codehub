// Moving between the app's screens without loading the page again: the screens stay addresses
// with their own history entries, and what was read stays in memory.

import { parseRoute } from "./route";

/** What a click says about where to open its link. */
export interface Click {
	button: number;
	defaultPrevented: boolean;
	altKey: boolean;
	ctrlKey: boolean;
	metaKey: boolean;
	shiftKey: boolean;
}

/** The address a click on the link to `href` moves the app to, or null where the browser is to
 * follow it: a new tab or window, a download, an address that is no screen, or a place within
 * the page shown. */
export function followed(
	click: Click,
	link: { href: string; target: string; download: boolean },
	here: string,
): URL | null {
	const changed =
		click.altKey || click.ctrlKey || click.metaKey || click.shiftKey;
	if (click.defaultPrevented || click.button !== 0 || changed) {
		return null;
	}
	if (link.download || (link.target !== "" && link.target !== "_self")) {
		return null;
	}
	const from = new URL(here);
	const to = new URL(link.href, from);
	const within =
		to.hash !== "" &&
		to.pathname === from.pathname &&
		to.search === from.search;
	if (to.origin !== from.origin || within) {
		return null;
	}
	return parseRoute(to.pathname, to.search).kind === "missing" ? null : to;
}

/** How far the page and each part of it that scrolls by itself (`data-scroll`) are scrolled. */
export interface Position {
	page: number;
	panes: number[];
}

const TOP: Position = { page: 0, panes: [] };

/** The position a history entry of the app holds, the top where it holds none. */
function positionOf(state: unknown): Position {
	if (typeof state !== "object" || state === null) {
		return TOP;
	}
	const page = "page" in state ? state.page : 0;
	const panes = "panes" in state ? state.panes : [];
	return {
		page: typeof page === "number" ? page : 0,
		panes: Array.isArray(panes)
			? panes.filter((pane) => typeof pane === "number")
			: [],
	};
}

/** Where the window `win` is scrolled to. */
function position(win: Window): Position {
	const panes = win.document.querySelectorAll("[data-scroll]");
	return {
		page: win.scrollY,
		panes: Array.from(panes, (pane) => pane.scrollTop),
	};
}

/** The moves within the app in the window `win`. `go` opens a screen as a link to it does;
 * `moves` names the one listener told of each move, with where to scroll once it is drawn. */
export function navigation(win: Window) {
	let listener: (to: Position) => void = () => {};
	const shown = () => win.location.pathname + win.location.search;
	let last = shown();
	const show = (to: Position) => {
		last = shown();
		listener(to);
	};
	const go = (url: string) => {
		const to = new URL(url, win.location.href);
		if (to.href !== win.location.href) {
			// The entry being left keeps where it was scrolled to, for Back.
			win.history.replaceState(position(win), "");
			win.history.pushState(null, "", to);
		}
		show(TOP);
	};
	return {
		go,
		moves(next: (to: Position) => void): () => void {
			listener = next;
			// The browser would scroll before the screen gone back to is drawn.
			win.history.scrollRestoration = "manual";
			const click = (event: MouseEvent) => {
				const target = event.target;
				const link =
					target instanceof Element ? target.closest("a[href]") : null;
				if (!(link instanceof HTMLAnchorElement)) {
					return;
				}
				const to = followed(
					event,
					{
						href: link.href,
						target: link.target,
						download: link.hasAttribute("download"),
					},
					win.location.href,
				);
				if (to) {
					event.preventDefault();
					go(to.href);
				}
			};
			const back = (event: PopStateEvent) => {
				// A move within the page, to a heading, leaves the screen as it is.
				if (shown() !== last) {
					show(positionOf(event.state));
				}
			};
			win.document.addEventListener("click", click);
			win.addEventListener("popstate", back);
			return () => {
				win.document.removeEventListener("click", click);
				win.removeEventListener("popstate", back);
			};
		},
	};
}
