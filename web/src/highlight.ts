// Colouring code as the drawing `code-1920-dark` does: comments, strings, keywords, type
// names and numbers, told apart by their shape alone.

/** A run of a line's characters in one colour; `plain` takes the text's own. */
export interface Token {
	kind: "plain" | "comment" | "string" | "keyword" | "type" | "number";
	text: string;
}

const KINDS = ["comment", "string", "keyword", "type", "number"] as const;

/** The marks a language's comments start with. */
interface Comments {
	line: string;
	block: boolean;
}

const SLASH: Comments = { line: "//", block: true };
const HASH: Comments = { line: "#", block: false };

const LANGUAGES: Record<string, Comments> = {
	c: SLASH,
	cc: SLASH,
	cpp: SLASH,
	cs: SLASH,
	css: SLASH,
	go: SLASH,
	h: SLASH,
	hpp: SLASH,
	java: SLASH,
	js: SLASH,
	jsx: SLASH,
	kt: SLASH,
	proto: SLASH,
	rs: SLASH,
	swift: SLASH,
	ts: SLASH,
	tsx: SLASH,
	py: HASH,
	rb: HASH,
	sh: HASH,
	toml: HASH,
	yaml: HASH,
	yml: HASH,
};

const KEYWORDS =
	"as|async|await|break|case|class|const|continue|def|default|else|enum|export|extends|false|fn|for|from|func|function|if|impl|import|in|interface|let|match|mod|mut|new|null|package|pub|return|self|static|struct|switch|trait|true|type|use|var|while";

/** The longest line coloured; a longer one is drawn plain. */
const LONGEST = 2000;

/** The lines of `text`, each as coloured runs, for a file named `name`. */
export function highlight(name: string, lines: string[]): Token[][] {
	const comments =
		LANGUAGES[name.slice(name.lastIndexOf(".") + 1).toLowerCase()];
	if (!comments) {
		return lines.map((line) => [{ kind: "plain", text: line }]);
	}
	const mark = comments.line === "#" ? "#(?!\\[)" : "//";
	const pattern = new RegExp(
		[
			`(?<comment>${mark}.*${comments.block ? "|/\\*.*?(?:\\*/|$)" : ""})`,
			`(?<string>"(?:[^"\\\\]|\\\\.)*"?)`,
			`(?<keyword>\\b(?:${KEYWORDS})\\b)`,
			"(?<type>\\b(?:[A-Z][a-z][A-Za-z0-9]*|i32|i64|u8|u32|u64|str|String|bool)\\b)",
			"(?<number>\\b\\d[\\d_]*\\b)",
		].join("|"),
		"g",
	);
	// Whether a block comment opened on an earlier line is still open.
	let open = false;
	return lines.map((line) => {
		if (line.length > LONGEST) {
			return [{ kind: "plain", text: line }];
		}
		const tokens: Token[] = [];
		let done = 0;
		if (open) {
			const end = line.indexOf("*/");
			done = end < 0 ? line.length : end + 2;
			tokens.push({ kind: "comment", text: line.slice(0, done) });
			open = end < 0;
		}
		pattern.lastIndex = done;
		for (let found = pattern.exec(line); found; found = pattern.exec(line)) {
			const groups = found.groups ?? {};
			const kind = KINDS.find((each) => groups[each] !== undefined) ?? "plain";
			const text = found[0];
			if (found.index > done) {
				tokens.push({ kind: "plain", text: line.slice(done, found.index) });
			}
			tokens.push({ kind, text });
			done = found.index + text.length;
			if (kind === "comment" && text.startsWith("/*")) {
				open = !(text.length > 3 && text.endsWith("*/"));
			}
		}
		if (done < line.length) {
			tokens.push({ kind: "plain", text: line.slice(done) });
		}
		return tokens;
	});
}
