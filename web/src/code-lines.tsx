import { ago } from "./ago";
import { authorName } from "./author";
import type { BlameLine, Changeset } from "./data";
import { Face } from "./face";
import type { Token } from "./highlight";

/** Who changed each line, with the changesets read so far. */
export interface Blamed {
	lines: BlameLine[];
	changesets: Map<string, Changeset>;
}

/** A file's numbered lines; with `blamed`, the change that brought each run of them. */
export function CodeLines({
	lines,
	blamed,
	now,
}: {
	lines: Token[][];
	blamed: Blamed | null;
	now: number;
}) {
	return (
		<ol className={blamed ? "lines blamed" : "lines"}>
			{lines.map((tokens, at) => (
				// biome-ignore lint/suspicious/noArrayIndexKey: a line is named by its number.
				<li key={at}>
					{blamed && <Who blamed={blamed} at={at} now={now} />}
					<span className="no" aria-hidden="true">
						{at + 1}
					</span>
					<code>
						{tokens.map((token, index) =>
							token.kind === "plain" ? (
								token.text
							) : (
								// biome-ignore lint/suspicious/noArrayIndexKey: a run is named by its place.
								<span key={index} className={token.kind}>
									{token.text}
								</span>
							),
						)}
					</code>
				</li>
			))}
		</ol>
	);
}

/** The change beside a line, written on the first line of each run of one changeset. */
function Who({ blamed, at, now }: { blamed: Blamed; at: number; now: number }) {
	const line = blamed.lines[at];
	if (!line || blamed.lines[at - 1]?.changeset === line.changeset) {
		return <span className="who" />;
	}
	const change = blamed.changesets.get(line.changeset);
	const by = change ?? { author: line.author, actor: null };
	const name = authorName(by)?.full;
	const message = change?.message?.split("\n")[0];
	return (
		<span className="who start" title={name}>
			{change && <Face by={by} />}
			<span className="visually-hidden">{name}</span>
			<span className="message">{message}</span>
			<span className="when">{ago(line.timestamp, now)}</span>
		</span>
	);
}
