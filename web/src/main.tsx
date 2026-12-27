import { StrictMode } from "react";
import { createRoot } from "react-dom/client";

import { App } from "./app";
import { navigation } from "./navigation";
import { browserLocks } from "./session";
import "./design/tokens.css";
import "./app.css";

const root = document.getElementById("root");
const screens = navigation(window);
if (root) {
	createRoot(root).render(
		<StrictMode>
			<App
				fetch={(url, init) => fetch(url, init)}
				locks={browserLocks()}
				place={{
					get path() {
						return location.pathname;
					},
					get query() {
						return location.search;
					},
					get hash() {
						return location.hash;
					},
					mark: (hash) =>
						history.replaceState(
							history.state,
							"",
							location.pathname + location.search + hash,
						),
					replace: (query) =>
						history.replaceState(
							history.state,
							"",
							location.pathname + query + location.hash,
						),
					assign: (url) => location.assign(url),
					go: screens.go,
					moves: screens.moves,
					scroll: ({ page, panes }) => {
						window.scrollTo(0, page);
						document.querySelectorAll("[data-scroll]").forEach((pane, at) => {
							pane.scrollTop = panes[at] ?? 0;
						});
					},
					title: (text) => {
						document.title = text;
					},
					keys: (listener) => {
						document.addEventListener("keydown", listener);
						return () => document.removeEventListener("keydown", listener);
					},
					copy: (text) => navigator.clipboard.writeText(text),
				}}
			/>
		</StrictMode>,
	);
}
