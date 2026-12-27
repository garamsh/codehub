// Reading the unified difference the server answers for one file.

/** One line of a hunk, numbered on each side it is on. */
export interface DiffLine {
	sign: " " | "+" | "-";
	before: number | null;
	after: number | null;
	text: string;
}

/** A run of changed lines with those around it. */
export interface Hunk {
	/** The first line's number, of the older side where it has one. */
	from: number;
	lines: DiffLine[];
}

const HEADER = /^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/;

/** The hunks of `unified`. Lines before the first hunk, and the notes that a side ends
 * without a newline, are no part of either side. */
export function parseHunks(unified: string): Hunk[] {
	const hunks: Hunk[] = [];
	let hunk: Hunk | undefined;
	let before = 0;
	let after = 0;
	const rows = unified.split("\n");
	if (rows.at(-1) === "") {
		rows.pop();
	}
	for (const row of rows) {
		const header = HEADER.exec(row);
		if (header) {
			before = Number(header[1]);
			after = Number(header[2]);
			hunk = { from: before || after, lines: [] };
			hunks.push(hunk);
			continue;
		}
		const sign = row.slice(0, 1);
		const text = row.slice(1);
		if (hunk && sign === "+") {
			hunk.lines.push({ sign, before: null, after: after++, text });
		} else if (hunk && sign === "-") {
			hunk.lines.push({ sign, before: before++, after: null, text });
		} else if (hunk && sign === " ") {
			hunk.lines.push({ sign, before: before++, after: after++, text });
		}
	}
	return hunks;
}
