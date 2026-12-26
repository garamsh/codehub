// A repository's Markdown, which is untrusted input: only the parser's tokens are read, and
// each is drawn as an element whose text React escapes. No HTML of the text reaches the page,
// no image is fetched, and a link leads only where `safeHref` allows.

import { lexer, type Token, type Tokens } from "marked";
import { createElement, Fragment, type ReactNode } from "react";

import { type Source, safeHref } from "./link";

const ENTITIES: Record<string, string> = {
	amp: "&",
	lt: "<",
	gt: ">",
	quot: '"',
	apos: "'",
	nbsp: " ",
};

/** The character references of Markdown text as the characters they name. */
function unescapeText(value: string): string {
	return value.replace(
		/&(#x[0-9a-f]+|#\d+|[a-z]+);/gi,
		(whole, name: string) => {
			if (name[0] !== "#") {
				return ENTITIES[name] ?? whole;
			}
			const code =
				name[1] === "x" || name[1] === "X"
					? Number.parseInt(name.slice(2), 16)
					: Number.parseInt(name.slice(1), 10);
			return code <= 0x10ffff ? String.fromCodePoint(code) : whole;
		},
	);
}

function draw(tokens: Token[], source: Source): ReactNode {
	return tokens.map((token, index) => (
		// biome-ignore lint/suspicious/noArrayIndexKey: the tokens of one text never move.
		<Fragment key={index}>{drawToken(token, source)}</Fragment>
	));
}

function drawToken(token: Token, source: Source): ReactNode {
	const children = "tokens" in token && token.tokens ? token.tokens : null;
	const inner = () =>
		children
			? draw(children, source)
			: unescapeText("text" in token ? String(token.text) : "");
	switch (token.type) {
		case "space":
		case "def":
			return null;
		case "heading":
			return createElement(
				`h${Math.min(6, Number(token.depth) + 1)}`,
				null,
				inner(),
			);
		case "paragraph":
			return <p>{inner()}</p>;
		case "text":
		case "escape":
			return inner();
		case "strong":
			return <strong>{inner()}</strong>;
		case "em":
			return <em>{inner()}</em>;
		case "del":
			return <del>{inner()}</del>;
		case "br":
			return <br />;
		case "hr":
			return <hr />;
		case "codespan":
			return <code>{String(token.text)}</code>;
		case "code":
			return (
				<pre>
					<code>{String(token.text)}</code>
				</pre>
			);
		case "blockquote":
			return <blockquote>{inner()}</blockquote>;
		case "checkbox":
			return (
				<input
					type="checkbox"
					checked={(token as Tokens.Checkbox).checked}
					disabled
					readOnly
				/>
			);
		case "list": {
			const listed = token as Tokens.List;
			const items = listed.items.map((item, index) => (
				// biome-ignore lint/suspicious/noArrayIndexKey: the items of one text never move.
				<li key={index}>{draw(item.tokens, source)}</li>
			));
			return listed.ordered ? (
				<ol start={Number(listed.start) || 1}>{items}</ol>
			) : (
				<ul>{items}</ul>
			);
		}
		case "table": {
			const table = token as Tokens.Table;
			return (
				<div className="table">
					<table>
						<thead>
							<tr>
								{table.header.map((cell, index) => (
									// biome-ignore lint/suspicious/noArrayIndexKey: the cells never move.
									<th key={index}>{draw(cell.tokens, source)}</th>
								))}
							</tr>
						</thead>
						<tbody>
							{table.rows.map((row, at) => (
								// biome-ignore lint/suspicious/noArrayIndexKey: the rows never move.
								<tr key={at}>
									{row.map((cell, index) => (
										// biome-ignore lint/suspicious/noArrayIndexKey: the cells never move.
										<td key={index}>{draw(cell.tokens, source)}</td>
									))}
								</tr>
							))}
						</tbody>
					</table>
				</div>
			);
		}
		case "link": {
			const target = safeHref(String(token.href), source);
			if (!target) {
				return inner();
			}
			return (
				<a href={target.url} rel={target.external ? "noreferrer" : undefined}>
					{inner()}
				</a>
			);
		}
		case "image": {
			const target = safeHref(String(token.href), source);
			const label = unescapeText(String(token.text)) || "그림";
			return target ? (
				<a href={target.url} rel={target.external ? "noreferrer" : undefined}>
					{label}
				</a>
			) : (
				label
			);
		}
		// HTML of the text shows as the characters it is written in.
		default:
			return token.raw;
	}
}

/** A Markdown text of a repository. Text the parser gives up on shows as it is written. */
export function Markdown({ text, source }: { text: string; source: Source }) {
	try {
		return <>{draw(lexer(text), source)}</>;
	} catch {
		return <pre>{text}</pre>;
	}
}
