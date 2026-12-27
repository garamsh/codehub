import { useEffect, useRef } from "react";

import { ago } from "./ago";
import { useAuthorName } from "./author";
import type { BlameLine, Changeset } from "./data";
import { Face } from "./face";
import type { Token } from "./highlight";
import { changeHref } from "./route";
import type { Selection } from "./selection";

/** Who changed each line, with the changesets read so far. */
export interface Blamed {
	org: string;
	repo: string;
	lines: BlameLine[];
	changesets: Map<string, Changeset>;
}

/** A file's numbered lines; with `blamed`, the change that brought each run of them. */
export function CodeLines({
	lines,
	blamed,
	now,
	selection,
	onSelect,
}: {
	lines: Token[][];
	blamed: Blamed | null;
	now: number;
	selection: Selection | null;
	/** A line's number was clicked; `extend` where a range was asked for. */
	onSelect: (line: number, extend: boolean) => void;
}) {
	const first = useRef<HTMLLIElement>(null);
	// An address opened with lines goes to them; a place already scrolled to is kept.
	useEffect(() => {
		const line = first.current;
		if (line && line.closest("[data-scroll]")?.scrollTop === 0) {
			line.scrollIntoView({ block: "center" });
		}
	}, []);
	return (
		<ol className={blamed ? "lines blamed" : "lines"}>
			{lines.map((tokens, at) => (
				<li
					// biome-ignore lint/suspicious/noArrayIndexKey: a line is named by its number.
					key={at}
					ref={selection?.[0] === at + 1 ? first : undefined}
					className={
						selection && at + 1 >= selection[0] && at + 1 <= selection[1]
							? "selected"
							: undefined
					}
				>
					{blamed && <Who blamed={blamed} at={at} now={now} />}
					{/* Out of the Tab order, which thousands of lines would fill. */}
					<a
						className="no"
						href={`#L${at + 1}`}
						tabIndex={-1}
						onClick={(event) => {
							if (!event.ctrlKey && !event.metaKey) {
								event.preventDefault();
								onSelect(at + 1, event.shiftKey);
							}
						}}
					>
						{at + 1}
					</a>
					<Runs tokens={tokens} />
				</li>
			))}
		</ol>
	);
}

/** A line's coloured runs. */
export function Runs({ tokens }: { tokens: Token[] }) {
	return (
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
	);
}

/** The change beside a line, written on the first line of each run of one changeset. */
function Who({ blamed, at, now }: { blamed: Blamed; at: number; now: number }) {
	const line = blamed.lines[at];
	const change = line && blamed.changesets.get(line.changeset);
	const by = change ?? { author: line?.author ?? null, actor: null };
	const name = useAuthorName(by)?.full;
	if (!line || blamed.lines[at - 1]?.changeset === line.changeset) {
		return <span className="who" />;
	}
	const message = change?.message?.split("\n")[0];
	return (
		<span className="who start" title={name}>
			{change && <Face by={by} />}
			<span className="visually-hidden">{name}</span>
			{change && (
				<a
					className="message"
					href={changeHref(blamed.org, blamed.repo, change.id)}
				>
					{message}
				</a>
			)}
			<span className="when">{ago(line.timestamp, now)}</span>
		</span>
	);
}
