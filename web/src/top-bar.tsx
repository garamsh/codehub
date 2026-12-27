import type { Api } from "./api";
import { organisations, repositories } from "./data";
import { Icon } from "./icons";
import { filePlaces, repoPlaces } from "./places";
import { Popover } from "./popover";
import { orgHref, type Route, repoHref } from "./route";
import { Search } from "./search";
import type { Session } from "./session";
import { useLoad } from "./use-load";

/** The bar over every screen: the mark, where the screen is, the search box, the garam link
 * and the person. */
export function TopBar({
	session,
	route,
	org,
	api,
	keys,
	onLogout,
}: {
	session: Session;
	route: Route;
	/** The organisation shown, which `/` takes from the list. */
	org: string | null;
	api: Api;
	keys: (listener: (event: KeyboardEvent) => void) => () => void;
	onLogout: () => void;
}) {
	const repo = "repo" in route ? route.repo : null;
	const at = "at" in route ? route.at : null;
	const load = async () => {
		if (!org) {
			return [];
		}
		const [repos, files] = await Promise.all([
			repoPlaces(api, org),
			repo ? filePlaces(api, org, repo, at) : [],
		]);
		return [...repos, ...files];
	};
	return (
		<header className={repo ? "top-bar" : "top-bar lined"}>
			<a className="mark" href="/">
				<svg
					width="18"
					height="18"
					viewBox="0 0 24 24"
					fill="none"
					stroke="currentColor"
					strokeWidth="2.4"
					strokeLinecap="round"
					strokeLinejoin="round"
					role="img"
					aria-label="codehub"
				>
					<path d="M8 6l-5 6 5 6M16 6l5 6-5 6" />
				</svg>
			</a>
			{org && repo && (
				<>
					<a className="crumb" href={orgHref(org)}>
						{org}
					</a>
					<span className="slash" aria-hidden="true">
						/
					</span>
					<a className="crumb current" href={repoHref(org, repo)}>
						{repo}
					</a>
					<Popover
						className="switch"
						label="저장소 바꾸기"
						button={<Icon name="chevron" size={13} />}
					>
						<Repos api={api} org={org} />
					</Popover>
				</>
			)}
			{org && !repo && (
				<>
					<a className="crumb current" href={orgHref(org)}>
						{org}
					</a>
					<Popover
						className="switch"
						label="조직 바꾸기"
						button={<Icon name="chevron" size={13} />}
					>
						<Organisations api={api} />
					</Popover>
				</>
			)}
			{org && (
				<Search
					key={`${org}/${repo ?? ""}`}
					className="find top-find"
					placeholder="저장소, 파일 찾기"
					load={load}
					focusKey="/"
					keys={keys}
				>
					<kbd>/</kbd>
				</Search>
			)}
			<div className="end">
				{session.garamUrl && (
					<a
						className="garam"
						href={session.garamUrl}
						aria-label="garam"
						rel="noreferrer"
					>
						<Icon name="external" size={16} />
						<span>garam</span>
					</a>
				)}
				<div className="person">
					<Popover
						className="initial"
						label={session.name}
						button={Array.from(session.name)[0]?.toUpperCase()}
					>
						<div className="name">{session.name}</div>
						<button type="button" onClick={onLogout}>
							로그아웃
						</button>
					</Popover>
				</div>
			</div>
		</header>
	);
}

/** The other organisations, read when the menu opens. */
function Organisations({ api }: { api: Api }) {
	const orgs = useLoad("orgs:", () => organisations(api));
	if (orgs.kind !== "ready") {
		return null;
	}
	return (
		<>
			{orgs.value.map((org) => (
				<a key={org} href={orgHref(org)}>
					{org}
				</a>
			))}
		</>
	);
}

/** The repositories of the organisation, read when the menu opens. */
function Repos({ api, org }: { api: Api; org: string }) {
	const repos = useLoad(`repos:${org}`, () => repositories(api, org));
	if (repos.kind !== "ready") {
		return null;
	}
	return (
		<>
			{repos.value.map((repo) => (
				<a key={repo.name} href={repoHref(org, repo.name)}>
					{repo.name}
				</a>
			))}
		</>
	);
}
