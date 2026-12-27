import { Icon } from "./icons";
import { historyHref, repoHref } from "./route";

/** A repository's screens, `current` the one shown. */
export function RepoTabs({
	org,
	repo,
	current = "code",
}: {
	org: string;
	repo: string;
	current?: "code" | "history";
}) {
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
				aria-current={current === "history" ? "page" : undefined}
				href={historyHref(org, repo, "")}
			>
				<Icon name="history" size={15} />
				기록
			</a>
		</nav>
	);
}
