import { Fragment, useEffect, useLayoutEffect, useMemo, useState } from "react";

import type { Api } from "./api";
import { ViewerContext } from "./author";
import { ChangeScreen } from "./change-screen";
import { ChangesScreen } from "./changes-screen";
import { ChecksScreen } from "./checks-screen";
import { organisations, ownIdentity } from "./data";
import { FilesScreen } from "./files-screen";
import { HistoryScreen } from "./history-screen";
import { HomeScreen } from "./home-screen";
import type { Position } from "./navigation";
import { Problem } from "./problem";
import { ProposalScreen } from "./proposal-screen";
import { RepoScreen } from "./repo-screen";
import { parseRoute, type Route, screenKey, screenTitle } from "./route";
import {
	callRole,
	type Fetch,
	type Locks,
	logout,
	readSession,
	refresh,
	refreshDelay,
	type Session,
	signInUrl,
} from "./session";
import { SettingsScreen } from "./settings-screen";
import { TopBar } from "./top-bar";
import { forget, useLoad } from "./use-load";

/** How long to wait before trying a refresh again that the role could not make, in
 * milliseconds. */
const RETRY_WAIT = 10_000;

/** Where the app runs: the page's address, how it leaves for another, and the browser's keys
 * and clipboard. */
export interface Place {
	/** The path and query of the address shown, read at each use. */
	path: string;
	query: string;
	/** The address's `#…`, read at each use. */
	hash: string;
	/** Replaces the address's `#…`, adding no history entry. */
	mark(hash: string): void;
	/** Replaces the address's query, adding no history entry. */
	replace(query: string): void;
	/** Leaves the app for `url`. */
	assign(url: string): void;
	/** Opens a screen of the app at `url`, as a link to it does. */
	go(url: string): void;
	/** Tells `listener` of each move between screens, with where to scroll. */
	moves(listener: (to: Position) => void): () => void;
	scroll(to: Position): void;
	title(text: string): void;
	keys(listener: (event: KeyboardEvent) => void): () => void;
	copy(text: string): Promise<void>;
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
	const [move, setMove] = useState<{ to: Position } | null>(null);

	useEffect(() => place.moves((to) => setMove({ to })), [place]);
	// After the screen moved to is drawn from what is kept.
	useLayoutEffect(() => {
		if (move) {
			place.scroll(move.to);
		}
	}, [move, place]);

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
				// Each address draws its screen anew, as a page load would; what was read is
				// kept, so it shows at once.
				<Fragment key={screenKey(place.path, place.query)}>
					<Screens
						session={state.session}
						fetch={fetch}
						locks={locks}
						place={place}
						onLogout={async () => {
							await logout(locks, fetch);
							forget();
							setState({ kind: "signed-out" });
						}}
					/>
				</Fragment>
			);
	}
}

/** The top bar and the screen the address names. */
function Screens({
	session,
	fetch,
	locks,
	place,
	onLogout,
}: {
	session: Session;
	fetch: Fetch;
	locks: Locks;
	place: Place;
	onLogout: () => void;
}) {
	// Requests with the person's session, which leave for sign-in once the session is gone.
	const [api, content] = useMemo((): [Api, Fetch] => {
		const send: Fetch = async (url, init) => {
			const answer = await callRole(url, init ?? {}, locks, fetch);
			if ([401, 403, 404].includes(answer.status)) {
				forget();
			}
			if (answer.status === 401) {
				place.assign(signInUrl(place.path + place.query));
			}
			return answer;
		};
		return [(path, init) => send(`/web/api/${path}`, init), send];
	}, [fetch, locks, place]);
	const route = parseRoute(place.path, place.query);
	const first = useLoad(`start:${route.kind}`, async () =>
		route.kind === "start" ? ((await organisations(api))[0] ?? null) : null,
	);
	const org =
		"org" in route ? route.org : first.kind === "ready" ? first.value : null;
	const own = useLoad("viewer", () => ownIdentity(api));
	const viewer = useMemo(
		() =>
			own.kind === "ready" ? { author: own.value, name: session.name } : null,
		[own, session.name],
	);
	const title = screenTitle(route, org);
	useEffect(() => place.title(title), [place, title]);
	return (
		<ViewerContext value={viewer}>
			<TopBar
				session={session}
				route={route}
				org={org}
				api={api}
				keys={place.keys}
				onLogout={onLogout}
			/>
			<Screen
				route={route}
				org={org}
				failure={first.kind === "failed" ? first.error : null}
				none={first.kind === "ready" && first.value === null}
				api={api}
				fetch={content}
				place={place}
				permissionsUrl={session.permissionsUrl ?? null}
			/>
		</ViewerContext>
	);
}

/** The screen `route` names. */
function Screen({
	route,
	org,
	failure,
	none,
	api,
	fetch,
	place,
	permissionsUrl,
}: {
	route: Route;
	org: string | null;
	/** Why the organisations of `/` could not be read. */
	failure: unknown;
	/** Whether the person is in no organisation. */
	none: boolean;
	api: Api;
	fetch: Fetch;
	place: Place;
	permissionsUrl: string | null;
}) {
	const now = Math.floor(Date.now() / 1000);
	switch (route.kind) {
		case "start":
		case "org":
			if (org) {
				return (
					<HomeScreen key={org} api={api} org={org} now={now} go={place.go} />
				);
			}
			if (failure) {
				return <Problem error={failure} />;
			}
			return none ? (
				<main className="notice">
					<p>들어갈 수 있는 조직이 없습니다.</p>
				</main>
			) : null;
		case "repo":
			return (
				<RepoScreen
					api={api}
					fetch={fetch}
					org={route.org}
					name={route.repo}
					at={route.at}
					now={now}
					copy={place.copy}
				/>
			);
		case "files":
			return (
				<FilesScreen
					api={api}
					fetch={fetch}
					blame={route.blame}
					copy={place.copy}
					hash={place.hash}
					mark={place.mark}
					org={route.org}
					repo={route.repo}
					path={route.path}
					at={route.at}
					now={now}
				/>
			);
		case "history":
			return (
				<HistoryScreen
					api={api}
					org={route.org}
					repo={route.repo}
					path={route.path}
					at={route.at}
					cursor={route.cursor}
					now={now}
				/>
			);
		case "changes":
			return (
				<ChangesScreen
					api={api}
					org={route.org}
					repo={route.repo}
					merged={route.merged}
					cursor={route.cursor}
					query={place.query}
					replace={place.replace}
					now={now}
				/>
			);
		case "checks":
			return (
				<ChecksScreen
					api={api}
					org={route.org}
					repo={route.repo}
					change={route.change}
					check={route.check}
					cursor={route.cursor}
					copy={place.copy}
				/>
			);
		case "proposal":
			return (
				<ProposalScreen
					api={api}
					org={route.org}
					repo={route.repo}
					name={route.name}
					file={route.file}
					now={now}
				/>
			);
		case "change":
			return (
				<ChangeScreen
					api={api}
					org={route.org}
					repo={route.repo}
					id={route.id}
					file={route.file}
					now={now}
				/>
			);
		case "settings":
			return (
				<SettingsScreen
					api={api}
					org={route.org}
					repo={route.repo}
					hash={place.hash}
					permissionsUrl={permissionsUrl}
					now={now}
				/>
			);
		case "missing":
			return (
				<main className="notice">
					<p>없는 주소입니다.</p>
				</main>
			);
	}
}
