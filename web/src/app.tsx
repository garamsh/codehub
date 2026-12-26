import { useEffect, useState } from "react";

import {
	type Fetch,
	type Locks,
	logout,
	readSession,
	refresh,
	refreshDelay,
	type Session,
	signInUrl,
} from "./session";
import { organisationOf, TopBar } from "./top-bar";

/** How long to wait before trying a refresh again that the role could not make, in
 * milliseconds. */
const RETRY_WAIT = 10_000;

/** Where the app runs: the page's address and how it leaves for another. */
export interface Place {
	path: string;
	query: string;
	assign(url: string): void;
}

type State =
	| { kind: "loading" }
	| { kind: "signed-in"; session: Session }
	| { kind: "signed-out" }
	| { kind: "unavailable" };

/** The screens' shell: it sends a person without a session to sign in, keeps the session
 * refreshed ahead of the access token's expiry, and draws the top bar. */
export function App({
	fetch,
	locks,
	place,
}: {
	fetch: Fetch;
	locks: Locks;
	place: Place;
}) {
	const [state, setState] = useState<State>({ kind: "loading" });

	useEffect(() => {
		readSession(fetch).then(
			(session) => {
				if (session) {
					setState({ kind: "signed-in", session });
				} else {
					place.assign(signInUrl(place.path + place.query));
				}
			},
			() => setState({ kind: "unavailable" }),
		);
	}, [fetch, place]);

	useEffect(() => {
		if (state.kind !== "signed-in") {
			return;
		}
		const renew = async () => {
			try {
				const session = (await refresh(locks, fetch))
					? await readSession(fetch)
					: null;
				if (session) {
					setState({ kind: "signed-in", session });
				} else {
					place.assign(signInUrl(place.path + place.query));
				}
			} catch {
				timer = setTimeout(renew, RETRY_WAIT);
			}
		};
		let timer = setTimeout(
			renew,
			refreshDelay(state.session.expiresAt, Date.now() / 1000, Math.random()),
		);
		return () => clearTimeout(timer);
	}, [state, fetch, locks, place]);

	switch (state.kind) {
		case "loading":
			return null;
		case "unavailable":
			return (
				<main className="notice">
					<p>codehub에 닿지 않습니다. 잠시 뒤 다시 열어 주세요.</p>
				</main>
			);
		case "signed-out":
			return (
				<main className="notice">
					<p>로그아웃했습니다.</p>
					<a href={signInUrl("/")}>다시 로그인</a>
				</main>
			);
		case "signed-in":
			return (
				<TopBar
					session={state.session}
					organisation={organisationOf(place.path)}
					onLogout={async () => {
						await logout(locks, fetch);
						setState({ kind: "signed-out" });
					}}
				/>
			);
	}
}
