import { useEffect, useState } from "react";

import { type Api, ApiError } from "./api";
import { repository } from "./data";
import { Problem, problemText } from "./problem";
import { RepoTabs } from "./repo-tabs";
import { access, computers, secrets } from "./settings";
import { AccessSection, PublicSection } from "./settings-access";
import { ComputersSection, SecretsSection } from "./settings-jobs";
import { type Loaded, useLoad } from "./use-load";
import "./settings.css";

/** A repository's settings. Each section shows as far as the server answers it: what a
 * person may not read is left out. */
export function SettingsScreen({
	api,
	org,
	repo,
	hash,
	permissionsUrl,
	now,
}: {
	api: Api;
	org: string;
	repo: string;
	/** The address's `#…`, which names a section. */
	hash: string;
	permissionsUrl: string | null;
	now: number;
}) {
	const [version, setVersion] = useState(0);
	const changed = () => setVersion((count) => count + 1);
	const read = useLoad(
		`settings:${org}/${repo}`,
		() => repository(api, org, repo),
		undefined,
		version,
	);
	// An installation an outside decides holds no permissions, and says so by no publicity.
	const external = read.kind === "ready" && read.value.public === null;
	const id = read.kind === "ready" ? read.value.id : null;
	const holders = useLoad(
		`access:${org}/${repo}:${read.kind}:${external}`,
		async () =>
			read.kind === "ready" && !external ? access(api, org, repo) : null,
		undefined,
		version,
	);
	const names = useLoad(
		`secrets:${org}/${repo}`,
		() => secrets(api, org, repo),
		undefined,
		version,
	);
	const machines = useLoad(
		`computers:${org}/${repo}:${id}`,
		async () => (id === null ? null : computers(api, org, id)),
		undefined,
		version,
	);

	const settled =
		read.kind === "ready" &&
		[holders, names, machines].every((each) => each.kind !== "loading");
	// The section the address names is drawn after the address is followed.
	useEffect(() => {
		if (settled && hash) {
			document.getElementById(hash.slice(1))?.scrollIntoView();
		}
	}, [settled, hash]);

	if (read.kind === "failed") {
		return <Problem error={read.error} />;
	}
	const tabs = <RepoTabs api={api} org={org} repo={repo} current="settings" />;
	if (!settled) {
		return tabs;
	}
	const failure = [holders, names, machines].find(unread);
	const nothing =
		!external &&
		[holders, names, machines].every((each) => each.kind === "failed");
	return (
		<>
			{tabs}
			<main className="settings">
				<h1 className="visually-hidden">설정</h1>
				{failure && <p className="box empty">{problemText(failure.error)}</p>}
				{nothing && !failure && (
					<p className="box empty">볼 수 있는 설정이 없습니다.</p>
				)}
				{external && <Elsewhere url={permissionsUrl} />}
				{holders.kind === "ready" && holders.value && (
					<>
						<AccessSection
							api={api}
							org={org}
							repo={repo}
							access={holders.value}
							changed={changed}
						/>
						<PublicSection
							api={api}
							org={org}
							repo={repo}
							open={read.value.public === true}
							changed={changed}
						/>
					</>
				)}
				{names.kind === "ready" && (
					<SecretsSection
						api={api}
						org={org}
						repo={repo}
						secrets={names.value}
						now={now}
						changed={changed}
					/>
				)}
				{machines.kind === "ready" && machines.value && (
					<ComputersSection
						api={api}
						org={org}
						repo={repo}
						computers={machines.value}
						now={now}
						changed={changed}
					/>
				)}
			</main>
		</>
	);
}

/** Whether a section failed for another reason than that the person may not read it. */
function unread(
	each: Loaded<unknown>,
): each is { kind: "failed"; error: unknown } {
	return (
		each.kind === "failed" &&
		!(each.error instanceof ApiError && each.error.status === 403)
	);
}

/** Where permissions are managed for an installation an outside decides. */
export function Elsewhere({ url }: { url: string | null }) {
	return (
		<p className="box empty">
			권한은 외부에서 관리합니다.
			{url && (
				<>
					{" "}
					<a className="set-link" href={url}>
						권한 관리하기
					</a>
				</>
			)}
		</p>
	);
}
