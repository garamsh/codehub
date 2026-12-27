import { ago } from "./ago";
import type { Entry } from "./data";
import { Icon } from "./icons";
import { fileHref } from "./route";

/** The names of one folder, each with the change that last touched it. */
export function FolderList({
	org,
	repo,
	path,
	at,
	entries,
	now,
}: {
	org: string;
	repo: string;
	/** The folder, empty at the root. */
	path: string;
	at: string | null;
	entries: Entry[];
	now: number;
}) {
	return (
		<ul className="folder">
			{entries.map((entry) => (
				<li key={entry.name}>
					<Icon name={entry.kind === "folder" ? "folder" : "file"} size={16} />
					<a
						className="name"
						href={fileHref(
							org,
							repo,
							path ? `${path}/${entry.name}` : entry.name,
							at,
						)}
					>
						{entry.name}
					</a>
					<span className="message">{entry.last?.message?.split("\n")[0]}</span>
					<small>
						{entry.last?.timestamp != null && ago(entry.last.timestamp, now)}
					</small>
				</li>
			))}
		</ul>
	);
}
