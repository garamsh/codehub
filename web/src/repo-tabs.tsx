import { Icon } from "./icons";
import { repoHref } from "./route";

/** A repository's screens. */
export function RepoTabs({ org, repo }: { org: string; repo: string }) {
	return (
		<nav className="tabs" aria-label="저장소">
			<a aria-current="page" href={repoHref(org, repo)}>
				<Icon name="code" size={15} />
				코드
			</a>
		</nav>
	);
}
