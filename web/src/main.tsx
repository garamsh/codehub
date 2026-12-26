import { StrictMode } from "react";
import { createRoot } from "react-dom/client";

import { App } from "./app";
import { browserLocks } from "./session";
import "./design/tokens.css";
import "./app.css";

const root = document.getElementById("root");
if (root) {
	createRoot(root).render(
		<StrictMode>
			<App
				fetch={(url, init) => fetch(url, init)}
				locks={browserLocks()}
				place={{
					path: location.pathname,
					query: location.search,
					assign: (url) => location.assign(url),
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
