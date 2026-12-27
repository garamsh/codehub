import type { Api } from "./api";
import { refs } from "./data";
import { Icon } from "./icons";
import {
	changesHref,
	checksHref,
	historyHref,
	repoHref,
	settingsHref,
} from "./route";
import { useLoad } from "./use-load";

/** A repository's screens, `current` the one shown. */
export function RepoTabs({
	api,
	org,
	repo,
	current = "code",
}: {
	api: Api;
	org: string;
	repo: string;
	current?: "code" | "changes" | "checks" | "history" | "settings";
}) {
	// Counted from the refs, which cost the server far less than the list of proposals.
	const open = useLoad(`open:${org}/${repo}`, async () => {
		const all = await refs(api, org, repo);
		return all.filter((ref) => ref.name.startsWith("proposal/")).length;
	});
	return (
		<nav className="tabs" aria-label="저장소">
			<a
				aria-current={current === "code" ? "page" : undefined}
				href={repoHref(org, repo)}
			>
				<Icon name="code" size={15} />
				코드
			</a>
			<a
				aria-current={current === "changes" ? "page" : undefined}
				href={changesHref(org, repo)}
			>
				<Icon name="changes" size={15} />
				변경
				{open.kind === "ready" && open.value > 0 && <small>{open.value}</small>}
			</a>
			<a
				aria-current={current === "checks" ? "page" : undefined}
				href={checksHref(org, repo)}
			>
				<Icon name="check" size={15} />
				검사
			</a>
			<a
				aria-current={current === "history" ? "page" : undefined}
				href={historyHref(org, repo, "")}
			>
				<Icon name="history" size={15} />
				기록
			</a>
			<a
				aria-current={current === "settings" ? "page" : undefined}
				href={settingsHref(org, repo)}
			>
				<Icon name="settings" size={15} />
				설정
			</a>
		</nav>
	);
}
