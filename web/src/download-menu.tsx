import { useState } from "react";

import { Icon } from "./icons";
import { Popover } from "./popover";

/** The `ch` commands that open a repository in a directory. */
export function downloadCommand(org: string, repo: string): string {
	return `ch use ${org}/${repo}\nch open ${repo}`;
}

/** The button that shows the commands and copies them. */
export function DownloadMenu({
	org,
	repo,
	copy,
}: {
	org: string;
	repo: string;
	copy: (text: string) => Promise<void>;
}) {
	const command = downloadCommand(org, repo);
	return (
		<Popover
			className="button primary"
			button={
				<>
					<Icon name="download" size={15} />
					내려받기
					<Icon name="chevron" size={13} />
				</>
			}
		>
			<Command command={command} copy={copy} />
		</Popover>
	);
}

/** The commands with the button that copies them. */
function Command({
	command,
	copy,
}: {
	command: string;
	copy: (text: string) => Promise<void>;
}) {
	const [copied, setCopied] = useState(false);
	return (
		<div className="command">
			<pre>{command}</pre>
			<button
				type="button"
				className="button"
				onClick={() => copy(command).then(() => setCopied(true))}
			>
				{copied ? "복사됨" : "복사"}
			</button>
		</div>
	);
}
