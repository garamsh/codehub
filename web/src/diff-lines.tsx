import { Runs } from "./code-lines";
import { parseHunks } from "./diff";
import { highlight } from "./highlight";

/** One file's difference, hunk by hunk, coloured as the file named `name`. */
export function DiffLines({
	name,
	unified,
}: {
	name: string;
	unified: string;
}) {
	return (
		<ol className="diff">
			{parseHunks(unified).map((hunk) => {
				const coloured = highlight(
					name,
					hunk.lines.map((line) => line.text),
				);
				return (
					<li key={hunk.from}>
						<p className="hunk">{hunk.from}번째 줄부터</p>
						<ol>
							{hunk.lines.map((line, at) => (
								<li
									key={`${line.before}-${line.after}`}
									className={
										line.sign === "+"
											? "add"
											: line.sign === "-"
												? "del"
												: undefined
									}
								>
									<span className="no" aria-hidden="true">
										{line.before}
									</span>
									<span className="no" aria-hidden="true">
										{line.after}
									</span>
									<span className="sign">{line.sign}</span>
									<Runs tokens={coloured[at] ?? []} />
								</li>
							))}
						</ol>
					</li>
				);
			})}
		</ol>
	);
}
